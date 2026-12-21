//! Extract a selected text track off the playback thread. The child can
//! only read a local container and writes WebVTT into a private pipe.
use crate::{mpv::Mpv, navigation::Transcript};
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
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
    reader: Option<JoinHandle<std::io::Result<Transcript>>>,
}

impl Load {
    pub fn start(source: Source, query: String, browse: bool) -> Result<Self, &'static str> {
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
        };
        load.reader = Some(
            std::thread::Builder::new()
                .name("dialogue".into())
                .spawn(move || {
                    let mut text = String::new();
                    input.read_to_string(&mut text)?;
                    Ok(Transcript::parse(&text))
                })
                .map_err(|_| "Cannot start subtitle reader")?,
        );
        Ok(load)
    }

    pub fn ready(&self) -> bool {
        self.reader.as_ref().is_some_and(|r| r.is_finished())
    }

    pub fn read(&mut self) -> Result<Transcript, &'static str> {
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
        result.ok_or("Cannot read subtitles")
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
