//! Pictures of other moments of the film, decoded by a second, silent mpv core
//! so the main picture never waits for them. Of what somebody waits for only the
//! newest is kept; a preview that is superseded while decoding is dropped.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::config::Rgb;
use crate::mpv::{Event, Mpv, RenderContext};
use crate::opening::{Door, Rules};

pub struct Thumb {
    /// The source the picture came from, so stale ones can be dropped.
    pub source: String,
    pub ask: Ask,
    /// Empty when only the colour was asked for.
    pub pixels: Vec<u8>,
    pub colour: Rgb,
}

/// What a picture is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    /// The moment under a cursor on the timeline.
    Preview,
    /// Only its colour counts.
    Colour,
    /// The first or the last picture of a clip.
    End(usize),
    /// One of the small ones around a clip, by its number.
    Strip(i64),
}

impl What {
    /// Whether a new request for one takes the place of the other.
    fn same(self, other: What) -> bool {
        self == other || matches!((self, other), (What::Strip(_), What::Strip(_)))
    }

    /// How long one may take. A clip is not cut without its pictures, however
    /// large the film is.
    fn patience(self) -> Duration {
        match self {
            What::Preview | What::Colour => Duration::from_secs(3),
            What::End(_) | What::Strip(_) => Duration::from_secs(30),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ask {
    pub time: f64,
    pub size: (u32, u32),
    /// The very frame is meant, not the key frame before it.
    pub exact: bool,
    pub what: What,
}

#[derive(Default)]
struct Slot {
    want: Mutex<Option<Ask>>,
    /// Those that wait until nobody waits for that one.
    later: Mutex<VecDeque<Ask>>,
    cond: Condvar,
}

pub struct Thumbnailer {
    slot: Arc<Slot>,
    stop: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

impl Thumbnailer {
    pub fn spawn<T: From<Thumb> + Send + 'static>(
        source: String,
        mut options: Vec<(String, String)>,
        headers: Vec<String>,
        mut rules: Rules,
        fine: bool,
        tx: Sender<T>,
    ) -> std::io::Result<Self> {
        options.retain(|(k, _)| !matches!(k.as_str(), "hwdec" | "start" | "vf" | "panscan"));
        // Nothing beside the film, and yt-dlp for a clip of what it found alone:
        // asking it takes seconds.
        (rules.sound, rules.extras) = Default::default();
        let page = fine && rules.again.as_ref().is_some_and(|again| again.page);
        // Small pictures hide what the decoder leaves out.
        if !fine {
            for (k, v) in [("vd-lavc-skiploopfilter", "all"), ("vd-lavc-fast", "yes")] {
                options.push((k.into(), v.into()));
            }
        }
        for (k, v) in [
            ("audio", "no"),
            ("sid", "no"),
            ("pause", "yes"),
            ("hr-seek", "no"),
            ("hwdec", "no"),
            // Each seek needs one picture. Frame threading would decode ahead.
            // One at a time is quick enough to look at; large ones are not.
            ("vd-lavc-threads", if fine { "4" } else { "1" }),
            ("demuxer-readahead-secs", "0"),
            ("cache", "no"),
            ("autoload-files", "no"),
        ] {
            options.push((k.into(), v.into()));
        }
        if !page {
            options.push(("ytdl".into(), "no".into()));
        }
        let slot = Arc::new(Slot::default());
        let stop = Arc::new(AtomicBool::new(false));
        let handle = {
            let (slot, stop) = (slot.clone(), stop.clone());
            std::thread::Builder::new().name("thumbnails".into()).spawn(move || {
                // Reopening libmpv on every hover retains decoder allocations.
                // Keep one paused core per source with no cache or read-ahead.
                if let Err(e) = run(&source, &options, &headers, rules, &slot, &stop, &tx) {
                    crate::text::trace(&format!("thumbnails stopped: {e}"));
                }
            })?
        };
        Ok(Thumbnailer { slot, stop, handle })
    }

    /// Ask for a picture, in place of any that was asked for before.
    pub fn request(&self, ask: Ask) {
        *self.slot.want.lock().unwrap_or_else(|e| e.into_inner()) = Some(ask);
        self.slot.cond.notify_one();
    }

    /// Look at these when nothing else is wanted, in this order. They replace
    /// what still waits of the same kind and go before the others, except that
    /// colours come last.
    pub fn look(&self, asks: Vec<Ask>) {
        let Some(what) = asks.first().map(|ask| ask.what) else {
            return;
        };
        {
            let mut later = self.slot.later.lock().unwrap_or_else(|e| e.into_inner());
            later.retain(|ask| !ask.what.same(what));
            if what == What::Colour {
                later.extend(asks);
            } else {
                asks.into_iter().rev().for_each(|ask| later.push_front(ask));
            }
        }
        // The worker holds this one from its last look to its sleep.
        let _want = self.slot.want.lock().unwrap_or_else(|e| e.into_inner());
        self.slot.cond.notify_one();
    }

    pub fn cancel(&self) {
        *self.slot.want.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

impl Thumbnailer {
    /// Ends on its own time: a file that never answers would hold whoever
    /// waited for it.
    pub fn stop(self) -> JoinHandle<()> {
        self.stop.store(true, Ordering::SeqCst);
        self.cancel();
        self.slot.cond.notify_one();
        self.handle
    }
}

/// How long a preview may take when another is wanted already.
const NEARLY: Duration = Duration::from_millis(250);

fn run<T: From<Thumb>>(
    source: &str,
    options: &[(String, String)],
    headers: &[String],
    rules: Rules,
    slot: &Slot,
    stop: &AtomicBool,
    tx: &Sender<T>,
) -> Result<(), crate::mpv::Error> {
    let active = || !stop.load(Ordering::SeqCst);
    let mpv = Arc::new(Mpv::new(options)?);
    for h in headers {
        mpv.command(&["change-list", "http-header-fields", "append", h])?;
    }
    mpv.hook_opening()?;
    let mut ctx = RenderContext::new_sw(mpv.clone())?;
    let mut door = Door::new(rules);
    mpv.command(&["loadfile", source])?;
    // Wait for the file to open before taking requests.
    let opened = Instant::now();
    loop {
        // The page of a film may take yt-dlp a while.
        if !active() || opened.elapsed() > Duration::from_secs(60) {
            return Ok(());
        }
        let turn = |mpv: &Mpv| crate::engine::turn_for_software(mpv, None);
        match door.wait(&mpv, 0.25, turn) {
            Ok(Event::FileLoaded) => {
                crate::text::trace("thumbnails ready");
                break;
            }
            Ok(Event::EndFile(crate::mpv::EndReason::Redirect, _)) => {}
            Ok(Event::EndFile(..) | Event::Shutdown) => return Ok(()),
            Ok(_) => {}
            Err(refused) => {
                crate::text::trace(&format!("no thumbnails: {refused}"));
                return Ok(());
            }
        }
    }
    let early = crate::clip::early(&mpv.property("file-format").unwrap_or_default());
    mpv.command(&["set", "hr-seek-demuxer-offset", &early.to_string()])?;
    let mut buf = Vec::new();
    let mut asked = 0;
    while active() {
        let later = || slot.later.lock().unwrap_or_else(|e| e.into_inner());
        let want = {
            let guard = slot.want.lock().unwrap_or_else(|e| e.into_inner());
            let guard = slot
                .cond
                .wait_while(guard, |w| w.is_none() && active() && later().is_empty())
                .unwrap_or_else(|e| e.into_inner());
            if !active() {
                return Ok(());
            }
            *guard
        };
        let look = want.is_none().then(|| later().pop_front()).flatten();
        let Some(ask) = want.or(look) else {
            continue;
        };
        let Ask {
            time,
            size: (w, h),
            exact,
            what,
        } = ask;
        let current = || *slot.want.lock().unwrap_or_else(|e| e.into_inner()) == want;
        let finish = || {
            let mut pending = slot.want.lock().unwrap_or_else(|e| e.into_inner());
            if *pending != want {
                return false;
            }
            *pending = None;
            true
        };
        // A seek given up may still tell of its end. What comes after the
        // answer to this one is its own.
        asked += 1;
        let how = if exact { "absolute+exact" } else { "absolute+keyframes" };
        if mpv.command_async(asked, &["seek", &format!("{time:.3}"), how]).is_err() {
            finish();
            continue;
        }
        // libmpv's video output only advances when frames are rendered, so
        // render while waiting for the seek to finish.
        let stride = w as usize * 4;
        buf.resize(stride * h as usize, 0);
        let started = Instant::now();
        let mut answered = false;
        let mut seeking = false;
        let mut restarted = false;
        let mut drawn_after = false;
        let mut superseded = false;
        while started.elapsed() < what.patience() && active() {
            // A pointer on the move would else never see one. Another is
            // wanted all the time, and this one is nearly there.
            let another = slot.want.lock().unwrap_or_else(|e| e.into_inner()).is_some();
            if !current() && (look.is_some() || !another || started.elapsed() > NEARLY) {
                superseded = true;
                break;
            }
            // A paused seek can deliver its only frame before PlaybackRestart.
            if ctx.frame_ready() || restarted {
                if let Err(e) = ctx.render(w, h, stride, &mut buf) {
                    crate::text::trace(&format!("thumbnail render: {e}"));
                    break;
                }
                if restarted {
                    drawn_after = true;
                    break;
                }
            }
            match mpv.wait_event(0.02) {
                Event::CommandReply { id, error } if id == asked => match error {
                    Some(_) => break,
                    None => answered = true,
                },
                Event::Seek => seeking = answered,
                Event::PlaybackRestart if seeking => restarted = true,
                Event::EndFile(..) | Event::Shutdown => return Ok(()),
                _ => {}
            }
        }
        finish();
        if !drawn_after {
            // Later, then: something was asked for meanwhile.
            if let Some(ask) = look.filter(|_| superseded) {
                later().push_front(ask);
            }
            continue;
        }
        if what != What::Colour {
            crate::text::trace(&format!("thumbnail {time:.1} {w}x{h}"));
        }
        if tx
            .send(
                Thumb {
                    source: source.to_string(),
                    ask,
                    pixels: if what == What::Colour { Vec::new() } else { buf.clone() },
                    colour: crate::wave::colour(&buf),
                }
                .into(),
            )
            .is_err()
        {
            return Ok(());
        }
    }
    drop(ctx);
    Ok(())
}

#[test]
fn a_file_that_never_answers_holds_nobody_who_stops_its_previews() {
    use std::os::unix::ffi::OsStrExt;
    let dir = std::env::temp_dir().join(format!("kinetty-previews-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (pipe, list) = (dir.join("part.ts"), dir.join("a.m3u8"));
    let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
    // SAFETY: a NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let stream = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\npart.ts\n#EXT-X-ENDLIST\n";
    std::fs::write(&list, stream).unwrap();
    let (tx, _rx) = std::sync::mpsc::channel::<Thumb>();
    let source = list.to_str().unwrap().to_owned();
    let previews = Thumbnailer::spawn(
        source,
        crate::engine::base_options(),
        vec![],
        Rules::default(),
        false,
        tx,
    )
    .unwrap();
    // Opens for writing once mpv has it open for reading.
    let mut held = None;
    let start = Instant::now();
    while held.is_none() && start.elapsed() < Duration::from_secs(10) {
        use std::os::unix::fs::OpenOptionsExt;
        let mut open = std::fs::File::options();
        held = open.write(true).custom_flags(libc::O_NONBLOCK).open(&pipe).ok();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(held.is_some(), "the list was never opened");
    let start = Instant::now();
    let thread = previews.stop();
    assert!(start.elapsed() < Duration::from_millis(200));
    std::thread::sleep(Duration::from_millis(300));
    assert!(!thread.is_finished(), "nothing held it, so this shows nothing");
    drop(held);
    thread.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_picture_shows_the_moment_it_was_asked_for_while_others_wait() {
    // The brightness of a picture tells its second.
    let file = std::env::temp_dir().join(format!("kinetty-seconds-{}.mkv", std::process::id()));
    let film = "color=black:size=64x36:rate=1:duration=200,format=gray,geq=lum=N+20";
    let made = std::process::Command::new("ffmpeg")
        .args([
            "-v", "error", "-y", "-f", "lavfi", "-i", film, "-c:v", "ffv1", "-g", "1",
        ])
        .arg(&file)
        .status();
    assert!(made.expect("ffmpeg makes the fixtures").success());
    let (tx, rx) = std::sync::mpsc::channel::<Thumb>();
    let source = file.to_str().unwrap().to_owned();
    let options = crate::engine::base_options();
    let previews = Thumbnailer::spawn(source, options, vec![], Rules::default(), false, tx).unwrap();
    let ask = |time: f64, what| Ask {
        time,
        size: (32, 18),
        exact: false,
        what,
    };
    // Undisturbed, one near each end tell the levels of all.
    let [dark, bright] = [20.0, 180.0].map(|time| {
        previews.request(ask(time, What::Preview));
        let thumb = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        f64::from(thumb.colour[1])
    });
    assert!(bright - dark > 100.0);
    let colours = crate::wave::moments(40.0).into_iter().map(|t| t * 5.0);
    let colours: Vec<f64> = colours.collect();
    previews.look(colours.iter().map(|time| ask(*time, What::Colour)).collect());
    for i in 0..150u64 {
        previews.request(ask([14.0, 90.0, 170.0][i as usize % 3], What::Preview));
        std::thread::sleep(Duration::from_millis(i % 7 * 3));
    }
    // A pointer that never rests sees pictures on its way all the same.
    let mut seen: Vec<(Ask, u8)> = rx.try_iter().map(|thumb| (thumb.ask, thumb.colour[1])).collect();
    let early = seen.iter().filter(|(ask, _)| ask.what == What::Preview).count();
    assert!(early > 25, "{early}");
    while let Ok(thumb) = rx.recv_timeout(Duration::from_secs(1)) {
        seen.push((thumb.ask, thumb.colour[1]));
    }
    std::fs::remove_file(&file).unwrap();
    previews.stop().join().unwrap();
    let of = |what| seen.iter().filter(|(ask, _)| ask.what == what).count();
    assert!(of(What::Preview) > 3, "{}", of(What::Preview));
    assert_eq!(of(What::Colour), colours.len());
    for (ask, level) in seen {
        let want = dark + (ask.time.floor() - 20.0) / 160.0 * (bright - dark);
        assert!(
            (f64::from(level) - want).abs() < 4.0,
            "{level} and not {want} for {ask:?}"
        );
    }
}
