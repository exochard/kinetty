//! The caller contract, version 1. A trusted local program (for example a
//! media browser) writes a private manifest, opens a Unix socket for events
//! and reads one result file that appears atomically when playback ends.
//!
//! The player never runs anything the manifest names and never logs its
//! headers or source URL.

use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const CONTRACT: u32 = 1;

/// Printed by `--capabilities`; callers check it before starting a stream.
pub fn capabilities() -> serde_json::Value {
    serde_json::json!({
        "name": "kinetty",
        "version": env!("CARGO_PKG_VERSION"),
        "contract": CONTRACT,
        "features": ["manifest", "events-socket", "events-stdout", "stream-bitrate", "result-file", "skips", "chapters", "qualities",
                     "external-audio", "external-subs", "headers", "previous-next", "sharpen", "navigation", "list-marks"],
    })
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SubFile {
    pub path: String,
    #[serde(default)]
    pub lang: String,
    #[serde(default)]
    pub title: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Skip {
    /// "opening", "ending", "recap", "preview" or any other word.
    pub kind: String,
    pub start: f64,
    pub end: f64,
    #[serde(default)]
    pub label: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Quality {
    pub label: String,
    #[serde(default)]
    pub current: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ChapterMark {
    pub title: String,
    pub time: f64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub contract: u32,
    pub source: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub audio_files: Vec<String>,
    #[serde(default)]
    pub sub_files: Vec<SubFile>,
    #[serde(default)]
    pub start: Option<f64>,
    #[serde(default)]
    pub sub_delay: Option<f64>,
    #[serde(default)]
    pub chapters: Vec<ChapterMark>,
    #[serde(default)]
    pub skips: Vec<Skip>,
    /// Kinds the caller wants skipped without asking.
    #[serde(default)]
    pub auto_skip: Vec<String>,
    #[serde(default)]
    pub qualities: Vec<Quality>,
    #[serde(default)]
    pub episodes: Vec<(String, String)>,
    #[serde(default)]
    pub episode: Option<String>,
    #[serde(default)]
    pub marks: BTreeMap<char, f64>,
    #[serde(default)]
    pub previous: bool,
    #[serde(default)]
    pub next: bool,
    #[serde(default)]
    pub events: Option<PathBuf>,
    #[serde(default)]
    pub stream_bps: Option<u64>,
    pub result: PathBuf,
    #[serde(default)]
    pub options: BTreeMap<String, String>,
    /// Names taken out of `options`, see [`OPTIONS`].
    #[serde(skip)]
    pub ignored: Vec<String>,
    #[serde(default)]
    pub sharpen: Option<f64>,
}

/// A manifest that cannot be played, and where to say so: the result file it
/// names, when the file is ours and speaks this contract.
#[derive(Debug)]
pub struct Refusal {
    pub error: ManifestError,
    pub result: Option<PathBuf>,
}

impl From<ManifestError> for Refusal {
    fn from(error: ManifestError) -> Self {
        Refusal { error, result: None }
    }
}

#[derive(Debug)]
pub enum ManifestError {
    Read(std::io::Error),
    Exposed(String),
    Parse(String),
    Contract(u64),
    Invalid(String),
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ManifestError::Read(e) => write!(f, "cannot read the session manifest: {e}"),
            ManifestError::Exposed(why) => write!(f, "refusing the session manifest: {why}"),
            ManifestError::Parse(e) => write!(f, "malformed session manifest: {e}"),
            ManifestError::Contract(v) => {
                write!(
                    f,
                    "the caller speaks contract {v}; this player speaks contract {CONTRACT}"
                )
            }
            ManifestError::Invalid(why) => write!(f, "invalid session manifest: {why}"),
        }
    }
}

impl std::error::Error for ManifestError {}

/// Options a caller may pass to the engine, name by name. mpv has others under
/// the same prefixes that run a command, load a library or open a file.
/// Whatever is not here is left out, and the viewer is told.
const OPTIONS: [&str; 71] = [
    "aid",
    "alang",
    "ao",
    "audio-buffer",
    "audio-channels",
    "audio-delay",
    "audio-exclusive",
    "audio-normalize-downmix",
    "audio-pitch-correction",
    "audio-samplerate",
    "audio-stream-silence",
    "cache",
    "cache-pause",
    "cache-pause-initial",
    "cache-pause-wait",
    "cache-secs",
    "deinterlace",
    "demuxer-hysteresis-secs",
    "demuxer-max-back-bytes",
    "demuxer-max-bytes",
    "demuxer-readahead-secs",
    "demuxer-seekable-cache",
    "force-media-title",
    "hr-seek",
    "hwdec",
    "mute",
    "network-timeout",
    "pause",
    "referrer",
    "sid",
    "slang",
    "speed",
    "start",
    "stream-buffer-size",
    "sub-align-x",
    "sub-align-y",
    "sub-ass-override",
    "sub-ass-use-video-data",
    "sub-back-color",
    "sub-blur",
    "sub-bold",
    "sub-border-color",
    "sub-border-size",
    "sub-border-style",
    "sub-codepage",
    "sub-color",
    "sub-fix-timing",
    "sub-font",
    "sub-font-size",
    "sub-gray",
    "sub-italic",
    "sub-justify",
    "sub-margin-x",
    "sub-margin-y",
    "sub-outline-color",
    "sub-outline-size",
    "sub-pos",
    "sub-scale",
    "sub-scale-by-window",
    "sub-shadow-color",
    "sub-shadow-offset",
    "sub-spacing",
    "sub-speed",
    "sub-use-margins",
    "sub-visibility",
    "sws-scaler",
    "user-agent",
    "vid",
    "video-sync",
    "volume",
    "zimg-scaler",
];

/// Outputs that play sound. mpv's others write files.
const SOUND: [&str; 7] = ["alsa", "null", "oss", "pipewire", "pulse", "sdl", "sndio"];

fn accepted(name: &str, value: &str) -> bool {
    // A line break in a header's value would begin another header.
    OPTIONS.contains(&name)
        && !value.contains(['\r', '\n'])
        && (name != "ao" || value.split(',').all(|ao| SOUND.contains(&ao)))
}

/// The result file a manifest names, even when the rest of it is no good.
fn result_of(text: &str) -> Option<PathBuf> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    Some(value.get("result")?.as_str().filter(|p| !p.is_empty())?.into())
}

impl Manifest {
    pub fn load(path: &Path) -> Result<Self, Refusal> {
        use std::io::Read;
        // One descriptor for the checks and the text: the name may point
        // elsewhere a moment later. A pipe must not hold the player.
        let mut file = std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
            .map_err(ManifestError::Read)?;
        let meta = file.metadata().map_err(ManifestError::Read)?;
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { libc::getuid() };
        if !meta.is_file() {
            return Err(ManifestError::Exposed("it is not a file".into()).into());
        }
        if meta.uid() != uid {
            return Err(ManifestError::Exposed("it belongs to another user".into()).into());
        }
        if meta.permissions().mode() & 0o077 != 0 {
            return Err(ManifestError::Exposed("others can read it (use mode 0600)".into()).into());
        }
        let mut text = String::new();
        file.read_to_string(&mut text).map_err(ManifestError::Read)?;
        Self::parse(&text).map_err(|error| Refusal {
            result: result_of(&text).filter(|_| !matches!(error, ManifestError::Contract(_))),
            error,
        })
    }

    pub fn parse(text: &str) -> Result<Self, ManifestError> {
        // Check the version before the shape, so a newer caller gets a
        // version message rather than an unknown-field one.
        let probe: serde_json::Value =
            serde_json::from_str(text).map_err(|e| ManifestError::Parse(unquoted(&e.to_string())))?;
        let version = probe.get("contract").and_then(|v| v.as_u64()).unwrap_or(0);
        if version != u64::from(CONTRACT) {
            return Err(ManifestError::Contract(version));
        }
        let mut m: Manifest =
            serde_json::from_value(probe).map_err(|e| ManifestError::Parse(unquoted(&e.to_string())))?;
        debug_assert_eq!(m.contract, CONTRACT);
        if m.source.is_empty() {
            return Err(ManifestError::Invalid("source is empty".into()));
        }
        m.options.retain(|name, value| {
            let keep = accepted(name, value);
            if !keep {
                m.ignored.push(crate::text::clean(name));
            }
            keep
        });
        for (k, v) in &m.headers {
            let bad = |s: &str| s.contains(['\r', '\n']) || s.is_empty();
            if bad(k) || v.contains(['\r', '\n']) || k.contains(':') {
                return Err(ManifestError::Invalid("a header name or value is malformed".into()));
            }
        }
        for s in &m.skips {
            if !(s.start.is_finite() && s.end.is_finite() && s.end > s.start && s.start >= 0.0) {
                return Err(ManifestError::Invalid(format!("skip {:?} has a bad range", s.kind)));
            }
        }
        if let Some(v) = m.sharpen
            && !(0.0..=1.0).contains(&v)
        {
            return Err(ManifestError::Invalid("sharpen must be between 0 and 1".into()));
        }
        Ok(m)
    }
}

/// What serde says is wrong, without the text it found: that may be a header.
fn unquoted(error: &str) -> String {
    for (kind, open, close) in [
        ("string", "string \"", "\", expected"),
        ("unknown field", "unknown field `", "`, expected"),
        ("unknown variant", "unknown variant `", "`, expected"),
    ] {
        if let (Some(from), Some(to)) = (error.find(open), error.rfind(close))
            && from < to
        {
            // The name of a field helps whoever wrote it, and looks like one.
            let name = error.get(from + open.len()..to).unwrap_or_default();
            if kind != "string" && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'_') {
                continue;
            }
            return format!("{}{kind}{}", &error[..from], &error[to + 1..]);
        }
    }
    error.to_owned()
}

/// Why playback ended, as the caller sees it.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EndKind {
    /// The media played to its end.
    Eof,
    /// The viewer left playback.
    Quit,
    Next,
    Previous,
    Episode,
    /// A different quality was picked; the caller restarts at `position`.
    Quality,
    Error,
    /// A signal or a lost terminal ended playback.
    Cancelled,
}

#[derive(Clone, Debug, Serialize)]
pub struct Outcome {
    pub contract: u32,
    pub reason: EndKind,
    pub position: Option<f64>,
    pub duration: Option<f64>,
    pub sub_delay: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub episode: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub marks: BTreeMap<char, f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Outcome {
    pub fn exit_code(&self) -> u8 {
        match self.reason {
            EndKind::Error => 1,
            EndKind::Cancelled => 130,
            _ => 0,
        }
    }

    /// Playback ended before there was a position to report.
    pub fn unplayed(reason: EndKind, error: Option<String>) -> Self {
        Outcome {
            contract: CONTRACT,
            reason,
            position: None,
            duration: None,
            sub_delay: 0.0,
            quality: None,
            episode: None,
            marks: BTreeMap::new(),
            error,
        }
    }
}

/// Write the result through a temporary file and rename it into place, so
/// the caller never reads half a result.
pub fn write_result(path: &Path, outcome: &Outcome) -> std::io::Result<()> {
    write_json(path, outcome)
}

pub fn write_json(path: &Path, value: &impl Serialize) -> std::io::Result<()> {
    let body = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    write_file(path, &body, 0o600)
}

/// Replace `path` through a temporary file beside it, so a reader never sees
/// half of it. `mode` applies as given, whatever the umask.
pub fn write_file(path: &Path, body: &[u8], mode: u32) -> std::io::Result<()> {
    write_file_if(path, body, mode, || Ok(true)).map(drop)
}

/// The same, unless `still` says no once the disk has it all. Whether it did.
pub fn write_file_if(
    path: &Path,
    body: &[u8],
    mode: u32,
    still: impl FnOnce() -> std::io::Result<bool>,
) -> std::io::Result<bool> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("result");
    let mut suffix = String::new();
    let mut sequence = 0u64;
    let (tmp, mut file) = loop {
        let tmp = dir.join(format!(".{name}.{}{suffix}.tmp", std::process::id()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
        {
            Ok(file) => break (tmp, file),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                sequence += 1;
                suffix = format!(".{sequence}");
            }
            Err(e) => return Err(e),
        }
    };
    let written = file
        .set_permissions(std::fs::Permissions::from_mode(mode))
        .and_then(|_| file.write_all(body))
        .and_then(|_| file.sync_all());
    drop(file);
    let done = written.and_then(|_| Ok(still()? && std::fs::rename(&tmp, path).map(|()| true)?));
    if !matches!(done, Ok(true)) {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

/// The event channel to the caller. A caller that stops reading never blocks
/// playback: writes are non-blocking, and what it has not taken waits here. Of
/// the progress only the latest does. One that goes away closes the channel.
pub struct Events {
    stream: Option<UnixStream>,
    waiting: VecDeque<Line>,
    /// How much of the first line is on its way.
    sent: usize,
}

/// How long the end of the player waits for a caller to read.
const LAST_LINES: std::time::Duration = std::time::Duration::from_millis(500);

struct Line {
    text: String,
    progress: bool,
}

impl Events {
    fn to(stream: Option<UnixStream>) -> Self {
        Events {
            stream,
            waiting: VecDeque::new(),
            sent: 0,
        }
    }

    pub fn connect(path: Option<&Path>) -> Result<Self, String> {
        let Some(path) = path else {
            return Ok(Events::to(None));
        };
        let stream = if path == Path::new("-") {
            // Terminal output uses /dev/tty. Require a connected socket before
            // changing flags on the caller's stdout.
            use std::os::fd::AsFd;
            let fd = std::io::stdout()
                .as_fd()
                .try_clone_to_owned()
                .map_err(|e| e.to_string())?;
            let socket = UnixStream::from(fd);
            socket
                .peer_addr()
                .map_err(|_| "events require a connected Unix socket on stdout".to_string())?;
            socket
        } else {
            UnixStream::connect(path).map_err(|e| format!("cannot reach the caller's event socket: {e}"))?
        };
        stream.set_nonblocking(true).map_err(|e| e.to_string())?;
        let mut ev = Events::to(Some(stream));
        ev.send(&serde_json::json!({"event": "hello", "contract": CONTRACT, "pid": std::process::id()}));
        Ok(ev)
    }

    pub fn send(&mut self, value: &serde_json::Value) {
        let progress = value["event"] == "progress";
        if progress {
            // A line that has begun must end.
            let begun = usize::from(self.sent > 0);
            let mut at = 0;
            self.waiting.retain(|line| {
                at += 1;
                at <= begun || !line.progress
            });
        }
        let text = format!("{value}\n");
        self.waiting.push_back(Line { text, progress });
        self.flush();
    }

    /// Hand over what the caller takes now.
    fn flush(&mut self) {
        while let (Some(stream), Some(line)) = (&mut self.stream, self.waiting.front()) {
            match stream.write(&line.text.as_bytes()[self.sent..]) {
                Ok(n) if n > 0 => self.sent += n,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                _ => self.stream = None,
            }
            if self.sent == line.text.len() {
                self.sent = 0;
                self.waiting.pop_front();
            }
        }
        if self.stream.is_none() {
            self.waiting.clear();
        }
    }
}

/// A caller that is only slow gets its last lines whole.
impl Drop for Events {
    fn drop(&mut self) {
        let start = std::time::Instant::now();
        self.flush();
        while !self.waiting.is_empty() && start.elapsed() < LAST_LINES {
            std::thread::sleep(std::time::Duration::from_millis(5));
            self.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = r#"{"contract":1,"source":"http://127.0.0.1:1/v.m3u8","result":"/tmp/r.json"}"#;

    #[test]
    fn parses_minimal_and_full_manifests() {
        let m = Manifest::parse(BASE).unwrap();
        assert_eq!(m.source, "http://127.0.0.1:1/v.m3u8");
        let full = r#"{"contract":1,"source":"a.mkv","result":"/r","title":"Ep 3","headers":{"Referer":"https://x/"},
            "sub_files":[{"path":"s.ass","lang":"eng"}],"start":12.5,"sub_delay":0.2,
            "skips":[{"kind":"opening","start":30,"end":120}],"auto_skip":["opening"],
            "qualities":[{"label":"1080p","current":true},{"label":"720p"}],"next":true,
            "options":{"sub-font":"IBM Plex Sans","alang":"jpn"},"sharpen":0.45}"#;
        let m = Manifest::parse(full).unwrap();
        assert_eq!(m.skips[0].end, 120.0);
        assert!(m.next && !m.previous);
    }

    #[test]
    fn version_mismatch_is_reported_before_shape() {
        let err = Manifest::parse(r#"{"contract":2,"source":"a","result":"/r","future":1}"#).unwrap_err();
        assert!(matches!(err, ManifestError::Contract(2)));
        // One that is this contract only after losing its upper half.
        let text = BASE.replace("\"contract\":1", "\"contract\":4294967297");
        let err = Manifest::parse(&text).unwrap_err();
        assert!(matches!(err, ManifestError::Contract(4294967297)), "{err}");
    }

    #[test]
    fn refuses_a_malformed_manifest() {
        let text = BASE.replace("}", r#","headers":{"X":"a\r\nInjected: 1"}}"#);
        assert!(Manifest::parse(&text).is_err());
        let text = BASE.replace("}", r#","skips":[{"kind":"op","start":50,"end":10}]}"#);
        assert!(Manifest::parse(&text).is_err());
    }

    #[test]
    fn options_that_reach_further_are_left_out_and_named() {
        // Each of these runs a command, loads a library, or opens or writes a file.
        let bad = [
            ("af", "lavfi=[ladspa=x]"),
            ("ao", "null,pcm"),
            ("audio-device", "alsa/file:FILE=\\\"|touch x\\\""),
            ("audio-files", "/dev/tty"),
            ("cache-dir", "/x"),
            ("demuxer", "lavf"),
            ("demuxer-lavf-format", "lavfi"),
            ("demuxer-lavf-o", "graph=amovie=/x[out0]"),
            ("demuxer-thread", "no"),
            ("include", "/x"),
            ("input-conf", "/x"),
            ("script", "x.lua"),
            ("sub-auto", "all"),
            ("sub-files", "/dev/tty"),
            ("tls-key-file", "/x"),
            ("vf", "vapoursynth=x.py"),
            ("vo", "tct"),
            ("ytdl-path", "/x"),
        ];
        let fields = bad.map(|(name, value)| format!(r#""{name}":"{value}""#)).join(",");
        let text = BASE.replace("}", &format!(r#","options":{{{fields},"alang":"jpn","sid":"no"}}}}"#));
        let m = Manifest::parse(&text).unwrap();
        assert_eq!(m.ignored, bad.map(|(name, _)| name));
        assert!(!accepted("user-agent", "a\r\nX-Other: b") && accepted("user-agent", "a b"));
        assert_eq!(m.options.keys().collect::<Vec<_>>(), ["alang", "sid"]);
        assert!(accepted("ao", "pipewire,pulse"));
    }

    #[test]
    fn a_manifest_is_read_from_the_file_that_was_checked() {
        let dir = std::env::temp_dir().join(format!("tp-manifest-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("m.json");
        // A pipe nobody writes to is refused at once.
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(matches!(
            Manifest::load(&path).unwrap_err().error,
            ManifestError::Exposed(_)
        ));
        std::fs::remove_file(&path).unwrap();
        let write = |text: &str, mode| {
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            Manifest::load(&path).unwrap_err().result
        };
        let bad = BASE.replace("}", r#","sharpen":7}"#);
        assert_eq!(write(&bad, 0o600), Some("/tmp/r.json".into()));
        // Someone else's words, or another contract, get no file written.
        assert_eq!(write(&bad, 0o644), None);
        assert_eq!(write(&bad.replace(":1,\"source", ":2,\"source"), 0o600), None);
        assert_eq!(write("{", 0o600), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn result_appears_whole() {
        let dir = std::env::temp_dir().join(format!("tp-result-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("result.json");
        let o = Outcome {
            contract: 1,
            reason: EndKind::Quit,
            position: Some(61.5),
            duration: Some(1420.0),
            sub_delay: 0.1,
            quality: None,
            episode: None,
            marks: Default::default(),
            error: None,
        };
        let stale = dir.join(format!(".result.json.{}.tmp", std::process::id()));
        std::fs::write(&stale, b"previous session").unwrap();
        write_result(&path, &o).unwrap();
        assert_eq!(std::fs::read(&stale).unwrap(), b"previous session");
        std::fs::remove_file(stale).unwrap();
        let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["reason"], "quit");
        assert_eq!(v["position"], 61.5);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_caller_that_reads_late_gets_whole_lines_and_the_latest_progress() {
        use std::io::{BufRead, BufReader};
        let (ours, theirs) = UnixStream::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let mut events = Events::to(Some(ours));
        let padding = "x".repeat(3000);
        for i in 0..500 {
            events.send(&serde_json::json!({"event": "progress", "position": i, "padding": padding}));
        }
        events.send(&serde_json::json!({"event": "other"}));
        assert!(events.waiting.len() <= 3, "{} wait", events.waiting.len());
        let mut lines = BufReader::new(theirs).lines().map(|line| {
            let line: serde_json::Value = serde_json::from_str(&line.unwrap()).expect("a whole line");
            line
        });
        let mut last = serde_json::Value::Null;
        loop {
            events.flush();
            let line = lines.next().unwrap();
            if line["event"] == "other" {
                break;
            }
            last = line["position"].clone();
        }
        assert_eq!(last, 499);
    }

    #[test]
    fn a_manifest_that_does_not_parse_keeps_its_headers() {
        let text = r#"{"contract":1,"source":"/a.mkv","headers":"Authorization: \"SECRET\", expected"}"#;
        let error = Manifest::parse(text).unwrap_err().to_string();
        assert!(error.contains("expected a map") && !error.contains("SECRET"), "{error}");
        let text = r#"{"contract":1,"source":"/a.mkv","result":"/r","Authorization: SECRET":true}"#;
        let error = Manifest::parse(text).unwrap_err().to_string();
        assert!(
            error.contains("unknown field, expected") && !error.contains("SECRET"),
            "{error}"
        );
    }

    #[test]
    fn a_slow_caller_gets_the_last_line_whole() {
        use std::io::Read as _;
        let (ours, mut theirs) = UnixStream::pair().unwrap();
        ours.set_nonblocking(true).unwrap();
        let mut events = Events::to(Some(ours));
        let long = "x".repeat(1 << 20);
        events.send(&serde_json::json!({"event": "last", "text": long}));
        assert!(
            events.sent > 0 && !events.waiting.is_empty(),
            "it was to stop in the middle"
        );
        let caller = std::thread::spawn(move || {
            let mut text = String::new();
            theirs.read_to_string(&mut text).unwrap();
            text
        });
        drop(events);
        let text = caller.join().unwrap();
        assert!(text.ends_with("\n") && text.len() > 1 << 20, "{} bytes", text.len());
    }
}
