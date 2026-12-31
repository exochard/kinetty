//! mpv as the playback engine: options, observed properties and the event
//! thread that turns libmpv events into typed [`EngineEvent`]s.
//!
//! mpv owns the media clock. The rest of the program only displays the last
//! observation it received here.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;

use serde::Deserialize;

use crate::mpv::{self, EndReason, Event, Mpv, PropKind, PropValue};
use crate::opening::{Gate, Rules};
use crate::text::{media_name, safe};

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
    SubsShown,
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

const WATCHED: [(Watched, &str, PropKind); 24] = [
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
    (Watched::SubsShown, "sub-visibility", PropKind::Flag),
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

/// A choice of track the viewer makes. Two tracks of subtitles show at once,
/// the second at the top.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Audio,
    Subtitles,
    Second,
}

impl Slot {
    pub fn kind(self) -> TrackKind {
        match self {
            Slot::Audio => TrackKind::Audio,
            Slot::Subtitles | Slot::Second => TrackKind::Sub,
        }
    }

    pub fn property(self) -> &'static str {
        match self {
            Slot::Audio => "aid",
            Slot::Subtitles => "sid",
            Slot::Second => "secondary-sid",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Slot::Audio => "Audio",
            Slot::Subtitles => "Subtitles",
            Slot::Second => "Second subtitles",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    pub id: i64,
    pub kind: TrackKind,
    pub title: String,
    pub lang: String,
    /// What it plays or shows as now.
    pub slot: Option<Slot>,
    pub external: bool,
    /// The name of its own file.
    pub file: String,
    pub codec: String,
}

impl Track {
    /// Short human label: language and title, cleaned for display.
    pub fn label(&self) -> String {
        let mut parts = Vec::new();
        let lang = crate::text::language(&self.lang);
        if !lang.is_empty() {
            parts.push(lang.to_owned());
        }
        if !self.title.is_empty() && self.title != self.lang {
            parts.push(self.title.clone());
        }
        if parts.is_empty() {
            parts.push(format!("#{}", self.id));
        }
        crate::text::clean(&parts.join(" · "))
    }

    /// Subtitles drawn as pictures, which hold no text to search.
    pub fn pictures(&self) -> bool {
        ["hdmv_pgs_subtitle", "dvd_subtitle", "dvb_subtitle", "xsub"].contains(&self.codec.as_str())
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
    /// Which of two selections at once it is.
    #[serde(default, rename = "main-selection")]
    order: i64,
    #[serde(default)]
    external: bool,
    #[serde(default, rename = "external-filename")]
    file: String,
    #[serde(default)]
    codec: Option<String>,
}

/// How far ahead of a picture an exact seek has to start in the file that is
/// open. A recording has no index, so mpv lands anywhere in it and finds no
/// picture before the next whole one. When none follows it takes the film for
/// ended and closes it.
pub fn early(mpv: &Mpv) -> f64 {
    let format = mpv.property("file-format").unwrap_or_default();
    if ["mpegts", "mpeg"].contains(&format.as_str()) {
        12.0
    } else {
        0.0
    }
}

/// Whether nothing but an exact seek is sure to find a picture at `time`, so
/// near the end of a film that has to be read so `early`.
pub fn only_exactly(time: f64, film: Option<f64>, early: f64) -> bool {
    film.is_some_and(|end| end - time < early)
}

/// A file may say that it never ends, or that it ends before it begins, or
/// later than any clock counts.
pub fn lasting(seconds: &f64) -> bool {
    *seconds > 0.0 && *seconds < f64::from(u32::MAX)
}

/// mpv names an untitled external track after its file, less what the name
/// shares with the video. The extension says nothing the codec column does not.
fn track_title(title: &str, file: &str) -> String {
    let title = media_name(title, file);
    let caption = |ext: &str| ["ass", "srt", "ssa", "sub", "vtt"].contains(&ext.to_ascii_lowercase().as_str());
    match title.rsplit_once('.') {
        _ if file.is_empty() => safe(&title),
        Some((stem, ext)) if caption(ext) && !stem.is_empty() => stem.into(),
        None if caption(&title) => crate::text::address_name(file),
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
            let slot = match kind {
                TrackKind::Audio => Some(Slot::Audio),
                TrackKind::Sub if t.order == 1 => Some(Slot::Second),
                TrackKind::Sub => Some(Slot::Subtitles),
                TrackKind::Video => None,
            };
            Some(Track {
                id: t.id,
                kind,
                title: t.title.map(|title| track_title(&title, &t.file)).unwrap_or_default(),
                lang: t.lang.unwrap_or_default(),
                slot: slot.filter(|_| t.selected),
                external: t.external,
                file: if t.external {
                    crate::text::address_name(&t.file)
                } else {
                    String::new()
                },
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
    SubsShown(bool),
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
    /// A file is open and waits for `continue_hook` before it plays. The names
    /// are of captions that did not open.
    Opening(u64, Vec<String>),
    FileLoaded,
    Restarted,
    /// Why an item ended, and its id in mpv's playlist.
    EndFile(EndReason, i64),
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
        Watched::Duration => Prop::Duration(Some(double(&value).filter(lasting)?)),
        Watched::Seeking => Prop::Seeking(flag(&value)),
        Watched::Buffering => Prop::Buffering(flag(&value)),
        Watched::Seekable => Prop::Seekable(flag(&value)),
        Watched::Volume => Prop::Volume(double(&value)?),
        Watched::Mute => Prop::Mute(flag(&value)),
        Watched::Speed => Prop::Speed(double(&value)?),
        Watched::SubDelay => Prop::SubDelay(double(&value).unwrap_or(0.0)),
        Watched::SubsShown => Prop::SubsShown(flag(&value)),
        Watched::AudioDelay => Prop::AudioDelay(double(&value).unwrap_or(0.0)),
        Watched::Chapter => Prop::Chapter(double(&value).filter(|c| *c >= 0.0).map(|c| c as usize)),
        Watched::Chapters => {
            let mut chapters: Vec<Chapter> = serde_json::from_str(&text(value)).unwrap_or_default();
            chapters.iter_mut().for_each(|c| c.title = safe(&c.title));
            Prop::Chapters(chapters)
        }
        Watched::Tracks => Prop::Tracks(parse_tracks(&text(value))),
        // Read together with the address it may come from, see `title`.
        Watched::Title => return None,
        Watched::Cache => Prop::Cached(parse_cache(&text(value))),
        Watched::Width => Prop::Width(double(&value)),
        Watched::Height => Prop::Height(double(&value)),
        Watched::Turned => Prop::Turned(double(&value).is_some_and(|degrees| degrees.rem_euclid(180.0) == 90.0)),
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
        ("use-filedir-conf", "no"),
        ("player-operation-mode", "cplayer"),
        ("force-window", "no"),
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

/// Those among them that no profile of mpv may change. They are set once more
/// after the viewer's own.
pub fn owned_options() -> impl Iterator<Item = (String, String)> {
    let owned = |name: &str| crate::config::engine_option_conflict(name).is_some();
    base_options().into_iter().filter(move |(name, _)| owned(name))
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
                .spawn(move || event_loop(&mpv, threads, Gate::new(rules), &stop, &tx))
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
/// filter instead. Called before an item plays, and when the renderer changes,
/// with the track that was put aside for that.
pub fn turn_for_software(mpv: &Mpv, aside: Option<&str>) {
    // The second filter takes back the mark that says the picture lies on its side.
    const LABELS: [&str; 2] = ["@kinetty-turn", "@kinetty-turned"];
    if mpv.property("vf").is_some_and(|vf| vf.contains(LABELS[0])) {
        for label in LABELS {
            let _ = mpv.command(&["vf", "remove", label]);
        }
    }
    // Before a track is selected, `vid` is what somebody asked for.
    let id = |name| mpv.property(name)?.parse().ok();
    let track = aside
        .and_then(|id| id.parse().ok())
        .or_else(|| id("current-tracks/video/id"))
        .or_else(|| id("vid"));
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

/// What to call the playing item. mpv names an untitled stream after its
/// address, so the title is only usable next to the path it belongs to.
fn title(property: impl Fn(&str) -> Option<String>) -> Option<String> {
    let path = property("path")?;
    let title = property("media-title")?;
    // When the next item opened in between, its own changes follow.
    (property("path").as_ref() == Some(&path)).then(|| media_name(&title, &path))
}

/// A line of mpv's log. The first error after an item starts is what stopped
/// it; those that follow say it again in other words. Only yt-dlp knows more,
/// unless there is nothing at the address.
fn noted(reason: &mut Option<(bool, String)>, prefix: &str, level: &str, text: &str) -> EngineEvent {
    let text = text.trim_end();
    let site = prefix == "ytdl_hook" && text.starts_with("ERROR: ");
    let better = |(page, why): &(bool, String)| site && !page && !why.contains("HTTP error 404");
    // What a server refuses is only a warning to FFmpeg before version 9.
    let refused = prefix == "ffmpeg" && level == "warn" && text.contains("HTTP error ");
    if (refused || matches!(level, "error" | "fatal")) && reason.as_ref().is_none_or(better) {
        let told = text.strip_prefix("error: ").unwrap_or(text);
        let told = told.strip_prefix("ERROR: ").unwrap_or(told);
        // Some FFmpegs begin with the protocol and end with what the server calls it.
        let told = ["http: ", "https: "]
            .iter()
            .find_map(|p| told.strip_prefix(p))
            .unwrap_or(told);
        *reason = Some((prefix == "ytdl_hook", told.trim_end_matches('.').to_owned()));
    }
    EngineEvent::Log(format!("[{prefix}] {level}: {text}"))
}

fn event_loop<T: From<EngineEvent>>(mpv: &Mpv, threads: bool, mut gate: Gate, stop: &AtomicBool, tx: &Sender<T>) {
    let mut reason = None;
    // An item that did not open. mpv hands out its events before its log, so it
    // goes on once the log is read.
    let mut given_up = None;
    while !stop.load(Ordering::SeqCst) {
        let ev = mpv.wait_event(if given_up.is_some() { 0.0 } else { 1.0 });
        let out = match ev {
            Event::Loading(id) => {
                let refused = gate.loading(mpv);
                mpv.continue_hook(id);
                match refused {
                    Some(name) => EngineEvent::Refused(name),
                    None => continue,
                }
            }
            Event::NotOpened(id) => {
                gate.failed(mpv);
                mpv.continue_hook(id);
                continue;
            }
            Event::GivenUp(id) => {
                given_up = Some(id);
                continue;
            }
            Event::Nothing => {
                given_up.take().inspect(|id| mpv.continue_hook(*id));
                continue;
            }
            Event::Preloaded(id) => {
                let unopened = gate.opened(mpv);
                if threads
                    && below_4k(|key| mpv.property(key)) == Some(true)
                    && mpv.command(&["set", "file-local-options/vd-lavc-threads", "4"]).is_ok()
                {
                    crate::text::trace("decoder threads 4");
                }
                EngineEvent::Opening(id, unopened)
            }
            Event::StartFile => {
                reason = None;
                EngineEvent::Starting
            }
            // Only the encoder of a clip asks to be told.
            Event::Closing(id) => {
                mpv.continue_hook(id);
                continue;
            }
            Event::Other | Event::Seek | Event::VideoReconfig => continue,
            Event::Shutdown => EngineEvent::Shutdown,
            Event::FileLoaded => EngineEvent::FileLoaded,
            Event::PlaybackRestart => EngineEvent::Restarted,
            Event::EndFile(EndReason::NotOpened(told), item) => {
                let why = reason.take().map_or(told, |(_, why)| why);
                EngineEvent::EndFile(EndReason::Error(why), item)
            }
            // A web page is no film to mpv, and yt-dlp knows what is wrong with it.
            Event::EndFile(EndReason::Error(told), item) => {
                let page = reason.take().filter(|(page, _)| *page);
                EngineEvent::EndFile(EndReason::Error(page.map_or(told, |(_, why)| why)), item)
            }
            Event::EndFile(why, item) => EngineEvent::EndFile(why, item),
            Event::CommandReply { id, error } => EngineEvent::Reply { id, error },
            Event::Log { prefix, level, text } => noted(&mut reason, &prefix, &level, &text),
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
    fn no_profile_of_mpv_takes_what_the_player_owns() {
        let mut options = base_options();
        options.push(("profile".into(), "pseudo-gui".into()));
        options.extend(owned_options());
        let mpv = Mpv::new(&options).unwrap();
        let plain = Mpv::new(&base_options()).unwrap();
        for (name, value) in owned_options() {
            // Some versions do not give every option back.
            let shown = plain.property(&name).map(|_| value);
            assert_eq!(mpv.property(&name), shown, "{name}");
        }
    }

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
    fn a_file_lasts_as_long_as_a_clock_can_count() {
        let no = [f64::NAN, f64::INFINITY, -1.0, 0.0, 1e300, 1e10];
        assert!(!no.iter().any(lasting) && [0.04, 1e6].iter().all(lasting));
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
            ("srt", "/films/film.srt", "film.srt"),
            ("Vol. 2.ass notes", "/films/x.ass", "Vol. 2.ass notes"),
            ("Signs.ass", "", "Signs.ass"),
        ] {
            assert_eq!(track_title(title, file), shown);
        }
        assert_eq!(t[1].label(), "ja · Japanese");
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
