//! Extract a selected text track off the playback thread. The child can
//! only read a local container and writes WebVTT into a private pipe.
use crate::cues::{Transcript, decode};
use crate::engine::Slot;
use crate::mpv::Mpv;
use crate::text::to_path;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

#[derive(Clone, PartialEq, Eq)]
pub enum Source {
    Sidecar(String, Option<std::time::SystemTime>),
    Embedded(String, usize),
}

impl Source {
    /// The track that shows in a slot.
    pub fn of(mpv: &Mpv, slot: Slot) -> Option<Self> {
        let track = if slot == Slot::Second { "sub2" } else { "sub" };
        let about = |what: &str| mpv.property(&format!("current-tracks/{track}/{what}"));
        if let Some(path) = about("external-filename").filter(|p| !p.is_empty()) {
            let meta = std::fs::metadata(to_path(&path)).ok()?;
            return meta.is_file().then(|| Self::Sidecar(path, meta.modified().ok()));
        }
        let path = mpv.property("path")?;
        if path.contains("://") || !to_path(&path).is_file() {
            return None;
        }
        let index = about("ff-index")?.parse().ok()?;
        Some(Self::Embedded(path, index))
    }
}

/// What the text is read for.
pub enum Then {
    /// Show the lines that hold this.
    Browse(String),
    /// Go to the next one of them.
    Find(String),
    /// Hear the last so many lines again, counted from when somebody asked, in
    /// the track's own clock.
    Replay { slot: Slot, lines: usize, now: f64 },
    /// Show what is said at the ends of a clip.
    Clip(Slot),
}

impl Then {
    pub fn slot(&self) -> Slot {
        match self {
            Then::Replay { slot, .. } | Then::Clip(slot) => *slot,
            Then::Browse(_) | Then::Find(_) => Slot::Subtitles,
        }
    }
}

pub struct Load {
    pub source: Source,
    pub then: Then,
    child: Option<Child>,
    reader: Option<JoinHandle<std::io::Result<Option<Transcript>>>>,
    done: Arc<AtomicBool>,
}

impl Load {
    /// `wake` runs on the reader thread once the text is ready to collect.
    pub fn start(source: Source, then: Then, wake: impl FnOnce() + Send + 'static) -> Result<Self, &'static str> {
        let mut child = None;
        // The thread also opens the file, which a dead disk can hold up.
        let bytes: Box<dyn FnOnce() -> std::io::Result<Vec<u8>> + Send> = match &source {
            Source::Sidecar(path, _) => {
                let path = to_path(path);
                Box::new(move || std::fs::read(path))
            }
            Source::Embedded(path, index) => {
                let mut proc = Command::new("ffmpeg")
                    .args([
                        "-nostdin",
                        "-v",
                        "error",
                        "-protocol_whitelist",
                        "file,pipe",
                        "-format_whitelist",
                        "matroska,webm,mov,mp4,m4a,3gp,3g2,mj2,avi,mpegts,ogg,mpeg,asf",
                        "-i",
                    ])
                    .arg(to_path(path))
                    .args(["-map", &format!("0:{index}"), "-f", "webvtt", "pipe:1"])
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .stdout(Stdio::piped())
                    .spawn()
                    .map_err(|_| "Embedded dialogue needs ffmpeg")?;
                let mut pipe = proc.stdout.take().expect("piped stdout");
                child = Some(proc);
                Box::new(move || {
                    let mut bytes = Vec::new();
                    pipe.read_to_end(&mut bytes).map(|_| bytes)
                })
            }
        };
        let mut load = Self {
            source,
            then,
            child,
            reader: None,
            done: Arc::default(),
        };
        let done = load.done.clone();
        load.reader = Some(
            std::thread::Builder::new()
                .name("dialogue".into())
                .spawn(move || {
                    let transcript = bytes().map(|b| decode(b).map(|text| Transcript::parse(&text)));
                    done.store(true, Ordering::SeqCst);
                    wake();
                    transcript
                })
                .map_err(|_| "Cannot start subtitle reader")?,
        );
        Ok(load)
    }

    pub fn ready(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    pub fn read(&mut self, mpv: &Mpv) -> Result<Transcript, &'static str> {
        let result = self
            .reader
            .take()
            .expect("ready subtitle reader")
            .join()
            .ok()
            .and_then(Result::ok);
        if let Some(mut child) = self.child.take() {
            if result.is_none() {
                let _ = child.kill();
            }
            if !child.wait().is_ok_and(|s| s.success()) {
                return Err("Cannot extract text from this track");
            }
        }
        match result.ok_or("Cannot read subtitles")? {
            Some(transcript) => Ok(transcript),
            // mpv detected or was told the encoding when it opened the file.
            None => mpv
                .property("sub-lines")
                .and_then(|lines| Transcript::from_mpv(&lines))
                .ok_or("These subtitles are not UTF-8"),
        }
    }
}

impl Drop for Load {
    fn drop(&mut self) {
        // Whoever is still reading may be held up, and is not waited for.
        if let Some(mut proc) = self.child.take() {
            let _ = proc.kill();
            std::thread::spawn(move || proc.wait());
        }
    }
}
