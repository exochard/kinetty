//! Sample only while the inspector is open. Keep mpv calls and /proc reads
//! out of layout, which also runs for mouse hit testing.
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::{kitty::Transport, mpv::Mpv, render::Stats, term::Writer};

#[derive(Default)]
pub struct Inspector {
    last: Option<(Instant, u64)>,
    pub rows: Vec<(&'static str, Option<String>)>,
}

fn mib(bytes: f64) -> String {
    format!("{:.1} MiB", bytes / 1048576.0)
}

fn memory() -> Option<String> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let rss = status.lines().find_map(|s| s.strip_prefix("VmRSS:"))?;
    Some(mib(rss.split_whitespace().next()?.parse::<f64>().ok()? * 1024.0))
}

fn field(text: &str) -> Option<String> {
    let text = crate::text::clean(text);
    (!text.is_empty() && !text.contains("://")).then_some(text)
}

impl Inspector {
    fn add(&mut self, label: &'static str, value: Option<String>) {
        self.rows.push((label, Some(value.unwrap_or_else(|| "—".into()))));
    }

    pub fn hide(&mut self) {
        self.last = None;
    }

    pub fn refresh(
        &mut self,
        engine: &Mpv,
        stats: &Stats,
        writer: &Writer,
        transport: Transport,
        declared: Option<u64>,
    ) -> bool {
        let now = Instant::now();
        if self
            .last
            .is_some_and(|(t, _)| now.duration_since(t) < Duration::from_secs(1))
        {
            return false;
        }
        let (sent, replaced, write_us) = writer.video_counts();
        let rate = self
            .last
            .map(|(t, n)| (sent - n) as f64 / now.duration_since(t).as_secs_f64());
        self.last = Some((now, sent));
        let prop = |name| engine.property(name).and_then(|v| field(&v));
        let number = |name| {
            prop(name)
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
        };
        let object = |name| {
            engine
                .property(name)
                .and_then(|v| serde_json::from_str::<Value>(&v).ok())
                .unwrap_or_default()
        };
        let video = object("video-params");
        let cache = object("demuxer-cache-state");
        let attr = |name: &str| video[name].as_str().and_then(field);
        let dims = video["w"]
            .as_u64()
            .zip(video["h"].as_u64())
            .map(|(w, h)| format!("{w}×{h}"));
        let frames = stats.frames.load(Ordering::Relaxed);
        let render = stats.render_us.load(Ordering::Relaxed);
        let gpu = stats.gpu.load(Ordering::Relaxed);
        let renderer = if gpu {
            "OpenGL"
        } else if stats.gpu_failure.lock().is_ok_and(|f| f.is_some()) {
            "software (GPU unavailable)"
        } else {
            "software"
        };
        let delivery = match transport {
            Transport::SharedMemory if stats.fell_back.load(Ordering::Relaxed) => "direct (fallback)",
            Transport::SharedMemory => "shared memory",
            Transport::Direct => "direct",
        };
        self.rows.clear();
        self.add("Resolution", dims);
        self.add("Codec", prop("video-format"));
        self.add("Profile", prop("current-tracks/video/codec-profile"));
        // Frames that stay on the GPU name what they hold apart.
        self.add("Pixel format", attr("hw-pixelformat").or_else(|| attr("pixelformat")));
        self.add("Matrix", attr("colormatrix"));
        self.add("Primaries", attr("primaries"));
        self.add("Transfer", attr("gamma"));
        self.add("Range", attr("colorlevels"));
        self.add("Source rate", number("container-fps").map(|v| format!("{v:.3} fps")));
        self.add(
            "Measured video",
            number("video-bitrate").map(|v| format!("{:.2} Mb/s", v / 1e6)),
        );
        self.add(
            "Declared stream",
            declared.map(|v| format!("{:.2} Mb/s", v as f64 / 1e6)),
        );
        self.add(
            "Decoder",
            prop("hwdec-current").map(|s| if s == "no" { "software".into() } else { s }),
        );
        self.rows.push(("Output", None));
        self.add("Renderer", Some(renderer.into()));
        self.add("Scaler setting", prop(if gpu { "scale" } else { "sws-scaler" }));
        self.add("Transport", Some(delivery.into()));
        if delivery != "shared memory" {
            let size = stats.size.load(Ordering::Relaxed);
            let format = if writer.compresses() { "PNG" } else { "RGB" };
            self.add(
                "Sent as",
                (size > 0).then(|| format!("{format} {}×{}", size >> 32, size as u32)),
            );
            self.add(
                "Link",
                writer
                    .link()
                    .map(|(rate, trip)| format!("{:.1} MB/s · {:.0} ms away", rate / 1e6, trip * 500.0)),
            );
        }
        self.add("Rendered", Some(frames.to_string()));
        self.add(
            "Written",
            Some(rate.map_or_else(|| sent.to_string(), |v| format!("{sent} · {v:.1}/s"))),
        );
        self.add("Replaced", Some(replaced.to_string()));
        self.add("Decoder drops", prop("decoder-frame-drop-count"));
        self.add("Output drops", prop("frame-drop-count"));
        self.add("Delayed", prop("vo-delayed-frame-count"));
        self.add(
            "Render + wait",
            (frames > 0).then(|| format!("{:.2} ms", render as f64 / frames as f64 / 1000.0)),
        );
        self.add(
            "Encode + flush",
            (sent > 0).then(|| format!("{:.2} ms", write_us as f64 / sent as f64 / 1000.)),
        );
        if gpu && frames > 0 {
            let us = stats.readback_us.load(Ordering::Relaxed);
            self.add("Readback", Some(format!("{:.2} ms", us as f64 / frames as f64 / 1000.)));
        }
        self.rows.push(("Resources", None));
        self.add(
            "Buffer ahead",
            cache["cache-duration"]
                .as_f64()
                .filter(|v| *v >= 0.0)
                .map(|v| format!("{v:.1} s")),
        );
        self.add("Demux cache", cache["total-bytes"].as_f64().map(mib));
        self.add(
            "Input rate",
            number("cache-speed").map(|v| format!("{:.2} MB/s", v / 1e6)),
        );
        self.add("Player RSS", memory());
        true
    }
}
