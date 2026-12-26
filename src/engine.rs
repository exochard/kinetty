//! mpv as the playback engine: options, observed properties and the event
//! thread that turns libmpv events into typed [`EngineEvent`]s.
//!
//! mpv owns the media clock. The rest of the program only displays the last
//! observation it received here.

use std::collections::HashSet;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;

use serde::Deserialize;

use crate::mpv::{self, EndReason, Event, Mpv, PropKind, PropValue};
use crate::text::{media_name, redact};

/// A property the player watches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Watched {
    Pause,
    TimePos,
    Duration,
    Seeking,
    Buffering,
    Seekable,
    Volume,
    Mute,
    Speed,
    SubDelay,
    AudioDelay,
    Chapter,
    Chapters,
    Tracks,
    Title,
    Cache,
    Width,
    Height,
    Turned,
    Idle,
    PlaylistPos,
    PlaylistCount,
    Path,
}

const WATCHED: [(Watched, &str, PropKind); 23] = [
    (Watched::Pause, "pause", PropKind::Flag),
    (Watched::TimePos, "time-pos", PropKind::Double),
    (Watched::Duration, "duration", PropKind::Double),
    (Watched::Seeking, "seeking", PropKind::Flag),
    (Watched::Buffering, "paused-for-cache", PropKind::Flag),
    (Watched::Seekable, "seekable", PropKind::Flag),
    (Watched::Volume, "volume", PropKind::Double),
    (Watched::Mute, "mute", PropKind::Flag),
    (Watched::Speed, "speed", PropKind::Double),
    (Watched::SubDelay, "sub-delay", PropKind::Double),
    (Watched::AudioDelay, "audio-delay", PropKind::Double),
    (Watched::Chapter, "chapter", PropKind::Double),
    (Watched::Chapters, "chapter-list", PropKind::Text),
    (Watched::Tracks, "track-list", PropKind::Text),
    (Watched::Title, "media-title", PropKind::Text),
    (Watched::Cache, "demuxer-cache-state", PropKind::Text),
    (Watched::Width, "dwidth", PropKind::Double),
    (Watched::Height, "dheight", PropKind::Double),
    (Watched::Turned, "video-out-params/rotate", PropKind::Double),
    (Watched::Idle, "idle-active", PropKind::Flag),
    (Watched::PlaylistPos, "playlist-pos", PropKind::Double),
    (Watched::PlaylistCount, "playlist-count", PropKind::Double),
    (Watched::Path, "path", PropKind::Text),
];

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Chapter {
    #[serde(default)]
    pub title: String,
    pub time: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrackKind {
    Video,
    Audio,
    Sub,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub id: i64,
    pub kind: TrackKind,
    pub title: String,
    pub lang: String,
    pub selected: bool,
    pub external: bool,
    pub codec: String,
}

impl Track {
    /// Short human label: language and title, cleaned for display.
    pub fn label(&self) -> String {
        let mut parts = Vec::new();
        if !self.lang.is_empty() {
            parts.push(self.lang.clone());
        }
        if !self.title.is_empty() && self.title != self.lang {
            parts.push(self.title.clone());
        }
        if parts.is_empty() {
            parts.push(format!("#{}", self.id));
        }
        crate::text::clean(&parts.join(" · "))
    }
}

#[derive(Deserialize)]
struct RawTrack {
    id: i64,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    selected: bool,
    #[serde(default)]
    external: bool,
    #[serde(default, rename = "external-filename")]
    file: String,
    #[serde(default)]
    codec: Option<String>,
}

/// mpv names an untitled external track after its file, less what the name
/// shares with the video. The extension says nothing the codec column does not.
fn track_title(title: &str, file: &str) -> String {
    let title = media_name(title, file);
    let caption = |ext: &str| ["ass", "srt", "ssa", "sub", "vtt"].contains(&ext.to_ascii_lowercase().as_str());
    match title.rsplit_once('.') {
        _ if file.is_empty() => redact(&title),
        Some((stem, ext)) if caption(ext) && !stem.is_empty() => stem.into(),
        None if caption(&title) => "file".into(),
        _ => title,
    }
}

pub fn parse_tracks(json: &str) -> Vec<Track> {
    let raw: Vec<RawTrack> = serde_json::from_str(json).unwrap_or_default();
    raw.into_iter()
        .filter_map(|t| {
            let kind = match t.kind.as_str() {
                "video" => TrackKind::Video,
                "audio" => TrackKind::Audio,
                "sub" => TrackKind::Sub,
                _ => return None,
            };
            Some(Track {
                id: t.id,
                kind,
                title: t.title.map(|title| track_title(&title, &t.file)).unwrap_or_default(),
                lang: t.lang.unwrap_or_default(),
                selected: t.selected,
                external: t.external,
                codec: t.codec.unwrap_or_default(),
            })
        })
        .collect()
}

/// Buffered ranges in media seconds.
pub fn parse_cache(json: &str) -> Vec<(f64, f64)> {
    #[derive(Deserialize)]
    struct Range {
        start: f64,
        end: f64,
    }
    #[derive(Deserialize)]
    struct State {
        #[serde(rename = "seekable-ranges", default)]
        ranges: Vec<Range>,
    }
    serde_json::from_str::<State>(json)
        .map(|s| s.ranges.into_iter().map(|r| (r.start, r.end)).collect())
        .unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq)]
pub enum Prop {
    Pause(bool),
    Time(Option<f64>),
    Duration(Option<f64>),
    Seeking(bool),
    Buffering(bool),
    Seekable(bool),
    Volume(f64),
    Mute(bool),
    Speed(f64),
    SubDelay(f64),
    AudioDelay(f64),
    Chapter(Option<usize>),
    Chapters(Vec<Chapter>),
    Tracks(Vec<Track>),
    Title(String),
    Cached(Vec<(f64, f64)>),
    Width(Option<f64>),
    Height(Option<f64>),
    /// The renderer turns the picture by a quarter, so width and height swap.
    Turned(bool),
    Idle(bool),
    PlaylistPos(Option<usize>),
    PlaylistCount(usize),
    Path(String),
}

#[derive(Clone, Debug)]
pub enum EngineEvent {
    Prop(Prop),
    /// mpv moved on to an item and has yet to open it.
    Starting,
    /// An item nobody typed names something other than a file or a network
    /// address. It ends without being opened.
    Refused(String),
    /// A file is open and waits for `continue_hook` before it plays.
    Opening(u64),
    FileLoaded,
    Restarted,
    EndFile(EndReason),
    Reply {
        id: u64,
        error: Option<String>,
    },
    Log(String),
    Shutdown,
}

fn translate(which: Watched, value: PropValue) -> Option<Prop> {
    let double = |v: &PropValue| match v {
        PropValue::Double(d) => Some(*d),
        _ => None,
    };
    let flag = |v: &PropValue| matches!(v, PropValue::Flag(true));
    let text = |v: PropValue| match v {
        PropValue::Text(t) => t,
        _ => String::new(),
    };
    Some(match which {
        Watched::Pause => Prop::Pause(flag(&value)),
        // libmpv withdraws properties on unload. Keep the last clock for the caller.
        Watched::TimePos => Prop::Time(Some(double(&value)?)),
        Watched::Duration => Prop::Duration(Some(double(&value).filter(|d| *d > 0.0)?)),
        Watched::Seeking => Prop::Seeking(flag(&value)),
        Watched::Buffering => Prop::Buffering(flag(&value)),
        Watched::Seekable => Prop::Seekable(flag(&value)),
        Watched::Volume => Prop::Volume(double(&value)?),
        Watched::Mute => Prop::Mute(flag(&value)),
        Watched::Speed => Prop::Speed(double(&value)?),
        Watched::SubDelay => Prop::SubDelay(double(&value).unwrap_or(0.0)),
        Watched::AudioDelay => Prop::AudioDelay(double(&value).unwrap_or(0.0)),
        Watched::Chapter => Prop::Chapter(double(&value).filter(|c| *c >= 0.0).map(|c| c as usize)),
        Watched::Chapters => {
            let mut chapters: Vec<Chapter> = serde_json::from_str(&text(value)).unwrap_or_default();
            chapters.iter_mut().for_each(|c| c.title = redact(&c.title));
            Prop::Chapters(chapters)
        }
        Watched::Tracks => Prop::Tracks(parse_tracks(&text(value))),
        // Read together with the address it may come from, see `title`.
        Watched::Title => return None,
        Watched::Cache => Prop::Cached(parse_cache(&text(value))),
        Watched::Width => Prop::Width(double(&value)),
        Watched::Height => Prop::Height(double(&value)),
        Watched::Turned => Prop::Turned(double(&value).is_some_and(|degrees| degrees % 180.0 == 90.0)),
        Watched::Idle => Prop::Idle(flag(&value)),
        Watched::PlaylistPos => Prop::PlaylistPos(double(&value).filter(|p| *p >= 0.0).map(|p| p as usize)),
        Watched::PlaylistCount => Prop::PlaylistCount(double(&value).unwrap_or(0.0).max(0.0) as usize),
        Watched::Path => Prop::Path(text(value)),
    })
}

/// Options every session starts with: no ambient configuration, scripts,
/// OSC, OSD messages or built-in input. The player owns all of those.
pub fn base_options() -> Vec<(String, String)> {
    [
        ("config", "no"),
        ("load-scripts", "no"),
        ("load-auto-profiles", "no"),
        ("load-commands", "no"),
        ("load-console", "no"),
        ("load-context-menu", "no"),
        ("load-positioning", "no"),
        ("load-select", "no"),
        ("load-stats-overlay", "no"),
        ("osc", "no"),
        ("input-default-bindings", "no"),
        ("input-vo-keyboard", "no"),
        ("input-terminal", "no"),
        ("terminal", "no"),
        ("osd-level", "0"),
        ("osd-bar", "no"),
        ("vo", "libmpv"),
        ("hwdec", "auto-copy"),
        ("idle", "yes"),
        // A loop belongs to the file it was set in.
        ("reset-on-next-file", "ab-loop-a,ab-loop-b"),
        ("sub-auto", "fuzzy"),
        // Captions and sound beside a film are read as nothing but that.
        ("sub-demuxer", "lavf"),
        ("audio-demuxer", "lavf"),
        ("sub-visibility", "yes"),
        ("subs-fallback", "yes"),
        ("sws-scaler", "lanczos"),
        ("zimg-scaler", "spline36"),
        // The GPU renderer's scaling and debanding, as a graphical mpv's
        // high-quality profile; the software renderer ignores them.
        ("profile", "high-quality"),
        ("deband", "yes"),
        ("dither-depth", "auto"),
    ]
    .iter()
    .map(|(a, b)| (a.to_string(), b.to_string()))
    .collect()
}

pub struct Engine {
    pub mpv: Arc<Mpv>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn start<T: From<EngineEvent> + Send + 'static>(
        options: &[(String, String)],
        rules: Rules,
        tx: Sender<T>,
    ) -> Result<Self, mpv::Error> {
        let mpv = Arc::new(Mpv::new(options)?);
        let threads = !options.iter().any(|(name, _)| name == "vd-lavc-threads");
        mpv.hook_opening()?;
        for (i, (_, name, kind)) in WATCHED.iter().enumerate() {
            mpv.observe(i as u64 + 1, name, *kind)?;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (mpv, stop) = (mpv.clone(), stop.clone());
            std::thread::Builder::new()
                .name("mpv-events".into())
                .spawn(move || event_loop(&mpv, threads, &rules, &stop, &tx))
                .map_err(|e| mpv::Error {
                    context: "event thread".into(),
                    message: e.to_string(),
                })?
        };
        Ok(Engine {
            mpv,
            stop,
            thread: Some(thread),
        })
    }

    /// Stop the event thread. The core itself is destroyed when the last
    /// `Arc<Mpv>` (this one, after the renderer's) goes away.
    pub fn stop_events(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.mpv.wakeup();
        if let Some(t) = self.thread.take()
            && t.join().is_err()
        {
            crate::text::complain("the mpv event thread panicked");
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop_events();
    }
}

// Before track selection, any video track could be chosen. Keep mpv's
// automatic threading for unknown dimensions and UHD, including letterbox cuts.
fn below_4k(property: impl Fn(&str) -> Option<String>) -> Option<bool> {
    let count = property("track-list/count")?.parse::<usize>().ok()?;
    let mut video = false;
    for i in 0..count {
        if property(&format!("track-list/{i}/type"))? != "video" {
            continue;
        }
        let dimension = |axis| property(&format!("track-list/{i}/demux-{axis}"))?.parse::<u32>().ok();
        let (w, h) = (dimension("w")?, dimension("h")?);
        if w == 0 || h == 0 || w.max(h) >= 3840 || w.min(h) >= 2160 {
            return Some(false);
        }
        video = true;
    }
    Some(video)
}

/// The software renderer draws a picture the way it is stored, though mpv
/// counts on it to turn one that says it lies on its side. Turn it in a
/// filter instead. Called before an item plays, and when the renderer changes.
pub fn turn_for_software(mpv: &Mpv) {
    // The second filter takes back the mark that says the picture lies on its side.
    const LABELS: [&str; 2] = ["@kinetty-turn", "@kinetty-turned"];
    if mpv.property("vf").is_some_and(|vf| vf.contains(LABELS[0])) {
        for label in LABELS {
            let _ = mpv.command(&["vf", "remove", label]);
        }
    }
    // Before a track is selected, `vid` is what somebody asked for.
    let id = |name| mpv.property(name)?.parse().ok();
    let track = id("current-tracks/video/id").or_else(|| id("vid"));
    let turn = match rotation(track, |key| mpv.property(key)) {
        Some(90) => "transpose=clock",
        Some(180) => "hflip,vflip",
        Some(270) => "transpose=cclock",
        // mpv turns any other angle itself.
        _ => return,
    };
    let filters = format!("{}:lavfi=[{turn}],{}:format=rotate=0", LABELS[0], LABELS[1]);
    if let Err(e) = mpv.command(&["vf", "add", &filters]) {
        crate::text::trace(&format!("cannot turn the picture: {e}"));
    } else {
        crate::text::trace("turned by a filter");
    }
}

/// Degrees the picture is to be turned clockwise.
fn rotation(track: Option<i64>, property: impl Fn(&str) -> Option<String>) -> Option<u32> {
    // `no` also ignores what the file says.
    let extra = property("video-rotate")?.parse::<u32>().ok()?;
    let count = property("track-list/count")?.parse::<usize>().ok()?;
    let listed = |i: usize, key: &str| property(&format!("track-list/{i}/{key}"));
    let videos = || (0..count).filter(|&i| listed(i, "type").as_deref() == Some("video"));
    let id = |i: usize| listed(i, "id").and_then(|id| id.parse().ok());
    let wanted = track.and_then(|track| videos().find(|&i| id(i) == Some(track)));
    let chosen = wanted.or_else(|| videos().find(|&i| listed(i, "albumart").as_deref() != Some("yes")))?;
    let own = listed(chosen, "demux-rotation")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    Some((extra + own) % 360)
}

/// Who asked for what plays. It decides how far an item may reach.
#[derive(Clone, Default)]
pub struct Rules {
    /// A caller named the source, and nobody typed it.
    pub session: bool,
    /// yt-dlp is there for the pages somebody typed, not for every address.
    pub typed_pages: bool,
    /// Items of a saved queue that had come out of a list or a folder.
    pub listed: HashSet<String>,
}

impl Rules {
    /// Whether somebody typed the address of the item at `index`, rather than
    /// a list, a folder or a caller naming it.
    pub fn typed(&self, mpv: &Mpv, index: &str, path: &str) -> bool {
        // mpv notes the list or folder an item came out of.
        let list = mpv.property(&format!("playlist/{index}/playlist-path"));
        list.is_none() && !self.session && !self.listed.contains(path)
    }
}

pub fn is_page(address: &str) -> bool {
    ["http://", "https://", "ytdl://"]
        .iter()
        .any(|scheme| address.starts_with(scheme))
}

/// Pages mpv's script gives to yt-dlp without trying them itself.
fn only_for_ytdlp(address: &str) -> bool {
    let host = address.split_once("://").map_or("", |(_, rest)| rest);
    let host = host
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let site = |name: &str| {
        host.strip_suffix(name)
            .is_some_and(|h| h.is_empty() || h.ends_with('.'))
    };
    address.starts_with("ytdl://") || is_page(address) && ["youtube.com", "youtu.be", "twitch.tv"].into_iter().any(site)
}

/// Pages yt-dlp was asked about. What it found on one is followed as well.
#[derive(Default)]
struct Followed(HashSet<String>);

impl Followed {
    fn may(&self, mpv: &Mpv, rules: &Rules, path: &str) -> bool {
        let at = mpv.property("playlist-playing-pos").unwrap_or_default();
        let list = || mpv.property(&format!("playlist/{at}/playlist-path"));
        !rules.typed_pages || rules.typed(mpv, &at, path) || list().is_some_and(|list| self.0.contains(&list))
    }
}

/// Opens to nothing. A hook cannot say no, so the item ends with an error, as
/// any broken file does.
const NOTHING: &str = "null://";

/// Decide about the item mpv is about to open, and return the address of one
/// that is refused.
fn admit(mpv: &Mpv, rules: &Rules, followed: &mut Followed) -> Option<String> {
    let path = mpv.property("path")?;
    let at = mpv.property("playlist-playing-pos").unwrap_or_default();
    let typed = rules.typed(mpv, &at, &path);
    let only = rules.typed_pages && only_for_ytdlp(&path);
    if !typed && path != "-" && !openable(&path) || only && !followed.may(mpv, rules, &path) {
        let _ = mpv.command(&["set", "stream-open-filename", NOTHING]);
        return Some(path);
    }
    limit(mpv, &path, typed);
    if only {
        followed.0.insert(path);
    }
    None
}

/// mpv could not open an item by itself. For a page yt-dlp is next, unless
/// nobody asked for that page.
fn not_opened(mpv: &Mpv, rules: &Rules, followed: &mut Followed) {
    let Some(path) = mpv.property("path").filter(|p| rules.typed_pages && is_page(p)) else {
        return;
    };
    if followed.may(mpv, rules, &path) {
        followed.0.insert(path);
    } else {
        let _ = mpv.command(&["set", "stream-open-filename", NOTHING]);
    }
}

/// Formats that open further files or run as programs. The others hold all
/// there is to play.
const REACHING: [&str; 15] = [
    "avisynth",
    "concat",
    "dash",
    "dvdvideo",
    "hls",
    "image2",
    "image2pipe",
    "imf",
    "mlv",
    "rtp",
    "rtsp",
    "sap",
    "sdp",
    "vapoursynth",
    "webm_dash_manifest",
];
/// Those of them a stream on the network is made of.
const STREAMS: [&str; 5] = ["dash", "hls", "rtp", "rtsp", "sdp"];
/// What a stream may name: more of the network, and nothing on this machine.
const PROTOCOLS: &str = "http,https,httpproxy,tcp,tls,crypto,data,udp,udplite,rtp,srtp,rtmp,rtmpe,rtmps,rtmpt,rtmpte,rtmpts,ffrtmpcrypt,ffrtmphttp,mmsh,mmst,ftp,srt,rist";

/// Keep an item to itself: what it is and the captions beside it, but no file
/// or device it names. mpv and FFmpeg hold to this, so the player need not
/// know how a list, a cue sheet or an edit list is written.
pub fn limit(mpv: &Mpv, path: &str, typed: bool) {
    let set = |name: &str, value: &str| {
        if let Err(e) = mpv.command(&["set", &format!("file-local-options/{name}"), value]) {
            crate::text::trace(&format!("cannot limit an item: {e}"));
        }
    };
    let formats = |streams: bool| {
        let all = mpv.property("demuxer-lavf-list").unwrap_or_default();
        let kept = |name: &&str| !REACHING.contains(name) || streams && STREAMS.contains(name);
        let kept = all.split(',').filter(kept).collect::<Vec<_>>().join(",");
        let mut value = mpv.property("options/demuxer-lavf-o").unwrap_or_default();
        let more = [("format_whitelist", kept.as_str()), ("protocol_whitelist", PROTOCOLS)];
        // A file of captions may lie in two parts, so files stay allowed there.
        for (name, list) in more.into_iter().take(if streams { 2 } else { 1 }) {
            if !value.is_empty() {
                value.push(',');
            }
            // mpv reads the length first, so the commas are part of the value.
            value.push_str(&format!("{name}=%{}%{list}", list.len()));
        }
        set("demuxer-lavf-o", &value);
    };
    if path == "-" {
        if !typed {
            set("access-references", "no");
            formats(false);
        }
        return;
    }
    let Some(file) = local(path) else {
        if network(path) {
            formats(true);
        }
        return;
    };
    let pipes = pipes_beside(&file);
    if pipes.iter().any(|p| p.extension().is_some()) {
        // One of them may be named like the captions of this film.
        set("autoload-files", "no");
    }
    if !file.is_file() {
        return;
    }
    let ending = file
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if typed {
        // A film may have anything beside it. A list may name what it likes.
        let films = ["options/video-exts", "options/audio-exts"].map(|list| mpv.property(list).unwrap_or_default());
        if films.iter().any(|list| list.split(',').any(|e| e == ending)) {
            formats(false);
        }
        return;
    }
    formats(false);
    if ["m3u", "m3u8", "pls"].contains(&ending.as_str()) {
        // Read as nothing else. Its items come by here themselves.
        set("demuxer", "playlist");
    } else if is_matroska(&file) && pipes.is_empty() {
        // Linked chapters lie in other films of the same folder.
        set("demuxer", "mkv");
    } else {
        set("access-references", "no");
    }
}

fn is_matroska(file: &Path) -> bool {
    use std::io::Read as _;
    let mut start = [0; 4];
    let read = std::fs::File::open(file).and_then(|mut f| f.read_exact(&mut start));
    read.is_ok() && start == [0x1a, 0x45, 0xdf, 0xa3]
}

/// Whether an address nobody typed may be opened. A device or a pipe blocks
/// the player or takes its keyboard, and mpv's own schemes reach local files
/// by other names.
pub fn openable(address: &str) -> bool {
    let Some(path) = local(address) else {
        return network(address);
    };
    match std::fs::metadata(&path) {
        Ok(m) => m.is_file() || m.is_dir(),
        // What cannot be found or reached fails in mpv, which says so better.
        Err(e) => matches!(
            e.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::PermissionDenied
        ),
    }
}

/// What to open for a track a caller names: an absolute path, which mpv reads
/// no other meaning into, or an address on the network.
pub fn track(address: &str) -> Option<String> {
    let Some(path) = local(address) else {
        return network(address).then(|| address.into());
    };
    let path = std::path::absolute(path).ok()?;
    // The pictures of an `.idx` are in a file beside it.
    let whole = path.extension().is_none_or(|e| !e.eq_ignore_ascii_case("idx")) || pipes_beside(&path).is_empty();
    let plain = whole && std::fs::metadata(&path).is_ok_and(|m| m.is_file());
    plain.then(|| crate::text::from_bytes(path.as_os_str().as_bytes()))
}

fn scheme(address: &str) -> Option<(&str, &str)> {
    address
        .split_once("://")
        .filter(|(name, _)| name.bytes().all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b)))
}

fn local(address: &str) -> Option<std::path::PathBuf> {
    match scheme(address) {
        Some((name, rest)) if name.eq_ignore_ascii_case("file") => {
            Some(crate::text::to_path(&crate::text::unescape(rest)))
        }
        Some(_) => None,
        None => Some(crate::text::to_path(address)),
    }
}

fn network(address: &str) -> bool {
    // Without `tls`, whose addresses can name files of keys to read.
    const NETWORK: [&str; 32] = [
        "http", "https", "ytdl", "rtmp", "rtmpe", "rtmps", "rtmpt", "rtmpte", "rtmpts", "rtsp", "rtsps", "mms", "mmsh",
        "mmst", "srt", "rist", "udp", "udplite", "rtp", "srtp", "tcp", "ftp", "ftps", "sftp", "smb", "dav", "davs",
        "webdav", "webdavs", "ipfs", "ipns", "gopher",
    ];
    scheme(address).is_some_and(|(name, _)| NETWORK.contains(&name.to_ascii_lowercase().as_str()))
}

/// Pipes and devices in the folder of a file, by link or by themselves.
fn pipes_beside(path: &Path) -> Vec<std::path::PathBuf> {
    let pipe = |t: std::fs::FileType| t.is_fifo() || t.is_char_device() || t.is_block_device();
    let entries = path.parent().and_then(|folder| std::fs::read_dir(folder).ok());
    let entries = entries.into_iter().flatten().flatten();
    entries
        .filter(|e| match e.file_type() {
            Ok(t) if t.is_symlink() => std::fs::metadata(e.path()).is_ok_and(|m| pipe(m.file_type())),
            Ok(t) => pipe(t),
            Err(_) => false,
        })
        .map(|e| e.path())
        .collect()
}

/// What to call the playing item. mpv names an untitled stream after its
/// address, so the title is only usable next to the path it belongs to.
fn title(property: impl Fn(&str) -> Option<String>) -> Option<String> {
    let path = property("path")?;
    let title = property("media-title")?;
    // When the next item opened in between, its own changes follow.
    (property("path").as_ref() == Some(&path)).then(|| media_name(&title, &path))
}

fn event_loop<T: From<EngineEvent>>(mpv: &Mpv, threads: bool, rules: &Rules, stop: &AtomicBool, tx: &Sender<T>) {
    let mut followed = Followed::default();
    while !stop.load(Ordering::SeqCst) {
        let ev = mpv.wait_event(1.0);
        let out = match ev {
            Event::Loading(id) => {
                let refused = admit(mpv, rules, &mut followed);
                mpv.continue_hook(id);
                match refused {
                    Some(path) => EngineEvent::Refused(crate::text::address_name(&path)),
                    None => continue,
                }
            }
            Event::NotOpened(id) => {
                not_opened(mpv, rules, &mut followed);
                mpv.continue_hook(id);
                continue;
            }
            Event::Preloaded(id) => {
                if threads
                    && below_4k(|key| mpv.property(key)) == Some(true)
                    && mpv.command(&["set", "file-local-options/vd-lavc-threads", "4"]).is_ok()
                {
                    crate::text::trace("decoder threads 4");
                }
                EngineEvent::Opening(id)
            }
            Event::StartFile => EngineEvent::Starting,
            Event::Other | Event::Seek | Event::VideoReconfig => continue,
            Event::Shutdown => EngineEvent::Shutdown,
            Event::FileLoaded => EngineEvent::FileLoaded,
            Event::PlaybackRestart => EngineEvent::Restarted,
            Event::EndFile(r) => EngineEvent::EndFile(r),
            Event::CommandReply { id, error } => EngineEvent::Reply { id, error },
            Event::Log { prefix, level, text } => EngineEvent::Log(format!("[{prefix}] {level}: {}", text.trim_end())),
            Event::Property { id, value } => {
                let Some((which, _, _)) = WATCHED.get((id as usize).wrapping_sub(1)) else {
                    continue;
                };
                if matches!(which, Watched::Title | Watched::Path)
                    && let Some(name) = title(|key| mpv.property(key))
                    && tx.send(EngineEvent::Prop(Prop::Title(name)).into()).is_err()
                {
                    return;
                }
                match translate(*which, value) {
                    Some(p) => EngineEvent::Prop(p),
                    None => continue,
                }
            }
        };
        let shutdown = matches!(out, EngineEvent::Shutdown);
        if tx.send(out.into()).is_err() || shutdown {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unload_does_not_clear_the_session_clock() {
        for property in [Watched::TimePos, Watched::Duration] {
            assert!(translate(property, PropValue::Unavailable).is_none());
        }
        assert!(matches!(
            translate(Watched::TimePos, PropValue::Double(0.0)),
            Some(Prop::Time(Some(0.0)))
        ));
    }

    #[test]
    fn a_playlist_opens_files_and_network_addresses_only() {
        let link = std::env::temp_dir().join(format!("kinetty-device-{}.mkv", std::process::id()));
        std::os::unix::fs::symlink("/dev/null", &link).unwrap();
        for bad in [
            "/dev/null",
            "/dev/tty",
            "file:///dev/null",
            "FILE:///dev/%6eull",
            "/tmp/../dev/null",
            link.to_str().unwrap(),
            "edl:///dev/tty",
            "av://lavfi:testsrc",
            "fd://0",
            "memory://#EXTM3U",
            "tls://x.org?cafile=/dev/tty",
        ] {
            assert!(!openable(bad), "{bad}");
        }
        std::fs::remove_file(&link).unwrap();
        let own = std::env::current_exe().unwrap();
        for good in [
            own.to_str().unwrap(),
            "/tmp",
            "/no/such/film.mkv",
            "https://x.org/a.m3u8?u=file:///dev/tty",
            "HTTP://x.org/a",
            "ytdl://abc",
            "What? A film: part 1.mkv",
        ] {
            assert!(openable(good), "{good}");
        }
    }

    fn folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("kinetty-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn only_yt_dlp_opens_the_pages_its_script_takes_first() {
        for page in [
            "ytdl://abc",
            "https://www.youtube.com/watch?v=x",
            "http://YouTu.be/x",
            "https://m.twitch.tv?x",
        ] {
            assert!(only_for_ytdlp(page), "{page}");
        }
        for other in [
            "https://x.org/youtube.com/a.mkv",
            "https://notyoutube.com/a",
            "/films/youtube.com",
            "rtsp://youtube.com/a",
        ] {
            assert!(!only_for_ytdlp(other), "{other}");
        }
    }

    #[test]
    fn a_callers_track_opens_as_what_was_checked() {
        let dir = folder("tracks");
        let captions = dir.join("one two.srt");
        std::fs::write(&captions, "x").unwrap();
        let captions = captions.to_str().unwrap();
        assert_eq!(track(captions).as_deref(), Some(captions));
        let address = format!("file://{}", captions.replace(' ', "%20"));
        assert_eq!(track(&address).as_deref(), Some(captions));
        assert_eq!(track("https://x.org/a.vtt").as_deref(), Some("https://x.org/a.vtt"));
        // mpv would read a scheme or a home folder into a name left relative.
        let here = std::env::current_dir().unwrap().join("Cargo.toml");
        assert_eq!(track("Cargo.toml").as_deref(), here.to_str());
        let home = std::env::var("HOME").unwrap();
        for bad in [
            "-",
            "~",
            "~/..",
            &home,
            "/dev/null",
            "file:///dev/null%00",
            "/dev/null\0",
            "/no/such/captions.srt",
            "edl:///dev/tty",
            "fd://0",
        ] {
            assert_eq!(track(bad), None, "{bad}");
        }
        let pictures = dir.join("a.IDX");
        std::fs::write(&pictures, "x").unwrap();
        assert!(track(pictures.to_str().unwrap()).is_some());
        std::os::unix::fs::symlink("/dev/null", dir.join("a.SUB")).unwrap();
        assert_eq!(track(pictures.to_str().unwrap()), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pipes_and_devices_beside_a_film_are_found_through_links() {
        let dir = folder("beside");
        let film = dir.join("film.mkv");
        std::fs::write(&film, "x").unwrap();
        std::fs::create_dir(dir.join("extras")).unwrap();
        std::os::unix::fs::symlink("film.mkv", dir.join("same.mkv")).unwrap();
        assert!(pipes_beside(&film).is_empty());
        let link = dir.join("film.srt");
        std::os::unix::fs::symlink("/dev/null", &link).unwrap();
        assert_eq!(pipes_beside(&film), [link]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_title_waits_for_the_address_it_belongs_to() {
        let steady = |key: &str| {
            Some(
                if key == "path" {
                    "https://x.org/a.mkv?k=1"
                } else {
                    "a.mkv?k=1"
                }
                .to_owned(),
            )
        };
        assert_eq!(title(steady).as_deref(), Some("a.mkv"));
        let reads = std::cell::Cell::new(0);
        let switching = |key: &str| {
            reads.set(reads.get() + 1);
            Some(format!("{key}{}", reads.get()))
        };
        assert_eq!(title(switching), None);
    }

    #[test]
    fn decoder_threads_follow_the_largest_track() {
        let small = |w: &str, h: &str| {
            below_4k(|key| {
                Some(
                    match key {
                        "track-list/count" => "2",
                        "track-list/0/type" | "track-list/1/type" => "video",
                        "track-list/0/demux-w" => "1920",
                        "track-list/0/demux-h" => "1080",
                        "track-list/1/demux-w" => w,
                        "track-list/1/demux-h" => h,
                        _ => return None,
                    }
                    .to_owned(),
                )
            })
        };
        assert_eq!(small("2560", "1440"), Some(true));
        assert_eq!(small("3840", "1608"), Some(false));
        assert_eq!(small("3840", "2160"), Some(false));
        assert_eq!(small("0", "0"), Some(false));
        assert_eq!(below_4k(|_| None), None);
    }

    #[test]
    fn tracks_parse_from_mpv_json() {
        let json = r#"[{"id":1,"type":"video","selected":true},
            {"id":1,"type":"audio","lang":"jpn","title":"Japanese","selected":true},
            {"id":2,"type":"sub","lang":"eng","external":true,"codec":"ass"},
            {"id":9,"type":"weird"}]"#;
        let t = parse_tracks(json);
        assert_eq!(t.len(), 3);
        let signed = r#"[{"id":3,"type":"sub","external":true,"title":"en.vtt?key=secret",
            "external-filename":"https://cdn.x/en.vtt?key=secret"}]"#;
        assert_eq!(parse_tracks(signed)[0].label(), "cdn.x");
        for (title, file, shown) in [
            ("English (2).vtt", "/run/subs/English (2).vtt", "English (2)"),
            ("srt", "/films/film.srt", "file"),
            ("Vol. 2.ass notes", "/films/x.ass", "Vol. 2.ass notes"),
            ("Signs.ass", "", "Signs.ass"),
        ] {
            assert_eq!(track_title(title, file), shown);
        }
        assert_eq!(t[1].label(), "jpn · Japanese");
        assert!(t[2].external && t[2].kind == TrackKind::Sub);
    }

    #[test]
    fn malformed_json_yields_nothing() {
        assert!(parse_tracks("{oops").is_empty());
        assert!(parse_cache("null").is_empty());
        assert_eq!(
            parse_cache(r#"{"seekable-ranges":[{"start":1.5,"end":9}]}"#),
            vec![(1.5, 9.0)]
        );
    }
}
