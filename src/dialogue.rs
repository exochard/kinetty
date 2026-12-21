//! Extract a selected text track off the playback thread. The child can
//! only read a local container and writes WebVTT into a private pipe.
use crate::cues::{Transcript, decode};
use crate::mpv::Mpv;
use std::io::Read;
use std::path::Path;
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
    pub fn selected(mpv: &Mpv) -> Option<Self> {
        if let Some(path) = mpv
            .property("current-tracks/sub/external-filename")
            .filter(|p| !p.is_empty())
        {
            let meta = std::fs::metadata(&path).ok()?;
            return meta.is_file().then(|| Self::Sidecar(path, meta.modified().ok()));
        }
        let path = mpv.property("path")?;
        if path.contains("://") || !Path::new(&path).is_file() {
            return None;
        }
        let index = mpv.property("current-tracks/sub/ff-index")?.parse().ok()?;
        Some(Self::Embedded(path, index))
    }
}

pub struct Load {
    pub source: Source,
    pub query: String,
    pub browse: bool,
    child: Option<Child>,
    reader: Option<JoinHandle<std::io::Result<Option<Transcript>>>>,
    done: Arc<AtomicBool>,
}

impl Load {
    /// `wake` runs on the reader thread once the text is ready to collect.
    pub fn start(
        source: Source,
        query: String,
        browse: bool,
        wake: impl FnOnce() + Send + 'static,
    ) -> Result<Self, &'static str> {
        let mut child = None;
        let mut input: Box<dyn Read + Send> = match &source {
            Source::Sidecar(path, _) => Box::new(std::fs::File::open(path).map_err(|_| "Cannot read subtitles")?),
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
                        path,
                        "-map",
                        &format!("0:{index}"),
                        "-f",
                        "webvtt",
                        "pipe:1",
                    ])
                    .stdin(Stdio::null())
                    .stderr(Stdio::null())
                    .stdout(Stdio::piped())
                    .spawn()
                    .map_err(|_| "Embedded dialogue needs ffmpeg")?;
                let pipe = proc.stdout.take().expect("piped stdout");
                child = Some(proc);
                Box::new(pipe)
            }
        };
        let mut load = Self {
            source,
            query,
            browse,
            child,
            reader: None,
            done: Arc::default(),
        };
        let done = load.done.clone();
        load.reader = Some(
            std::thread::Builder::new()
                .name("dialogue".into())
                .spawn(move || {
                    let mut bytes = Vec::new();
                    let read = input.read_to_end(&mut bytes);
                    let transcript = decode(bytes).map(|text| Transcript::parse(&text));
                    done.store(true, Ordering::SeqCst);
                    wake();
                    read.map(|_| transcript)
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
        if let Some(mut proc) = self.child.take() {
            let _ = proc.kill();
            let _ = proc.wait();
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}
