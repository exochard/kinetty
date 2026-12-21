//! The render thread. It owns libmpv's render context, renders a frame when
//! mpv signals one (or the target rectangle changes), and hands the pixels to
//! the writer. It never calls the ordinary client API, so a slow command on
//! the main thread cannot stall video.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::kitty::{self, Frame, FramePixels, Placement, SharedFrame, Transport};
use crate::mpv::{Mpv, RenderContext};
use crate::term::FrameSender;

pub const VIDEO_IDS: [u32; 2] = [1, 2];
pub const THUMB_ID: u32 = 3;
pub const IMAGE_IDS: [u32; 3] = [1, 2, THUMB_ID];
/// Below cell backgrounds, so panels drawn over the video hide it.
pub const VIDEO_Z: i32 = -1_073_741_825;

/// The rectangle the main loop wants video drawn into.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Target {
    pub width: u32,
    pub height: u32,
    pub place: Placement,
    /// Hidden while a full-screen overlay covers the picture.
    pub visible: bool,
    /// Start row in the picture and length in terminal pixels.
    pub fade: Option<(u32, u32)>,
    pub menu: Option<MenuShade>,
    pub light: bool,
}

/// Right-aligned menu bounds in video pixels. The shade extends to the right edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MenuShade {
    pub left: u32,
    pub top: u32,
    pub bottom: u32,
    pub feather: u32,
    pub tint: [u8; 3],
}

#[derive(Default)]
pub struct Stats {
    pub frames: AtomicU64,
    pub render_us: AtomicU64,
    pub readback_us: AtomicU64,
    /// Set after shared memory failed and frames went inline instead.
    pub fell_back: AtomicBool,
    /// A persistent render failure the viewer must hear about.
    pub failure: Mutex<Option<String>>,
    /// Rendering on the GPU through OpenGL.
    pub gpu: AtomicBool,
    /// Why the GPU renderer could not start, when it could not.
    pub gpu_failure: Mutex<Option<String>>,
}

pub struct Renderer {
    target: Arc<Mutex<(Target, u64)>>,
    stop: Arc<AtomicBool>,
    signal: Arc<crate::mpv::UpdateSignal>,
    handle: Option<JoinHandle<()>>,
    pub stats: Arc<Stats>,
}

impl Renderer {
    pub fn spawn(mpv: Arc<Mpv>, transport: Transport, out: FrameSender) -> Result<Self, crate::mpv::Error> {
        let target = Arc::new(Mutex::new((Target::default(), 0u64)));
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Stats::default());
        // The GL context belongs to the thread that renders, so the render
        // context is made there and only its signal comes back.
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let handle = {
            let (target, stop, stats) = (target.clone(), stop.clone(), stats.clone());
            std::thread::Builder::new()
                .name("render".into())
                .spawn(move || {
                    let ctx = match open_context(mpv, &stats) {
                        Ok(ctx) => ctx,
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(ctx.signal()));
                    render_loop(ctx, transport, out, target, stop, stats)
                })
                .map_err(|e| crate::mpv::Error {
                    context: "render thread".into(),
                    message: e.to_string(),
                })?
        };
        let signal = ready_rx.recv().map_err(|_| crate::mpv::Error {
            context: "render thread".into(),
            message: "stopped before rendering".into(),
        })??;
        Ok(Renderer {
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
/// KINETTY_RENDERER=software keeps to the software one.
fn open_context(mpv: Arc<Mpv>, stats: &Stats) -> Result<RenderContext, crate::mpv::Error> {
    let wanted_gpu = std::env::var("KINETTY_RENDERER").map_or(true, |v| v != "software");
    if wanted_gpu {
        match crate::gl::Surface::new().and_then(|s| RenderContext::new_gl(mpv.clone(), s).map_err(|e| e.to_string())) {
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
    RenderContext::new_sw(mpv)
}

/// Consecutive failures before the viewer is told the picture stopped.
const FAILURES_BEFORE_REPORT: u32 = 12;

fn render_loop(
    mut ctx: RenderContext,
    mut transport: Transport,
    out: FrameSender,
    target: Arc<Mutex<(Target, u64)>>,
    stop: Arc<AtomicBool>,
    stats: Arc<Stats>,
) {
    let mut signal = ctx.signal();
    let mut seen_gen = 0u64;
    let mut failures = 0u32;
    while !stop.load(Ordering::SeqCst) {
        signal.wait(Duration::from_millis(250));
        if stop.load(Ordering::SeqCst) {
            break;
        }
        let new_frame = ctx.frame_ready();
        let (t, generation) = *target.lock().unwrap_or_else(|e| e.into_inner());
        let resized = generation != seen_gen;
        if !(new_frame || resized) || !t.visible || t.width == 0 || t.height == 0 {
            if resized {
                seen_gen = generation;
            }
            continue;
        }
        seen_gen = generation;
        let stride = t.width as usize * 4;
        let len = stride * t.height as usize;
        let started = Instant::now();
        let pixels = match transport {
            Transport::SharedMemory => match render_shared(&mut ctx, t, stride, len) {
                Ok(p) => Ok(p),
                Err(Fault::Memory(e)) => {
                    // Shared memory ran out or is refused: the terminal can
                    // still take the same frame inline.
                    transport = Transport::Direct;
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
                match ctx.render(t.width, t.height, stride, &mut scratch) {
                    Ok(()) => {
                        finish_frame(&mut scratch, t);
                        Ok(FramePixels::Bytes(scratch))
                    }
                    Err(e) => Err(e.to_string()),
                }
            }
        };
        let pixels = match pixels {
            Ok(p) => {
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
                let mpv = ctx.mpv();
                drop(ctx);
                ctx = match RenderContext::new_sw(mpv) {
                    Ok(c) => c,
                    Err(sw) => {
                        *stats.failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(sw.to_string());
                        return;
                    }
                };
                stats.gpu.store(false, Ordering::SeqCst);
                *stats.gpu_failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(e);
                signal = ctx.signal();
                seen_gen = 0;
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
            .fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        if ctx.is_gpu() {
            stats
                .readback_us
                .fetch_add(ctx.readback.as_micros() as u64, Ordering::Relaxed);
        }
        stats.frames.fetch_add(1, Ordering::Relaxed);
        // A resize can finish while libmpv is still drawing the old size.
        // Leave the displayed image in place until the new target is ready.
        let latest = target.lock().unwrap_or_else(|e| e.into_inner()).0;
        if (latest.width, latest.height, latest.place) != (t.width, t.height, t.place) {
            continue;
        }
        let frame = Frame {
            width: t.width,
            height: t.height,
            pixels,
            place: t.place,
            z: VIDEO_Z,
            image_id: VIDEO_IDS[0],
        };
        if !out.put(frame) {
            break;
        }
    }
}

// Keep the picture continuous behind the controls. Fuse the fade with the
// alpha pass so hiding the controls costs no extra pixel work.
fn finish_frame(bytes: &mut [u8], target: Target) {
    finish_controls(bytes, target);
    let Some(m) = target.menu else { return };
    let start = m.left.saturating_sub(m.feather);
    let top = m.top.saturating_sub(m.feather);
    let end = m.bottom.saturating_add(m.feather).min(target.height);
    if start >= target.width || top >= end {
        return;
    }
    let stride = target.width as usize * 4;
    let falloff = |distance: u32| {
        let t = (distance as f32 / m.feather.max(1) as f32).min(1.0);
        1.0 - t * t * (3.0 - 2.0 * t)
    };
    for y in top..end {
        let alpha = 224.0 * falloff(m.top.saturating_sub(y).max(y.saturating_sub(m.bottom)));
        let row = &mut bytes[y as usize * stride + start as usize * 4..(y as usize + 1) * stride];
        let (edge, body) = row.as_chunks_mut::<4>().0.split_at_mut((m.left - start) as usize);
        let blend = |px: &mut [u8; 4], a: u16| {
            for (c, tint) in px.iter_mut().zip(m.tint) {
                *c = ((u16::from(*c) * (256 - a) + u16::from(tint) * a) >> 8) as u8;
            }
        };
        for (i, px) in edge.iter_mut().rev().enumerate() {
            blend(px, (alpha * falloff(i as u32 + 1)) as u16);
        }
        for px in body {
            blend(px, alpha as u16);
        }
    }
}

fn finish_controls(bytes: &mut [u8], target: Target) {
    let Some((start, length)) = target.fade.filter(|&(y, h)| y < target.height && h > 0) else {
        return kitty::make_opaque(bytes);
    };
    let stride = target.width as usize * 4;
    let (picture, bottom) = bytes.split_at_mut(start as usize * stride);
    kitty::make_opaque(picture);
    for (row, line) in bottom.chunks_exact_mut(stride).enumerate() {
        let t = (row as f32 / length as f32).min(1.0);
        let gain = (256.0 - 188.0 * t * t * (3.0 - 2.0 * t)) as u16;
        for px in line.as_chunks_mut::<4>().0 {
            for c in &mut px[..3] {
                let lift = if target.light { 255 * (256 - gain) } else { 0 };
                *c = ((u16::from(*c) * gain + lift) >> 8) as u8;
            }
            px[3] = 255;
        }
    }
}

enum Fault {
    Memory(String),
    Render(String),
}

fn render_shared(ctx: &mut RenderContext, t: Target, stride: usize, len: usize) -> Result<FramePixels, Fault> {
    let shm = SharedFrame::create(len).map_err(|e| Fault::Memory(e.to_string()))?;
    let mut map = shm.map().map_err(|e| Fault::Memory(e.to_string()))?;
    let bytes = map.bytes();
    ctx.render(t.width, t.height, stride, bytes)
        .map_err(|e| Fault::Render(e.to_string()))?;
    finish_frame(bytes, t);
    drop(map);
    Ok(FramePixels::Shared(shm))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_softens_only_the_right_edge_and_preserves_video_detail() {
        let mut pixels = [255; 8 * 8 * 4];
        pixels[4 * (4 * 8 + 7)] = 0;
        finish_frame(
            &mut pixels,
            Target {
                width: 8,
                height: 8,
                menu: Some(MenuShade {
                    left: 5,
                    top: 3,
                    bottom: 5,
                    feather: 2,
                    tint: [20, 20, 40],
                }),
                ..Target::default()
            },
        );
        let at = |x: usize, y: usize| pixels.as_chunks::<4>().0[y * 8 + x];
        assert_eq!(at(3, 4), [255; 4]);
        assert_eq!(at(6, 1), [255; 4]);
        assert!(at(4, 4)[0] > at(5, 4)[0]);
        assert!(at(6, 4)[0] > at(7, 4)[0]);
        assert_eq!(at(6, 4)[3], 255);
    }

    #[test]
    fn controls_fade_only_the_lower_picture() {
        let mut t = Target {
            width: 1,
            height: 8,
            fade: Some((3, 5)),
            ..Target::default()
        };
        let mut pixels = [200; 32];
        finish_frame(&mut pixels, t);
        let rows = pixels.as_chunks::<4>().0;
        assert!(rows[..4].iter().all(|p| *p == [200, 200, 200, 255]));
        assert!(rows[3..].windows(2).all(|p| p[0][0] > p[1][0]));
        assert!(rows.iter().all(|p| p[0] > 0 && p[3] == 255));
        t.fade = None;
        pixels.fill(200);
        finish_frame(&mut pixels, t);
        assert!(pixels.as_chunks::<4>().0.iter().all(|p| *p == [200, 200, 200, 255]));
    }
}
