//! Timeline preview pictures, decoded by a second, silent mpv core so the
//! main picture never waits for them. Only the newest request is kept; a
//! request that is superseded while decoding is dropped.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::config::Rgb;
use crate::mpv::{Event, Mpv, RenderContext};
use crate::opening::{self, Origin};

pub struct Thumb {
    /// The source the picture came from, so stale ones can be dropped.
    pub source: String,
    pub time: f64,
    pub width: u32,
    pub height: u32,
    /// Empty when only the colour was asked for.
    pub pixels: Vec<u8>,
    pub colour: Rgb,
}

/// Time, width, height, and whether the very frame is meant.
type Want = (f64, u32, u32, bool);

#[derive(Default)]
struct Slot {
    want: Mutex<Option<Want>>,
    /// Moments whose colour is wanted when no picture is.
    colours: Mutex<VecDeque<f64>>,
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
        origin: Origin,
        tx: Sender<T>,
    ) -> std::io::Result<Self> {
        options.retain(|(k, _)| !matches!(k.as_str(), "hwdec" | "start" | "vf" | "panscan"));
        for (k, v) in [
            ("audio", "no"),
            ("sid", "no"),
            ("pause", "yes"),
            ("hr-seek", "no"),
            ("hwdec", "no"),
            // Each seek needs one picture. Frame threading would decode ahead.
            ("vd-lavc-threads", "1"),
            ("vd-lavc-skiploopfilter", "all"),
            ("vd-lavc-fast", "yes"),
            ("demuxer-readahead-secs", "0"),
            ("cache", "no"),
            ("ytdl", "no"),
            ("autoload-files", "no"),
        ] {
            options.push((k.into(), v.into()));
        }
        let slot = Arc::new(Slot::default());
        let stop = Arc::new(AtomicBool::new(false));
        let handle = {
            let (slot, stop) = (slot.clone(), stop.clone());
            std::thread::Builder::new().name("thumbnails".into()).spawn(move || {
                // Reopening libmpv on every hover retains decoder allocations.
                // Keep one paused core per source with no cache or read-ahead.
                if let Err(e) = run(&source, &options, &headers, origin, &slot, &stop, &tx) {
                    crate::text::trace(&format!("thumbnails stopped: {e}"));
                }
            })?
        };
        Ok(Thumbnailer { slot, stop, handle })
    }

    /// Ask for a picture at `time`, replacing any earlier request.
    pub fn request(&self, time: f64, width: u32, height: u32, exact: bool) {
        *self.slot.want.lock().unwrap_or_else(|e| e.into_inner()) = Some((time, width, height, exact));
        self.slot.cond.notify_one();
    }

    /// Look at these moments for their colour, in this order.
    pub fn look(&self, moments: Vec<f64>) {
        *self.slot.colours.lock().unwrap_or_else(|e| e.into_inner()) = moments.into();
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

fn run<T: From<Thumb>>(
    source: &str,
    options: &[(String, String)],
    headers: &[String],
    origin: Origin,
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
    mpv.command(&["loadfile", source])?;
    // Wait for the file to open before taking requests.
    let opened = Instant::now();
    loop {
        if !active() || opened.elapsed() > Duration::from_secs(20) {
            return Ok(());
        }
        match mpv.wait_event(0.25) {
            Event::FileLoaded => {
                crate::text::trace("thumbnails ready");
                break;
            }
            Event::Loading(id) => {
                opening::enter(&mpv, source, origin, &[])?;
                mpv.continue_hook(id);
            }
            Event::NotOpened(id) => mpv.continue_hook(id),
            Event::Preloaded(id) => {
                crate::engine::turn_for_software(&mpv, None);
                mpv.continue_hook(id);
            }
            Event::EndFile(..) | Event::Shutdown => return Ok(()),
            _ => {}
        }
    }
    let mut buf = Vec::new();
    while active() {
        let colours = || slot.colours.lock().unwrap_or_else(|e| e.into_inner());
        let want = {
            let guard = slot.want.lock().unwrap_or_else(|e| e.into_inner());
            let guard = slot
                .cond
                .wait_while(guard, |w| w.is_none() && active() && colours().is_empty())
                .unwrap_or_else(|e| e.into_inner());
            if !active() {
                return Ok(());
            }
            *guard
        };
        // A picture somebody waits for goes before the colours.
        let look = want.is_none().then(|| colours().pop_front()).flatten();
        let Some((time, w, h, exact)) = want.or(look.map(|time| (time, 32, 18, false))) else {
            continue;
        };
        let current = || *slot.want.lock().unwrap_or_else(|e| e.into_inner()) == want;
        let finish = || {
            let mut pending = slot.want.lock().unwrap_or_else(|e| e.into_inner());
            if *pending != want {
                return false;
            }
            *pending = None;
            true
        };
        if mpv
            .command(&[
                "seek",
                &format!("{time:.3}"),
                if exact { "absolute+exact" } else { "absolute+keyframes" },
            ])
            .is_err()
        {
            finish();
            continue;
        }
        // libmpv's video output only advances when frames are rendered, so
        // render while waiting for the seek to finish.
        let stride = w as usize * 4;
        buf.resize(stride * h as usize, 0);
        let started = Instant::now();
        let mut seeking = false;
        let mut restarted = false;
        let mut drawn_after = false;
        while started.elapsed() < Duration::from_secs(3) && active() {
            if !current() {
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
                Event::Seek => seeking = true,
                Event::PlaybackRestart if seeking => restarted = true,
                Event::EndFile(..) | Event::Shutdown => return Ok(()),
                _ => {}
            }
        }
        if !finish() || !drawn_after {
            // Later, then: a picture was asked for meanwhile.
            if let Some(time) = look.filter(|_| !drawn_after && started.elapsed() < Duration::from_secs(3)) {
                colours().push_front(time);
            }
            continue;
        }
        if look.is_none() {
            crate::text::trace(&format!("thumbnail {time:.1} {w}x{h}"));
        }
        if tx
            .send(
                Thumb {
                    source: source.to_string(),
                    time,
                    width: w,
                    height: h,
                    pixels: if look.is_none() { buf.clone() } else { Vec::new() },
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
    let previews = Thumbnailer::spawn(source, crate::engine::base_options(), vec![], Origin::Typed, tx).unwrap();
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
