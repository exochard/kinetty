//! The render thread. It owns libmpv's render context, renders a frame when
//! mpv signals one (or the target rectangle changes), and hands the pixels to
//! the writer. Of the ordinary client API it only asks for mpv's clock, so a
//! slow command on the main thread cannot stall video.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::gl::{Api, Surface};
use crate::halo::Behind;
use crate::kitty::{self, Frame, FramePixels, Placement, SharedFrame, Stretch, Transport};
use crate::link::Plan;
use crate::mpv::{Mpv, RenderContext};
use crate::png::Margins;
use crate::term::FrameSender;

pub const VIDEO_IDS: [u32; 2] = [1, 2];
pub const THUMB_ID: u32 = 3;
/// The two ends of a clip, and the pictures around it.
pub const CLIP_IDS: [u32; 3] = [4, 5, 6];
/// The swell of the timeline.
pub const WAVE_ID: u32 = 7;
/// The halos behind the title and the controls, where they are on the film.
pub const HALO_IDS: [u32; 2] = [8, 9];
pub const IMAGE_IDS: [u32; 9] = [1, 2, THUMB_ID, 4, 5, 6, WAVE_ID, 8, 9];
/// Below cell backgrounds, so what is painted over the video hides it.
pub const VIDEO_Z: i32 = -1_073_741_825;
/// Over the film and under the swell, which is under the letters.
pub const HALO_Z: i32 = -2;
pub const WAVE_Z: i32 = -1;

/// The rectangle the main loop wants video drawn into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Target {
    pub width: u32,
    pub height: u32,
    pub place: Placement,
    /// Width and height of one cell.
    pub cell: (u32, u32),
    /// Hidden while a full-screen overlay covers the picture.
    pub visible: bool,
}

/// A picture as it is sent: its size, and how it comes to cover its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Shape {
    width: u32,
    height: u32,
    place: Placement,
    stretch: Option<Stretch>,
}

impl Target {
    /// The target at `scale`. A terminal stretches a picture over whole cells
    /// only, so a small one also gets the rest of the cells it touches.
    fn shape(&self, scale: f64) -> Shape {
        let Target {
            width, height, place, ..
        } = *self;
        if scale >= 1.0 {
            return Shape {
                width,
                height,
                place,
                stretch: None,
            };
        }
        let fit = |offset: u32, size: u32, cell: u32| {
            let cells = (offset + size).div_ceil(cell.max(1));
            let small = |v: u32| (f64::from(v) * scale).round() as u32;
            let (before, whole) = (small(offset), small(cells * cell).max(1));
            let end = small(offset + size).max(before + 1);
            (cells, before, end - before, whole.saturating_sub(end))
        };
        let (cols, left, width, right) = fit(place.x_off, width, self.cell.0);
        let (rows, top, height, bottom) = fit(place.y_off, height, self.cell.1);
        Shape {
            width,
            height,
            place: Placement {
                x_off: 0,
                y_off: 0,
                ..place
            },
            stretch: Some(Stretch {
                cols,
                rows,
                margins: Margins {
                    left,
                    top,
                    right,
                    bottom,
                },
            }),
        }
    }
}

#[derive(Default)]
pub struct Stats {
    /// How often mpv had a new picture.
    pub news: AtomicU64,
    pub frames: AtomicU64,
    /// Width and height of the last picture, in one number.
    pub size: AtomicU64,
    pub render_us: AtomicU64,
    pub readback_us: AtomicU64,
    /// Set after shared memory failed and frames went inline instead.
    pub fell_back: AtomicBool,
    /// A persistent render failure the viewer must hear about.
    pub failure: Mutex<Option<String>>,
    /// mpv is drawing. The first time that takes long: shaders are compiled.
    pub drawing: AtomicBool,
    /// Rendering on the GPU through OpenGL.
    pub gpu: AtomicBool,
    /// The GPU renderer cannot draw and waits for `released` before it goes.
    pub gpu_failed: AtomicBool,
    pub released: AtomicBool,
    /// How bright the film is behind the controls.
    pub behind: Mutex<Behind>,
    /// Why the GPU renderer could not start, when it could not.
    pub gpu_failure: Mutex<Option<String>>,
}

/// The picture on the screen once more, at a size of its own.
pub struct Still {
    size: (u32, u32),
    answer: Sender<Result<Vec<u8>, String>>,
}

/// A picture to draw as opaque RGBA of this size, and where it arrives. That
/// hangs up when nobody will draw it.
pub fn still(size: (u32, u32)) -> (Still, Receiver<Result<Vec<u8>, String>>) {
    let (answer, picture) = mpsc::channel();
    (Still { size, answer }, picture)
}

pub struct Renderer {
    stills: Sender<Still>,
    target: Arc<Mutex<(Target, u64)>>,
    stop: Arc<AtomicBool>,
    signal: Arc<crate::mpv::UpdateSignal>,
    handle: Option<JoinHandle<()>>,
    pub stats: Arc<Stats>,
}

impl Renderer {
    pub fn spawn(
        mpv: Arc<Mpv>,
        screen: kitty::Answers,
        out: FrameSender,
        first: impl FnOnce() + Send + 'static,
    ) -> Result<Self, crate::mpv::Error> {
        let target = Arc::new(Mutex::new((Target::default(), 0u64)));
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Stats::default());
        // Whichever context draws, it is woken through this one.
        let signal = Arc::new(crate::mpv::UpdateSignal::default());
        out.wake(signal.clone());
        let (stills, asked) = mpsc::channel();
        // The GL context belongs to the thread that renders, so the render
        // context is made there.
        let (ready_tx, ready_rx) = mpsc::channel();
        let handle = {
            let (target, stop, stats, signal) = (target.clone(), stop.clone(), stats.clone(), signal.clone());
            std::thread::Builder::new()
                .name("render".into())
                .spawn(move || {
                    let ctx = match open_context(mpv, &stats, &signal) {
                        Ok(ctx) => ctx,
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(()));
                    render_loop(ctx, signal, screen, out, target, asked, stop, stats, first)
                })
                .map_err(|e| crate::mpv::Error {
                    context: "render thread".into(),
                    message: e.to_string(),
                })?
        };
        ready_rx.recv().map_err(|_| crate::mpv::Error {
            context: "render thread".into(),
            message: "stopped before rendering".into(),
        })??;
        Ok(Renderer {
            stills,
            target,
            stop,
            signal,
            handle: Some(handle),
            stats,
        })
    }

    pub fn set_target(&self, t: Target) {
        let mut guard = self.target.lock().unwrap_or_else(|e| e.into_inner());
        if guard.0 != t {
            guard.0 = t;
            guard.1 += 1;
            drop(guard);
            self.signal.notify();
        }
    }

    /// Draw the current picture again; a paused video sends no new one.
    pub fn redraw(&self) {
        self.target.lock().unwrap_or_else(|e| e.into_inner()).1 += 1;
        self.signal.notify();
    }

    /// Draw the picture on the screen for whoever waits for this still.
    pub fn draw(&self, still: Still) {
        let _ = self.stills.send(still);
        self.signal.notify();
    }

    /// Stop the thread and free the render context. Must run before the
    /// last `Arc<Mpv>` is dropped.
    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.signal.notify();
        if let Some(h) = self.handle.take()
            && h.join().is_err()
        {
            crate::text::complain("the render thread panicked");
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// The GPU renderer when a headless OpenGL context opens, else software.
/// KINETTY_RENDERER=software keeps to the software one, and =gpu takes OpenGL
/// even where the processor does its work.
fn open_context(
    mpv: Arc<Mpv>,
    stats: &Stats,
    signal: &Arc<crate::mpv::UpdateSignal>,
) -> Result<RenderContext, crate::mpv::Error> {
    let wanted = std::env::var("KINETTY_RENDERER").unwrap_or_default();
    if wanted != "software" {
        let open = |s| RenderContext::new_gl(mpv.clone(), s, signal.clone()).map_err(|e| e.to_string());
        let surface = |apis: &[Api]| Surface::new(wanted == "gpu", apis);
        // mpv may refuse a context the driver gave.
        let again = |e| surface(&[Api::Es3]).and_then(open).map_err(|_| e);
        let ctx = surface(&[Api::Desktop, Api::Es3]).and_then(|surface| open(surface).or_else(again));
        match ctx {
            Ok(ctx) => {
                stats.gpu.store(true, Ordering::SeqCst);
                return Ok(ctx);
            }
            Err(e) => {
                crate::text::trace(&format!("GPU renderer unavailable ({e}); rendering in software"));
                *stats.gpu_failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
            }
        }
    }
    RenderContext::new_sw(mpv, signal.clone())
}

/// Consecutive failures before the viewer is told the picture stopped.
const FAILURES_BEFORE_REPORT: u32 = 12;

/// From handing over a picture to seeing it, in a terminal on this machine.
const LATENCY: Duration = Duration::from_millis(2);
/// How often to look whether the film stands still.
const LOOK: Duration = Duration::from_millis(250);
/// mpv hands frames over at most this early.
const LONGEST_HOLD: Duration = Duration::from_millis(100);

/// Keep a finished picture until its time: libmpv hands frames over early and
/// unevenly, and shown at once they run ahead of the sound. Anything new to
/// draw ends the wait, and stays signalled.
fn hold(signal: &crate::mpv::UpdateSignal, due: Instant, ahead: Duration) {
    let left = due.saturating_duration_since(Instant::now() + ahead);
    if !left.is_zero() && signal.wait(left.min(LONGEST_HOLD)) {
        signal.notify();
    }
}

#[allow(clippy::too_many_arguments)]
fn render_loop(
    mut ctx: RenderContext,
    signal: Arc<crate::mpv::UpdateSignal>,
    screen: kitty::Answers,
    out: FrameSender,
    target: Arc<Mutex<(Target, u64)>>,
    stills: Receiver<Still>,
    stop: Arc<AtomicBool>,
    stats: Arc<Stats>,
    // Runs once a picture was drawn and handed over.
    first: impl FnOnce(),
) {
    let mut first = Some(first);
    let mut transport = screen.transport;
    let mut seen_gen = 0u64;
    let mut failures = 0u32;
    let mut started = false;
    let mut fresh = Instant::now();
    // The share of its full size that the picture on the screen has.
    let mut shown = 1.0;
    while !stop.load(Ordering::SeqCst) {
        signal.wait(LOOK);
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let new_frame = ctx.frame_ready();
        let (t, generation) = *target.lock().unwrap_or_else(|e| e.into_inner());
        // Before mpv's first frame there would be only black to show.
        started |= new_frame;
        if new_frame {
            stats.news.fetch_add(1, Ordering::SeqCst);
            fresh = Instant::now();
            out.film(fresh);
        }
        // It may take a frame that was waiting, so the screen is drawn again.
        while started && let Ok(Still { size: (w, h), answer }) = stills.try_recv() {
            let len = w as usize * h as usize * 4;
            let mut pixels = Vec::new();
            let drawn = match pixels.try_reserve_exact(len) {
                Ok(()) => {
                    pixels.resize(len, 0);
                    ctx.render(w, h, w as usize * 4, &mut pixels).map_err(|e| e.to_string())
                }
                Err(_) => Err("out of memory".into()),
            };
            let _ = answer.send(drawn.map(|()| pixels));
            seen_gen = 0;
            signal.notify();
        }
        let resized = generation != seen_gen;
        // What is left on the screen gets the time its link needs.
        let moving = fresh.elapsed() < out.standing();
        // Measured with nothing else on its way, the link may have room for more.
        let better = || out.plan(t.width, t.height, false).scale > shown;
        let there = t.visible && t.width > 0 && t.height > 0;
        // The link learns from every plan, so there is none for no picture.
        let sharpen = there && shown < 1.0 && !moving && out.arrived() && out.quiet() && better();
        if !started || !(new_frame || resized || sharpen) || !there {
            if resized {
                seen_gen = generation;
            }
            continue;
        }
        seen_gen = generation;
        let due = ctx.frame_due().map(|left| Instant::now() + left).filter(|_| new_frame);
        let plan = match transport {
            Transport::SharedMemory => Plan::WHOLE,
            Transport::Direct => out.plan(t.width, t.height, moving),
        };
        let shape = t.shape(plan.scale);
        let stride = shape.width as usize * 4;
        let len = stride * shape.height as usize;
        let began = Instant::now();
        stats.drawing.store(true, Ordering::SeqCst);
        let pixels = match transport {
            Transport::SharedMemory => match render_shared(&mut ctx, t, stride, len) {
                Ok(p) => Ok(p),
                Err(Fault::Memory(e)) => {
                    // Shared memory ran out or is refused: the terminal can
                    // still take the same frame inline.
                    transport = Transport::Direct;
                    stats.drawing.store(false, Ordering::SeqCst);
                    stats.fell_back.store(true, Ordering::SeqCst);
                    crate::text::trace(&format!("shared memory failed ({e}); using direct transport"));
                    seen_gen = 0;
                    signal.notify();
                    continue;
                }
                Err(Fault::Render(e)) => Err(e),
            },
            Transport::Direct => {
                let mut scratch = out.video_buffer(len);
                match ctx.render(shape.width, shape.height, stride, &mut scratch) {
                    Ok(()) => Ok(FramePixels::Bytes(scratch)),
                    Err(e) => Err(e.to_string()),
                }
            }
        };
        stats.drawing.store(false, Ordering::SeqCst);
        let pixels = match fault(&ctx, &stats).map_or(pixels, Err) {
            Ok(mut p) => {
                measure(&stats, &mut p, &shape, &t);
                if failures >= FAILURES_BEFORE_REPORT {
                    *stats.failure.lock().unwrap_or_else(|e| e.into_inner()) = None;
                }
                failures = 0;
                p
            }
            // A GL context that opened but cannot draw will not start to; the
            // software renderer takes over for the rest of the session.
            Err(e) if ctx.is_gpu() => {
                crate::text::trace(&format!("GPU rendering failed ({e}); rendering in software"));
                // The player tells mpv first, see `App::tick`.
                stats.gpu_failed.store(true, Ordering::SeqCst);
                while !stats.released.load(Ordering::SeqCst) {
                    if stop.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                let mpv = ctx.mpv();
                drop(ctx);
                ctx = match RenderContext::new_sw(mpv, signal.clone()) {
                    Ok(c) => c,
                    Err(sw) => {
                        *stats.failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(sw.to_string());
                        return;
                    }
                };
                stats.gpu.store(false, Ordering::SeqCst);
                *stats.gpu_failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                seen_gen = 0;
                started = false;
                continue;
            }
            Err(e) => {
                failures += 1;
                if failures == FAILURES_BEFORE_REPORT {
                    *stats.failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                }
                // Retry on the next update instead of spinning.
                std::thread::sleep(Duration::from_millis(50));
                seen_gen = 0;
                continue;
            }
        };
        stats
            .render_us
            .fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        if ctx.is_gpu() {
            stats
                .readback_us
                .fetch_add(ctx.readback.as_micros() as u64, Ordering::Relaxed);
        }
        stats.frames.fetch_add(1, Ordering::Relaxed);
        if let Some(due) = due {
            hold(&signal, due, LATENCY + out.lead());
        }
        // A resize can finish while libmpv is still drawing the old size.
        // Leave the displayed image in place until the new target is ready.
        let latest = target.lock().unwrap_or_else(|e| e.into_inner()).0;
        if latest != t {
            continue;
        }
        let size = u64::from(shape.width) << 32 | u64::from(shape.height);
        stats.size.store(size, Ordering::Relaxed);
        shown = plan.scale;
        let frame = Frame {
            width: shape.width,
            height: shape.height,
            pixels,
            place: shape.place,
            stretch: shape.stretch,
            png: Some(plan.png),
            z: VIDEO_Z,
            image_id: VIDEO_IDS[0],
            transient: screen.transient,
        };
        if !out.put(frame) {
            break;
        }
        if let Some(first) = first.take() {
            first();
        }
    }
}

/// Measure what is behind the controls, if they need it.
fn measure(stats: &Stats, pixels: &mut FramePixels, shape: &Shape, target: &Target) {
    let behind = || stats.behind.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let Some(place) = behind().due(now) else {
        return behind().miss();
    };
    let bytes = match pixels {
        FramePixels::Shared(shm) => &*shm.bytes(),
        FramePixels::Bytes(bytes) | FramePixels::Png(bytes) | FramePixels::Clear(bytes) => bytes,
    };
    let seen = place.measure(bytes, (shape.width, shape.height), target);
    behind().put(&place, seen, now);
}

enum Fault {
    Memory(String),
    Render(String),
}

/// The size of a saved picture. A file can claim any shape for its pixels, so
/// that a few bytes ask for more memory than there is.
pub fn still_size(width: f64, height: f64) -> (u32, u32) {
    const SIDE: f64 = 16384.0;
    // Twice what an 8K film has.
    const PIXELS: f64 = 66e6;
    let (width, height) = (width.max(1.0), height.max(1.0));
    let fits = (SIDE / width)
        .min(SIDE / height)
        .min((PIXELS / width / height).sqrt())
        .min(1.0);
    let side = |v: f64| (v * fits).round().max(1.0) as u32;
    (side(width), side(height))
}

/// Debug builds fail the GPU renderer after the pictures `KINETTY_FAIL_GPU`
/// names, so a test can watch the software one take over.
fn fault(ctx: &RenderContext, stats: &Stats) -> Option<String> {
    let after = std::env::var("KINETTY_FAIL_GPU")
        .ok()
        .filter(|_| cfg!(debug_assertions) && ctx.is_gpu())?;
    let drawn = stats.frames.load(Ordering::Relaxed);
    after
        .parse()
        .is_ok_and(|n: u64| drawn >= n)
        .then(|| "asked to fail".into())
}

fn render_shared(ctx: &mut RenderContext, t: Target, stride: usize, len: usize) -> Result<FramePixels, Fault> {
    let mut shm = SharedFrame::create(len).map_err(|e| Fault::Memory(e.to_string()))?;
    ctx.render(t.width, t.height, stride, shm.bytes())
        .map_err(|e| Fault::Render(e.to_string()))?;
    Ok(FramePixels::Shared(shm))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_picture_covers_the_place_of_the_large_one() {
        let target = Target {
            width: 1066,
            height: 600,
            place: Placement {
                col: 3,
                row: 2,
                x_off: 7,
                y_off: 5,
            },
            cell: (11, 23),
            visible: true,
        };
        assert_eq!(target.shape(1.0).stretch, None);
        for step in 1..=12 {
            let scale = 0.5f64.powf(f64::from(step) / 4.0);
            let shape = target.shape(scale);
            let Stretch { cols, rows, margins } = shape.stretch.unwrap();
            assert_eq!((shape.place.col, shape.place.row), (3, 2));
            assert_eq!((shape.place.x_off, shape.place.y_off), (0, 0));
            // What the terminal makes of it, against where it belongs.
            let check = |cells: u32, cell: u32, before: u32, size: u32, after: u32, from: u32, to: u32| {
                let stretch = f64::from(cells * cell) / f64::from(before + size + after);
                let start = f64::from(before) * stretch;
                let end = f64::from(before + size) * stretch;
                let near = 0.75 / scale;
                assert!((start - f64::from(from)).abs() <= near, "{scale}: {start} for {from}");
                assert!((end - f64::from(to)).abs() <= near, "{scale}: {end} for {to}");
            };
            check(cols, 11, margins.left, shape.width, margins.right, 7, 7 + 1066);
            check(rows, 23, margins.top, shape.height, margins.bottom, 5, 5 + 600);
        }
    }

    #[test]
    fn a_saved_picture_has_the_size_of_the_film_within_reason() {
        for size in [(1920, 1080), (7680, 4320), (1, 1), (16384, 1)] {
            assert_eq!(still_size(size.0.into(), size.1.into()), size);
        }
        for size in [
            (15_728_160.0, 2160.0),
            (16.0, 268_427_264.0),
            (1e9, 1e9),
            (0.0, f64::NAN),
        ] {
            let (w, h) = still_size(size.0, size.1);
            assert!((1..=16384).contains(&w) && (1..=16384).contains(&h), "{w}x{h}");
            assert!(u64::from(w) * u64::from(h) <= 67_000_000, "{w}x{h}");
        }
    }

    #[test]
    fn a_picture_waits_for_its_time_unless_something_new_comes() {
        let signal = crate::mpv::UpdateSignal::default();
        let ms = Duration::from_millis;
        let took = |due: Duration, ahead: Duration| {
            let start = Instant::now();
            hold(&signal, start + due, ahead);
            start.elapsed()
        };
        let held = took(ms(40), ms(10));
        assert!((ms(29)..ms(45)).contains(&held), "{held:?}");
        assert!(took(ms(5), ms(10)) < ms(5), "a late picture waited");
        assert!(took(ms(5000), ms(0)) < ms(200), "an odd time stopped the picture");
        signal.notify();
        assert!(took(ms(90), ms(0)) < ms(20), "a new target waited");
        assert!(signal.wait(ms(0)), "the reason to draw was lost");
    }
}
