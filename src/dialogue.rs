//! Read a selected text track off the playback thread. For a track inside a
//! film a child reads the local container and writes the text into a private pipe.
use crate::cues::{Transcript, decode};
use crate::engine::Slot;
use crate::mpv::Mpv;
use crate::text::to_path;
use std::fs::File;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

/// More text than any film has. A file that lies about what it is, or a stream
/// that never ends, would otherwise fill the memory.
const LARGEST: u64 = 64 << 20;

/// Where the text of a track is. Nothing here asks a disk, which may be gone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Sidecar(String),
    /// The film, the place of the track in it, and its codec.
    Embedded(String, usize, String),
}

impl Source {
    /// The track that shows in a slot.
    pub fn of(mpv: &Mpv, slot: Slot) -> Option<Self> {
        let track = if slot == Slot::Second { "sub2" } else { "sub" };
        let about = |what: &str| mpv.property(&format!("current-tracks/{track}/{what}"));
        let local = |path: &str| path != "-" && !path.contains("://");
        if let Some(path) = about("external-filename").filter(|p| !p.is_empty()) {
            return local(&path).then_some(Self::Sidecar(path));
        }
        let path = mpv.property("path").filter(|path| local(path))?;
        let index = about("ff-index")?.parse().ok()?;
        Some(Self::Embedded(path, index, about("codec").unwrap_or_default()))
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

/// The child, while there is one, and whether nobody waits for it any more.
#[derive(Default)]
struct Extraction {
    child: Option<Child>,
    given_up: bool,
}

type Shared = Arc<Mutex<Extraction>>;

fn held(shared: &Shared) -> MutexGuard<'_, Extraction> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// The text, or None when it is not UTF-8.
type Found = Result<Option<Transcript>, &'static str>;

pub struct Load {
    pub source: Source,
    pub then: Then,
    shared: Shared,
    reader: Option<JoinHandle<Found>>,
    done: Arc<AtomicBool>,
}

impl Load {
    /// `wake` runs on the reader thread once the text is ready to collect.
    pub fn start(source: Source, then: Then, wake: impl FnOnce() + Send + 'static) -> Result<Self, &'static str> {
        let (shared, done) = (Shared::default(), Arc::<AtomicBool>::default());
        let (theirs, over, from) = (shared.clone(), done.clone(), source.clone());
        // The thread also opens the file, which a dead disk can hold up.
        let reader = std::thread::Builder::new()
            .name("dialogue".into())
            .spawn(move || {
                let bytes = match &from {
                    Source::Sidecar(path) => beside(&to_path(path), LARGEST),
                    Source::Embedded(path, index, codec) => inside(&to_path(path), *index, codec, &theirs),
                };
                let transcript = bytes.map(|b| decode(b).map(|text| Transcript::parse(&text)));
                over.store(true, Ordering::SeqCst);
                wake();
                transcript
            })
            .map_err(|_| "Cannot start subtitle reader")?;
        Ok(Self {
            source,
            then,
            shared,
            reader: Some(reader),
            done,
        })
    }

    pub fn ready(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    pub fn read(&mut self, mpv: &Mpv) -> Result<Transcript, &'static str> {
        let read = self.reader.take().expect("ready subtitle reader").join();
        match read.unwrap_or(Err(UNREADABLE))? {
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
        // Whoever is still reading may be held up, and is not waited for. The
        // reader sees its pipe end and collects the child.
        let mut extraction = held(&self.shared);
        extraction.given_up = true;
        if let Some(child) = &mut extraction.child {
            let _ = child.kill();
        }
    }
}

const UNREADABLE: &str = "Cannot read subtitles";

/// A plain file. Opening a pipe would wait for whoever writes into it.
fn plain(path: &Path) -> Result<File, &'static str> {
    let file = File::options().read(true).custom_flags(libc::O_NONBLOCK).open(path);
    let file = file.map_err(|_| UNREADABLE)?;
    let plain = file.metadata().is_ok_and(|m| m.is_file());
    plain.then_some(file).ok_or("Dialogue reads only local files")
}

fn beside(path: &Path, largest: u64) -> Result<Vec<u8>, &'static str> {
    all(plain(path)?, largest)
}

fn all(from: impl Read, largest: u64) -> Result<Vec<u8>, &'static str> {
    let mut bytes = Vec::new();
    from.take(largest + 1).read_to_end(&mut bytes).map_err(|_| UNREADABLE)?;
    match bytes.len() as u64 > largest {
        true => Err("These subtitles are too large to list"),
        false => Ok(bytes),
    }
}

/// How FFmpeg hands over a track. Text of these kinds stays as it is, with the
/// places of signs in it; any other becomes WebVTT.
fn format(codec: &str) -> &'static [&'static str] {
    match codec {
        "ass" | "ssa" => &["-c:s", "copy", "-f", "ass"],
        "subrip" => &["-c:s", "copy", "-f", "srt"],
        "webvtt" => &["-c:s", "copy", "-f", "webvtt"],
        _ => &["-f", "webvtt"],
    }
}

fn inside(path: &Path, index: usize, codec: &str, shared: &Shared) -> Result<Vec<u8>, &'static str> {
    drop(plain(path)?);
    let mut command = Command::new("ffmpeg");
    command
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
        .arg(path)
        .args(["-map", &format!("0:{index}")])
        .args(format(codec))
        .arg("pipe:1")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    let pipe = {
        let mut extraction = held(shared);
        if extraction.given_up {
            return Err(UNREADABLE);
        }
        let mut child = command.spawn().map_err(|_| "Embedded dialogue needs ffmpeg")?;
        let pipe = child.stdout.take().expect("piped stdout");
        extraction.child = Some(child);
        pipe
    };
    let bytes = all(pipe, LARGEST);
    if bytes.is_err()
        && let Some(child) = &mut held(shared).child
    {
        let _ = child.kill();
    }
    // Whoever gives it up needs the lock to end it, so nobody waits inside.
    loop {
        match held(shared).child.as_mut().map(Child::try_wait) {
            Some(Ok(None)) => {}
            Some(Ok(Some(status))) if status.success() => return bytes,
            _ => return Err(bytes.err().unwrap_or("Cannot extract text from this track")),
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_file_of_a_sane_size_is_read() {
        let dir = std::env::temp_dir().join(format!("kinetty-dialogue-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (file, pipe) = (dir.join("a.srt"), dir.join("pipe"));
        std::fs::write(&file, "0123456789").unwrap();
        assert!(Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        assert_eq!(beside(&file, 10).unwrap(), b"0123456789");
        assert_eq!(beside(&file, 9), Err("These subtitles are too large to list"));
        assert_eq!(beside(&pipe, 10), Err("Dialogue reads only local files"));
        assert_eq!(beside(&dir.join("none"), 10), Err(UNREADABLE));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_reader_nobody_waits_for_starts_nothing() {
        let shared = Shared::default();
        held(&shared).given_up = true;
        let film = std::env::current_exe().unwrap();
        assert_eq!(inside(&film, 0, "ass", &shared), Err(UNREADABLE));
        assert!(held(&shared).child.is_none());
    }
}
