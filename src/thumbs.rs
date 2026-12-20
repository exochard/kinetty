//! Timeline preview pictures, decoded by a second, silent mpv core so the
//! main picture never waits for them. Only the newest request is kept; a
//! request that is superseded while decoding is dropped.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::mpv::{Event, Mpv, RenderContext};

pub struct Thumb {
    /// The source the picture came from, so stale ones can be dropped.
    pub source: String,
    pub time: f64,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

#[derive(Default)]
struct Slot {
    want: Mutex<Option<(f64, u32, u32)>>,
    cond: Condvar,
}

pub struct Thumbnailer {
    slot: Arc<Slot>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Thumbnailer {
    pub fn spawn<T: From<Thumb> + Send + 'static>(
        source: String,
        mut options: Vec<(String, String)>,
        headers: Vec<String>,
        tx: Sender<T>,
    ) -> std::io::Result<Self> {
        options.retain(|(k, _)| !matches!(k.as_str(), "hwdec" | "start" | "vf"));
        for (k, v) in [
            ("audio", "no"),
            ("sid", "no"),
            ("pause", "yes"),
            ("hr-seek", "no"),
            ("hwdec", "no"),
            ("vd-lavc-skiploopfilter", "all"),
            ("vd-lavc-fast", "yes"),
            ("demuxer-readahead-secs", "0"),
            ("cache", "no"),
            ("ytdl", "no"),
        ] {
            options.push((k.into(), v.into()));
        }
        let slot = Arc::new(Slot::default());
        let stop = Arc::new(AtomicBool::new(false));
        let handle = {
            let (slot, stop) = (slot.clone(), stop.clone());
            std::thread::Builder::new().name("thumbnails".into()).spawn(move || {
                // Previews are optional; playback goes on without them.
                if let Err(e) = run(&source, &options, &headers, &slot, &stop, &tx) {
                    crate::text::trace(&format!("thumbnails stopped: {e}"));
                }
            })?
        };
        Ok(Thumbnailer {
            slot,
            stop,
            handle: Some(handle),
        })
    }

    /// Ask for a picture at `time`, replacing any earlier request.
    pub fn request(&self, time: f64, width: u32, height: u32) {
        *self.slot.want.lock().unwrap_or_else(|e| e.into_inner()) = Some((time, width, height));
        self.slot.cond.notify_one();
    }

    pub fn cancel(&self) {
        *self.slot.want.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

impl Drop for Thumbnailer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.slot.cond.notify_one();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn run<T: From<Thumb>>(
    source: &str,
    options: &[(String, String)],
    headers: &[String],
    slot: &Slot,
    stop: &AtomicBool,
    tx: &Sender<T>,
) -> Result<(), crate::mpv::Error> {
    let mpv = Arc::new(Mpv::new(options)?);
    for h in headers {
        mpv.command(&["change-list", "http-header-fields", "append", h])?;
    }
    let mut ctx = RenderContext::new_sw(mpv.clone())?;
    mpv.command(&["loadfile", source])?;
    // Wait for the file to open before taking requests.
    let opened = Instant::now();
    loop {
        if stop.load(Ordering::SeqCst) || opened.elapsed() > Duration::from_secs(20) {
            return Ok(());
        }
        match mpv.wait_event(0.25) {
            Event::FileLoaded => {
                crate::text::trace("thumbnails ready");
                break;
            }
            Event::EndFile(_) | Event::Shutdown => return Ok(()),
            _ => {}
        }
    }
    let mut buf = Vec::new();
    while !stop.load(Ordering::SeqCst) {
        let want = {
            let guard = slot.want.lock().unwrap_or_else(|e| e.into_inner());
            let (mut guard, _) = slot
                .cond
                .wait_timeout_while(guard, Duration::from_millis(500), |w| {
                    w.is_none() && !stop.load(Ordering::SeqCst)
                })
                .unwrap_or_else(|e| e.into_inner());
            guard.take()
        };
        let Some((time, w, h)) = want else { continue };
        if mpv
            .command(&["seek", &format!("{time:.3}"), "absolute+keyframes"])
            .is_err()
        {
            continue;
        }
        // libmpv's video output only advances when frames are rendered, so
        // render while waiting for the seek to finish.
        let stride = w as usize * 4;
        buf.resize(stride * h as usize, 0);
        let started = Instant::now();
        let mut restarted = false;
        let mut drawn_after = false;
        while started.elapsed() < Duration::from_secs(3) && !stop.load(Ordering::SeqCst) {
            // A newer request makes this one pointless.
            if slot.want.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
                break;
            }
            if ctx.frame_ready() {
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
                Event::PlaybackRestart => restarted = true,
                Event::EndFile(_) | Event::Shutdown => return Ok(()),
                _ => {}
            }
        }
        if !(restarted && drawn_after) {
            // Not ready yet (the file was still opening); retry unless a
            // newer request took its place.
            let mut want = slot.want.lock().unwrap_or_else(|e| e.into_inner());
            if want.is_none() && !stop.load(Ordering::SeqCst) {
                *want = Some((time, w, h));
            }
            continue;
        }
        crate::text::trace(&format!("thumbnail {time:.1} {w}x{h}"));
        crate::kitty::make_opaque(&mut buf);
        if tx
            .send(
                Thumb {
                    source: source.to_string(),
                    time,
                    width: w,
                    height: h,
                    pixels: buf.clone(),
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
