//! The event loop. One thread owns all state: it applies input, engine
//! events and timers, sends commands to mpv and redraws.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossterm::event::{
    Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use crate::actions::ActionId;
use crate::command::{self, ChapterPick, Command, Editor, Panel, SeekTarget, TrackPick};
use crate::config::{self, Controls, Settings};
use crate::cues::Transcript;
use crate::dialogue::{Source, Then};
use crate::engine::{Chapter, Engine, EngineEvent, Prop, Slot, Track, TrackKind, lasting};
use crate::input::{Heard, Input, Listener};
use crate::kitty::{self, Frame, FramePixels};
use crate::link::Link;
use crate::mpv::EndReason;
use crate::navigation::Prefix;
use crate::opening::{self, Extra, Origin, Rules};
use crate::playlist::{self, Edit, Item};
use crate::render::{self, Renderer, Target};
use crate::save::{Kind, Saving};
use crate::session::{EndKind, Events, Manifest, Outcome, Skip};
use crate::term::{self, Out, TextSink};
use crate::text::{language, media_name};
use crate::thumbs::{Ask, Thumb, Thumbnailer, What};
use crate::timeline::{Motion, PendingSeek, Scrub};
use crate::ui::{self, Hit, Layout};
use crate::watch::{Film, Left};

mod cutting;

pub enum AppEvent {
    Input(TermEvent),
    Resized,
    InputClosed,
    Engine(EngineEvent),
    Thumb(Thumb),
    /// The dialogue reader finished; the next tick collects its rows.
    DialogueRead,
    /// A setting could not be written; the next tick says why.
    NotSaved,
    /// A picture or a clip is further on its way to its file.
    Saved,
    /// The first picture has been drawn.
    Drawn,
    /// A paste is over.
    Pasted,
    /// A paste was too long to be taken.
    TooLong,
}

impl From<EngineEvent> for AppEvent {
    fn from(e: EngineEvent) -> Self {
        AppEvent::Engine(e)
    }
}

impl From<Thumb> for AppEvent {
    fn from(t: Thumb) -> Self {
        AppEvent::Thumb(t)
    }
}

/// The last values mpv reported.
#[derive(Clone, Debug, Default)]
pub struct Media {
    /// Something has been open in this session.
    pub loaded: bool,
    /// Since when mpv has been opening the next item.
    pub opening: Option<Instant>,
    pub paused: bool,
    pub time: Option<f64>,
    pub duration: Option<f64>,
    /// Since when mpv looks for the picture to go on from.
    pub seeking: Option<Instant>,
    pub buffering: bool,
    pub seekable: bool,
    /// Nominal length of one frame, when the file declares a rate.
    pub frame: Option<f64>,
    pub volume: f64,
    pub mute: bool,
    pub speed: f64,
    pub sub_delay: f64,
    pub chapter: Option<usize>,
    pub chapters: Vec<Chapter>,
    pub tracks: Vec<Track>,
    pub title: String,
    pub cached: Vec<(f64, f64)>,
    pub width: Option<f64>,
    pub height: Option<f64>,
    /// Both are the size before the renderer turns the picture on its side.
    pub turned: bool,
    pub idle: bool,
    pub playlist_pos: Option<usize>,
    pub playlist_count: usize,
    /// Items of the playlist that did not play, by mpv's ids.
    pub failed: BTreeMap<i64, String>,
    pub path: String,
}

impl Media {
    pub fn aspect(&self) -> Option<f64> {
        match (self.width, self.height) {
            (Some(w), Some(h)) if w > 0.0 && h > 0.0 => Some(if self.turned { h / w } else { w / h }),
            _ => None,
        }
    }

    pub fn track(&self, slot: Slot) -> Option<&Track> {
        self.tracks.iter().find(|t| t.slot == Some(slot))
    }

    /// The item on screen is open. Between items the old values linger.
    pub fn ready(&self) -> bool {
        self.loaded && self.opening.is_none()
    }

    /// Nothing moves until more of the file arrives. mpv tells so for a film
    /// that runs dry, and not for a seek to a part it does not have.
    pub fn waiting(&self, now: Instant) -> bool {
        const LONG: Duration = Duration::from_millis(500);
        let long = |since: Option<Instant>| since.is_some_and(|t| now.duration_since(t) >= LONG);
        self.buffering || !self.loaded || long(self.opening) || long(self.seeking)
    }

    /// A seek brought something. Another one may be on the way already, and mpv
    /// reports the two as one.
    fn landed(&mut self, now: Instant) {
        self.seeking = self.seeking.map(|_| now);
    }

    /// Seeking makes sense: a known duration and a seekable stream.
    pub fn can_seek(&self) -> bool {
        self.ready() && self.seekable && self.duration.is_some()
    }
}

/// What the caller handed over, or the standalone defaults.
pub struct Context {
    pub episodes: Vec<(String, String)>,
    pub episode: Option<String>,
    pub marks: std::collections::BTreeMap<char, f64>,
    pub sources: Vec<String>,
    pub store: Option<crate::watch::Store>,
    pub queue_start: Option<usize>,
    /// Items of a saved queue that nobody typed.
    pub listed: std::collections::HashSet<String>,
    pub title: Option<String>,
    pub headers: Vec<String>,
    pub skips: Vec<Skip>,
    pub auto_skip: Vec<String>,
    pub qualities: Vec<(String, bool)>,
    pub has_previous: bool,
    pub has_next: bool,
    pub start: Option<f64>,
    pub sub_delay: Option<f64>,
    pub audio_files: Vec<String>,
    pub sub_files: Vec<crate::session::SubFile>,
    pub chapter_marks: Vec<Chapter>,
    pub stream_bps: Option<u64>,
    pub result: Option<PathBuf>,
    pub options: Vec<(String, String)>,
    /// Options and sound of the caller's the player leaves out.
    pub ignored: Vec<String>,
    /// Captions of the caller's that did not open.
    pub unopened: Vec<String>,
    pub sharpen: Option<f64>,
    pub events: Events,
}

impl Context {
    pub fn standalone(sources: Vec<String>) -> Self {
        Context {
            sources,
            store: None,
            queue_start: None,
            listed: Default::default(),
            episodes: vec![],
            episode: None,
            marks: Default::default(),
            title: None,
            headers: Vec::new(),
            skips: Vec::new(),
            auto_skip: Vec::new(),
            qualities: Vec::new(),
            has_previous: false,
            has_next: false,
            start: None,
            sub_delay: None,
            audio_files: Vec::new(),
            sub_files: Vec::new(),
            chapter_marks: Vec::new(),
            stream_bps: None,
            result: None,
            options: Vec::new(),
            ignored: Vec::new(),
            unopened: Vec::new(),
            sharpen: None,
            events: Events::connect(None).expect("no socket means no failure"),
        }
    }

    pub fn from_manifest(mut m: Manifest) -> Result<Self, String> {
        // These open beside the video, past the check its own address gets.
        m.audio_files.retain_mut(|sound| match opening::track(sound) {
            Some(path) => {
                *sound = path;
                true
            }
            None => {
                m.ignored.push(crate::text::address_name(sound));
                false
            }
        });
        let mut unopened = Vec::new();
        m.sub_files.retain_mut(|captions| match opening::track(&captions.path) {
            Some(path) => {
                captions.path = path;
                true
            }
            None => {
                unopened.push(captions_name(captions));
                false
            }
        });
        let events = Events::connect(m.events.as_deref())?;
        Ok(Context {
            sources: vec![m.source],
            store: None,
            queue_start: None,
            listed: Default::default(),
            episodes: m
                .episodes
                .into_iter()
                .map(|(ep, title)| (crate::text::clean(&ep), crate::text::clean(&title)))
                .collect(),
            episode: m.episode,
            marks: m.marks,
            title: (!m.title.is_empty()).then(|| crate::text::clean(&m.title)),
            headers: m.headers.iter().map(|(k, v)| format!("{k}: {v}")).collect(),
            skips: m.skips,
            auto_skip: m.auto_skip,
            qualities: m
                .qualities
                .into_iter()
                .map(|q| (crate::text::clean(&q.label), q.current))
                .collect(),
            has_previous: m.previous,
            has_next: m.next,
            start: m.start,
            sub_delay: m.sub_delay,
            audio_files: m.audio_files,
            sub_files: m.sub_files,
            chapter_marks: m
                .chapters
                .into_iter()
                .map(|c| Chapter {
                    title: c.title,
                    time: c.time,
                })
                .collect(),
            stream_bps: m.stream_bps.filter(|v| *v > 0),
            result: Some(m.result),
            options: m.options.into_iter().collect(),
            ignored: m.ignored,
            unopened,
            sharpen: m.sharpen,
            events,
        })
    }

    fn is_session(&self) -> bool {
        self.result.is_some()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum MenuKind {
    Dialogue,
    Playlist(Arc<[playlist::Item]>),
    Episodes,
    Themes,
    Tracks,
    Settings,
    Quality,
    Help,
    Stats,
}

#[derive(Clone, Debug)]
pub struct Menu {
    pub kind: MenuKind,
    pub preview: Option<config::Theme>,
    pub cursor: usize,
    pub scroll: usize,
    /// The subtitle delay `=` offered for the focused line.
    pub shift: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Info,
    Error,
}

pub struct Message {
    pub text: String,
    /// What a narrow window shows of it.
    pub short: Option<String>,
    pub tone: Tone,
    pub until: Instant,
}

/// A skip range currently under the play head.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveSkip {
    pub index: usize,
    pub label: String,
    pub end: f64,
}

pub struct Ui {
    pub size: term::Size,
    pub prompt: Option<Editor>,
    /// The command line as it was before the paste that arrives.
    before_paste: Option<Editor>,
    pub searching: bool,
    last_command: Option<Command>,
    history: crate::navigation::History,
    /// Text and target the prompt's preview showed at the last draw.
    pub prompt_target: Option<(String, f64)>,
    pub menus: Vec<Menu>,
    pub reveal_until: Option<Instant>,
    /// What [`Media::waiting`] said at the last look.
    pub waiting: bool,
    pub hover: Option<(u16, u16)>,
    pub scrub: Option<Scrub>,
    /// Values asked of mpv and not confirmed yet, by property name. The next
    /// key or quit can arrive before mpv reports the change, so steps start
    /// from here. A track is its id, or 0 for none.
    asked: BTreeMap<&'static str, (u64, f64)>,
    earlier_delays: Vec<f64>,
    /// The filter to return to when the one being typed is cancelled.
    kept_filter: Option<String>,
    pub pending_seek: Option<PendingSeek>,
    subtitle_position: u32,
    /// Size of the captions as mpv has it, see `fit_captions`.
    caption_scale: f64,
    pub message: Option<Message>,
    pub full_terminal: bool,
    pub layout: Layout,
    pub wave: crate::wave::Wave,
    /// The picture of it on the screen, and the timeline it is on.
    wave_shown: Option<(ratatui::layout::Rect, crate::wave::Swell)>,
    pub precision: Option<crate::timeline::Precision>,
    pub clip: Option<crate::clip::Clip>,
    pub thumb_shown: Option<(f64, kitty::Placement)>,
    /// The time and size of the preview under the pointer.
    pub thumb_asked: Option<(f64, (u32, u32))>,
    pub no_color: bool,
    /// What the terminal can do and how it looks.
    pub screen: kitty::Answers,
    pub themes: Vec<String>,
    pub last_click: Option<(Instant, u16, u16)>,
}

pub struct App {
    /// As last read, before anything the viewer changed in the player.
    file_settings: Settings,
    started: Instant,
    unconfirmed: Vec<Unconfirmed>,
    /// Requests for a caller's captions, and what to call them.
    captions_asked: Vec<(u64, String)>,
    /// Pictures and clips on their way to a file, and what was last said of it.
    saving: Vec<Saving>,
    saving_said: Option<String>,
    /// One is done and others are not: their message comes back.
    saving_next: bool,
    /// The player ends once they are there, or at once.
    /// Has whether the film stood still before.
    leaving: Option<bool>,
    hurried: bool,
    /// Where a file would go, for what was typed last.
    likely: RefCell<Option<(LikelyFile, Result<PathBuf, String>)>>,
    /// The film waits for its first picture.
    held: Option<Held>,
    /// The last command that pauses or plays, until mpv has answered it, and
    /// what it leads to.
    pausing: Option<(u64, bool)>,
    /// When mpv was asked for a line again that it may not have, and where
    /// the film was.
    replaying: Option<(Instant, f64)>,
    /// A caller's session keeps no settings and has none.
    saver: Option<config::Saver>,
    pub settings: Settings,
    pub config_file: Option<PathBuf>,
    pub profile_arg: Option<String>,
    pub overrides: Vec<String>,
    /// The `--set` values given at launch, which the player never saves over.
    launch_overrides: Vec<String>,
    /// The theme the file named when another one could not be saved there.
    theme_in_file: Option<Option<String>>,
    pub media: Media,
    pub ui: Ui,
    pub ctx: Context,
    pub skipped: Vec<bool>,
    /// The part under the play head when its key was last on offer.
    offered: Option<usize>,
    /// The automatic skip waiting for mpv's answer: request id and label.
    auto_skip_seek: Option<(u64, String)>,
    pub renderer_stats: Arc<render::Stats>,
    /// How many pictures the renderer had at the last look.
    pictures: u64,
    pub inspector: crate::inspector::Inspector,
    end: Option<(EndKind, Option<String>)>,
    last_progress: Option<Instant>,
    last_error: Option<String>,
    /// What broke the transfer of the open item. mpv may go on without it.
    torn: Option<String>,
    /// Why the item that is ending was never opened.
    refused: Option<String>,
    engine: Arc<crate::mpv::Mpv>,
    next_request: u64,
    quality_pick: Option<String>,
    episode_pick: Option<String>,
    pub nav: crate::navigation::Navigation,
    previews: Previews,
    rules: Rules,
    last: Arc<Mutex<Last>>,
    reported_failure: Option<String>,
    /// The picture is drawn by the GPU, as last seen, and the video track.
    on_gpu: bool,
    /// The GPU renderer is gone and the software one not there yet.
    between_renderers: bool,
    /// The video track to choose again when it is there, and its item.
    aside: Option<(String, Option<i64>)>,
    dialogue: Option<crate::dialogue::Load>,
}

/// What the name of a file that is only shown depends on.
#[derive(PartialEq)]
struct LikelyFile {
    clip: bool,
    typed: String,
    film: String,
    times: Vec<f64>,
    over: bool,
    room: usize,
}

/// A film that has yet to start.
#[derive(Default)]
struct Held {
    /// Somebody paused it meanwhile.
    paused: bool,
    /// When it was open.
    loaded: Option<Instant>,
}

/// The preview decoder, started on the first hover over the timeline and
/// replaced when the playing item changes.
struct Previews {
    worker: Option<Thumbnailer>,
    /// The one for the large pictures of a clip.
    fine: Option<Thumbnailer>,
    /// Told to stop, but not gone yet.
    leaving: Vec<JoinHandle<()>>,
    source: String,
    options: Vec<(String, String)>,
    tx: Sender<AppEvent>,
}

/// How long the shell's screen may stay without a picture to replace it.
const PATIENCE: Duration = Duration::from_millis(500);
impl Previews {
    fn close(&mut self) {
        self.leaving.retain(|thread| !thread.is_finished());
        let both = [self.worker.take(), self.fine.take()];
        self.leaving.extend(both.into_iter().flatten().map(Thumbnailer::stop));
    }
}

/// What to leave behind should mpv hold the main thread for good, as of the
/// last second.
struct Last {
    outcome: Outcome,
    /// The local history, and the marks the item opened with.
    store: Option<(crate::watch::Store, BTreeMap<char, f64>)>,
    /// What went wrong while closing.
    news: Vec<String>,
    /// What is still being saved.
    unsaved: Vec<String>,
    /// Files begun for it.
    parts: Vec<PathBuf>,
}

impl Default for Last {
    fn default() -> Self {
        Last {
            outcome: Outcome::unplayed(EndKind::Cancelled, None),
            store: None,
            news: Vec::new(),
            unsaved: Vec::new(),
            parts: Vec::new(),
        }
    }
}

impl Last {
    fn farewell(&mut self, result: Option<PathBuf>) -> term::Farewell {
        let outcome = self.outcome.clone();
        let mut news = std::mem::take(&mut self.news);
        let failed = outcome.reason == EndKind::Error && result.is_none();
        news.extend(outcome.error.clone().filter(|_| failed));
        // Any of it may have come to the disk a moment ago.
        if !self.unsaved.is_empty() {
            let unsaved = self.unsaved.join(", ");
            news.push(format!("closing took too long; may not be saved: {unsaved}"));
        }
        let (store, parts) = (self.store.take(), std::mem::take(&mut self.parts));
        term::Farewell {
            code: outcome.exit_code().into(),
            news,
            rest: Box::new(move || {
                if let Some(path) = &result {
                    let _ = crate::session::write_result(path, &outcome);
                }
                let place =
                    store.map(|(mut store, opened)| store.finish(Left::At(outcome.position), &opened, &outcome.marks));
                for part in &parts {
                    let _ = std::fs::remove_file(part);
                }
                place.and_then(Result::err).iter().map(forgotten).collect()
            }),
        }
    }
}

fn forgotten(e: &std::io::Error) -> String {
    format!("could not save local history: {e}")
}

/// A setting on its way to the file.
struct Unconfirmed {
    key: &'static str,
    id: u64,
    apply: Box<dyn FnOnce(&mut Settings)>,
}

/// How far from its end an item stops that lost its stream. Many end a little
/// before the length they give.
const EARLY: f64 = 10.0;

/// How long an error stays, unless a key comes first.
const ERROR_SECS: u64 = 6;
/// Previews lie over the text.
const THUMB_Z: i32 = 10;

/// A track may hold more lines than mpv has seen.
const UNREAD: &str = "No earlier line read yet";

/// Stands in for what the panic hook caught until `main` adds it.
pub const PANICKED: &str = "internal error";

/// Run a full playback session. Returns the outcome after the terminal is
/// restored.
pub fn run(
    settings: Settings,
    mut ctx: Context,
    signals: &term::Signals,
    config_file: Option<PathBuf>,
    profile_arg: Option<String>,
    overrides: Vec<String>,
) -> anyhow::Result<Outcome> {
    use anyhow::Context as _;
    let tty = term::open_tty().context("this player needs a terminal (/dev/tty)")?;
    let _sharing = kitty::Sharing::start();
    let mut session = term::Session::enter(signals).context("cannot set up the terminal")?;
    // Declared after the session, so an early return can still say why.
    let quiet = term::QuietStderr::new();
    let mut probe_tty = tty.try_clone()?;
    let (screen, heard) = match kitty::probe(&mut probe_tty, kitty::allow_shm(), &signals.end) {
        Ok(t) => t,
        Err(kitty::ProbeError::Cancelled) => return Ok(Outcome::unplayed(EndKind::Cancelled, None)),
        Err(e) => {
            drop(session);
            if let Some(name) = kitty::multiplexer() {
                anyhow::bail!("{name} does not pass pictures on to the terminal. Run kinetty outside {name}.");
            }
            anyhow::bail!(
                "{e}.\nThis player draws video with the Kitty graphics protocol (kitty, Ghostty, WezTerm, Konsole).\nRun it in such a terminal, or play the file in a windowed player such as mpv."
            );
        }
    };

    let size = term::size(&tty)?;
    if size.px_w == 0 || size.px_h == 0 {
        drop(session);
        anyhow::bail!(
            "the terminal does not report its size in pixels, so the picture cannot be scaled.\nInside a multiplexer, try the same command outside it. `kinetty --check` shows what the terminal reports."
        );
    }
    let (tx, rx) = mpsc::channel::<AppEvent>();
    let writer = term::Writer::spawn(&session, Link::new(screen.png && kitty::remote()))?;
    let last: Arc<Mutex<Last>> = Arc::default();
    let rescue = {
        let (result, last) = (ctx.result.clone(), last.clone());
        term::Rescue::start(&session, &writer, signals, &quiet, move || {
            let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
            last.farewell(result)
        })?
    };
    let input = InputThread::spawn(
        tx.clone(),
        Listener::new(tty.try_clone()?, signals.resized.try_clone()?, &heard),
        writer.frames(),
        rescue.asked.clone(),
    )?;

    let mut options = crate::engine::base_options();
    // yt-dlp reads pages a person asked for. An address from a caller, or from
    // a list, was checked by nobody who expects a program to follow it.
    let pages = !ctx.is_session() && ctx.sources.iter().any(|s| opening::is_page(s));
    options.push(("ytdl".into(), if pages { "yes" } else { "no" }.into()));
    if settings.ui.full_terminal {
        options.push(("panscan".into(), "1".into()));
    }
    for (k, v) in &settings.engine.options {
        options.push((k.clone(), v.clone()));
    }
    options.extend(crate::engine::owned_options());
    for (name, value) in player_options(&settings) {
        options.extend(value.map(|value| (name.into(), value)));
    }
    // The caller's list is complete; a copy found beside the file is the same track twice.
    if !ctx.sub_files.is_empty() && !settings.engine.options.contains_key("sub-auto") {
        options.push(("sub-auto".into(), "no".into()));
    }
    options.extend(ctx.options.iter().cloned());
    if ctx.is_session() {
        options.push(("ytdl".into(), "no".into()));
    }
    if let Some(t) = &ctx.title {
        options.push(("force-media-title".into(), t.clone()));
    }
    if let Some(s) = ctx.start {
        options.push(("start".into(), format!("{s:.3}")));
    }
    if let Some(d) = ctx.sub_delay {
        options.push(("sub-delay".into(), format!("{d:.3}")));
    }

    let rules = Rules {
        session: ctx.is_session(),
        typed_pages: pages && !settings.engine.options.contains_key("ytdl"),
        listed: std::mem::take(&mut ctx.listed),
        extras: extras(&mut ctx, &settings),
        sound: ctx.audio_files.clone(),
        again: None,
    };
    if rules.typed_pages {
        let own = settings.engine.options.get("script-opts");
        let own = own.map(String::as_str).unwrap_or_default();
        options.push(("script-opts".into(), opening::script_options(own)));
    }
    // The first picture has shaders to compile, and the clock of the film would
    // run on meanwhile.
    let held = !options.iter().any(|(name, _)| name == "pause");
    if held {
        options.push(("pause".into(), "yes".into()));
    }
    let mut engine =
        Engine::start(&options, rules.clone(), tx.clone()).map_err(|e| anyhow::anyhow!("mpv could not start: {e}"))?;
    let mpv = engine.mpv.clone();
    for h in &ctx.headers {
        mpv.command(&["change-list", "http-header-fields", "append", h])
            .map_err(|e| anyhow::anyhow!("{}", e.message))?;
    }
    // Paths travel as separate list items; no option string is built.
    for a in &ctx.audio_files {
        mpv.command(&["change-list", "audio-files", "append", a])
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    for (i, source) in ctx.sources.iter().enumerate() {
        let mode = if i == 0 && ctx.queue_start.is_none() {
            "replace"
        } else {
            "append"
        };
        let source = opening::source(source, ctx.is_session());
        mpv.command(&["loadfile", &source, mode])
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    if let Some(index) = ctx.queue_start {
        mpv.command(&["playlist-play-index", &index.to_string()])
            .map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    // The file opens while the GPU starts. It waits in `Opening` for its picture's place.
    let drawn = tx.clone();
    let mut renderer = Renderer::spawn(mpv.clone(), screen, writer.frames(), move || {
        drop(drawn.send(AppEvent::Drawn))
    })
    .map_err(|e| anyhow::anyhow!("video output could not start: {e}"))?;
    // Drawn by the GPU, a picture decoded there need not visit main memory.
    // Filters run in main memory and need the copy.
    let chosen = |name: &str| {
        options
            .iter()
            .skip(crate::engine::base_options().len())
            .any(|(k, _)| k == name || name == "vf" && k.starts_with("vf-"))
    };
    // Should the software renderer take over, mpv passes to the copying decoders.
    if renderer.stats.gpu.load(Ordering::SeqCst) && !chosen("hwdec") && !chosen("vf") {
        let _ = mpv.command(&["set", "hwdec", "auto-safe,auto-copy"]);
    }
    // Keep the shader available for mpv to reopen after a renderer reset.
    #[cfg(target_os = "linux")]
    let _lines = if renderer.stats.gpu.load(Ordering::SeqCst) && std::env::var("KINETTY_ANIME").as_deref() == Ok("1") {
        match line_shader(&mpv) {
            Ok(file) => Some(file),
            Err(e) => {
                crate::text::trace(&format!("line shader unavailable: {e}"));
                None
            }
        }
    } else {
        None
    };
    // Sharpening makes up for the software scaler; the GPU path scales with
    // mpv's own shaders and is left as mpv draws it.
    let sharpen = ctx.sharpen.or(settings.engine.sharpen).filter(|s| *s > 0.0);
    if let Some(s) = sharpen.filter(|_| !renderer.stats.gpu.load(std::sync::atomic::Ordering::SeqCst)) {
        // A libmpv without the filter still plays, unsharpened.
        if let Err(e) = mpv.command(&["vf", "append", &format!("cas={s:.2}")]) {
            crate::text::trace(&format!("sharpening unavailable: {e}"));
        }
    }

    let backend = CrosstermBackend::new(TextSink::new(writer.sender()));
    let mut terminal = Terminal::new(backend)?;
    let no_color = term::no_color();
    ctx.events.send(&serde_json::json!({"event": "started"}));
    let mut app = App::new(
        settings,
        ctx,
        mpv.clone(),
        renderer.stats.clone(),
        size,
        no_color,
        screen,
    );
    app.previews = Previews {
        worker: None,
        fine: None,
        leaving: Vec::new(),
        source: String::new(),
        options: options.clone(),
        tx,
    };
    app.held = held.then(Held::default);
    if !renderer.stats.gpu.load(Ordering::SeqCst) {
        app.let_go();
    }
    app.rules = rules;
    app.last = last.clone();
    app.config_file = config_file;
    app.profile_arg = profile_arg;
    app.launch_overrides = overrides.clone();
    app.overrides = overrides;
    // The delay a film starts with moves both tracks, as one set later does.
    if let Some((_, delay)) = options.iter().rfind(|(name, _)| name == "sub-delay")
        && let Ok(delay) = delay.parse()
        && !options.iter().any(|(name, _)| name == "secondary-sub-delay")
    {
        app.delay_second(delay);
    }

    if !app.ctx.is_session() {
        let (file, tx) = (app.config_file.clone(), app.previews.tx.clone());
        app.saver = Some(config::Saver::spawn(
            move |key, value| config::save(file.as_deref(), key, value),
            move || {
                let _ = tx.send(AppEvent::NotSaved);
            },
        )?);
    }

    let notes: Vec<String> = [app.no_theme(), app.unused()].into_iter().flatten().collect();
    if !notes.is_empty() {
        app.say(Tone::Info, notes.join(". "));
    }

    let mut io = Io {
        rx: &rx,
        terminal: &mut terminal,
        renderer: &renderer,
        writer: &writer,
        signals,
        asked: &rescue.asked,
        tty: &tty,
        session: &mut session,
    };
    // However the loop ends, what was watched still counts.
    let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| app.event_loop(&mut io)));
    match ran {
        Ok(Ok(())) => {}
        // Drawing fails when the terminal is gone.
        Ok(Err(_)) if term::hung_up(&tty) => {
            app.end.get_or_insert((EndKind::Cancelled, None));
        }
        Ok(Err(e)) => {
            app.end.get_or_insert((EndKind::Error, Some(format!("{e:#}"))));
        }
        // `main` adds what the panic said.
        Err(_) => app.end = Some((EndKind::Error, Some(PANICKED.into()))),
    }
    rescue.asked.seen();
    let outcome = app.outcome();
    // Silent at once, while what was watched is written down.
    app.set_prop("pause", "yes".into());
    let place = app.place();
    let place = app.ctx.store.as_mut().map(|store| {
        // Leaving before the first picture keeps the place.
        store.finish(Left::At(place), &app.nav.marks, &app.nav.changed)
    });
    // From here on mpv has to answer. The place needs only the disk, however
    // slow that is.
    let (queue, setting) = ("the queue", "the last change of a setting");
    let pictures = std::mem::take(&mut app.saving);
    pictures.iter().for_each(Saving::give_up);
    let mut unsaved: Vec<String> = app.ctx.store.iter().map(|_| queue.into()).collect();
    unsaved.extend((!app.unconfirmed.is_empty()).then(|| setting.into()));
    unsaved.extend(pictures.iter().map(|p| p.whole.clone()));
    *last.lock().unwrap_or_else(|e| e.into_inner()) = Last {
        outcome: outcome.clone(),
        store: None,
        news: place.and_then(Result::err).iter().map(forgotten).collect(),
        unsaved,
        parts: pictures.iter().map(|p| p.part.clone()).collect(),
    };
    // Whoever ends the player tells it, this thread or the rescue.
    let settled = |what: &str, wrong: Option<String>| {
        let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
        last.unsaved.retain(|name| name != what);
        let wrong = wrong.filter(|line| !last.news.contains(line));
        last.news.extend(wrong);
    };
    rescue.closing();
    // mpv discards the active index on stop, so the queue is copied first.
    if let Some(store) = &mut app.ctx.store {
        if app.media.loaded {
            store.snapshot(&app.engine, &app.rules);
        }
        settled(queue, store.save_queue().err().as_ref().map(forgotten));
    }
    if let Some(saver) = app.saver.take() {
        saver.flush();
        settled(setting, None);
        for e in saver.written().into_iter().filter_map(|w| w.error) {
            settled(setting, Some(format!("setting not saved: {e}")));
        }
    }
    let _ = app.engine.command(&["stop"]);

    // Teardown order: output producers, the render context, the event
    // thread, then the core, then the screen.
    app.previews.close();
    for thread in app.previews.leaving.drain(..) {
        let _ = thread.join();
    }
    renderer.shutdown();
    // One that waited for the renderer has its answer now.
    for picture in pictures {
        let name = picture.whole.clone();
        settled(&name, picture.end().err().map(|_| format!("not saved: {name}")));
    }
    // The answers still to come are the player's, not the shell's.
    writer.settle(&tty);
    input.stop();
    engine.stop_events();
    drop(app);
    drop(renderer);
    drop(engine);
    drop(mpv);
    // Dropped with the cursor hidden, it reports a dead terminal by panicking.
    if terminal.show_cursor().is_err() {
        std::mem::forget(terminal);
    } else {
        drop(terminal);
    }
    drop(writer);
    drop(quiet);
    drop(rescue);
    drop(session);
    let news = std::mem::take(&mut last.lock().unwrap_or_else(|e| e.into_inner()).news);
    news.iter().for_each(|line| crate::text::complain(line));
    Ok(outcome)
}

// libmpv loads custom shaders by path. An anonymous file keeps the
// shader bundled with the binary and needs no writable config directory.
#[cfg(target_os = "linux")]
fn line_shader(mpv: &crate::mpv::Mpv) -> anyhow::Result<std::fs::File> {
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd};

    // SAFETY: the name is NUL-terminated. A nonnegative return is a fresh fd.
    let fd = unsafe { libc::memfd_create(c"kinetty-lines".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    // SAFETY: ownership of the new fd passes to the file exactly once.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    file.write_all(include_bytes!("lines.glsl"))?;
    let path = format!("/proc/self/fd/{}", file.as_raw_fd());
    mpv.command(&["change-list", "glsl-shaders", "append", &path])?;
    Ok(file)
}

/// The mpv options the settings decide, unset where they leave mpv's own.
fn player_options(s: &Settings) -> [(&'static str, Option<String>); 9] {
    let text = |t: &String| Some(t.clone()).filter(|t| !t.is_empty());
    let sub = &s.subtitles;
    let scaled = (sub.scale - 1.0).abs() > f64::EPSILON;
    [
        ("sub-scale", scaled.then(|| format!("{:.2}", sub.scale))),
        ("sub-font", text(&sub.font)),
        ("sub-border-size", sub.border.map(|b| format!("{b}"))),
        ("sub-pos", sub.position.map(|p| format!("{}", p.clamp(0.0, 150.0)))),
        // One line then keeps about the distance from its edge of the one below, and two still clear it.
        ("secondary-sub-pos", Some("12".into())),
        (
            "sub-ass-override",
            Some(if sub.keep_ass_style { "no" } else { "force" }.into()),
        ),
        ("alang", text(&s.playback.audio_lang)),
        ("slang", text(&s.playback.sub_lang)),
        ("volume", s.playback.volume.map(|v| format!("{v}"))),
    ]
}

/// Values the file did not change since it was last read keep what the viewer
/// chose in the player.
fn keep_adjustments(new: &mut Settings, file: &Settings, now: &Settings) {
    fn keep<T: PartialEq + Clone>(new: &mut T, file: &T, now: &T) {
        if new == file {
            *new = now.clone();
        }
    }
    let (n, f, v) = (&mut new.subtitles, &file.subtitles, &now.subtitles);
    keep(&mut n.scale, &f.scale, &v.scale);
    keep(&mut n.position, &f.position, &v.position);
    keep(&mut n.keep_ass_style, &f.keep_ass_style, &v.keep_ass_style);
    let (n, f, v) = (&mut new.playback, &file.playback, &now.playback);
    keep(&mut n.audio_lang, &f.audio_lang, &v.audio_lang);
    keep(&mut n.sub_lang, &f.sub_lang, &v.sub_lang);
    keep(&mut n.auto_skip, &f.auto_skip, &v.auto_skip);
    let (n, f, v) = (&mut new.ui, &file.ui, &now.ui);
    keep(&mut n.controls, &f.controls, &v.controls);
    keep(&mut n.glyphs, &f.glyphs, &v.glyphs);
    keep(&mut n.thumbnails, &f.thumbnails, &v.thumbnails);
    keep(&mut n.full_terminal, &f.full_terminal, &v.full_terminal);
}

/// Handles the event loop borrows while it runs.
pub struct Io<'a> {
    rx: &'a Receiver<AppEvent>,
    terminal: &'a mut Terminal<CrosstermBackend<TextSink>>,
    renderer: &'a Renderer,
    writer: &'a term::Writer,
    signals: &'a term::Signals,
    asked: &'a term::Asked,
    tty: &'a std::fs::File,
    session: &'a mut term::Session,
}

struct InputThread {
    stop: Arc<AtomicBool>,
    handle: JoinHandle<()>,
}

impl InputThread {
    fn spawn(
        tx: Sender<AppEvent>,
        mut terminal: Listener,
        frames: term::FrameSender,
        asked: term::Asked,
    ) -> std::io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::Builder::new().name("input".into()).spawn(move || {
            while !flag.load(Ordering::SeqCst) {
                let inputs = match terminal.listen(Duration::from_millis(100)) {
                    Ok(Heard::Inputs(inputs)) => inputs,
                    Ok(Heard::Resized) => {
                        let _ = tx.send(AppEvent::Resized);
                        continue;
                    }
                    Ok(Heard::Nothing) => continue,
                    Ok(Heard::Closed) | Err(_) => break,
                };
                let now = Instant::now();
                for input in inputs {
                    match input {
                        Input::Read(id) => frames.read(id, now),
                        Input::Pasted => drop(tx.send(AppEvent::Pasted)),
                        Input::TooLong => drop(tx.send(AppEvent::TooLong)),
                        Input::Event(ev) => {
                            if matches!(&ev, TermEvent::Key(k) if key_name(k).as_deref() == Some("ctrl-c")) {
                                asked.ask();
                            }
                            if tx.send(AppEvent::Input(ev)).is_err() {
                                return;
                            }
                        }
                    }
                }
            }
            if !flag.load(Ordering::SeqCst) {
                let _ = tx.send(AppEvent::InputClosed);
            }
        })?;
        Ok(InputThread { stop, handle })
    }

    fn stop(self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.handle.join();
    }
}

/// Held with a letter, these type nothing.
const COMMANDS: KeyModifiers = KeyModifiers::SUPER.union(KeyModifiers::HYPER).union(KeyModifiers::META);

/// Turn a key event into the name used by bindings ("space", "shift-left").
pub fn key_name(k: &KeyEvent) -> Option<String> {
    const ALONE: KeyModifiers = KeyModifiers::ALT.union(COMMANDS);
    let held = |any: KeyModifiers| k.modifiers.intersects(any);
    let with = |shift: bool, name: String| {
        let mut name = if shift { format!("shift-{name}") } else { name };
        for (modifier, word) in [
            (KeyModifiers::ALT, "alt"),
            (KeyModifiers::CONTROL, "ctrl"),
            (KeyModifiers::SUPER, "super"),
            (KeyModifiers::HYPER, "hyper"),
            (KeyModifiers::META, "meta"),
        ] {
            if held(modifier) {
                name = format!("{word}-{name}");
            }
        }
        name
    };
    let base = match k.code {
        KeyCode::Char(' ') => "space".to_string(),
        KeyCode::Char(c) => {
            let (ctrl, shift) = (held(KeyModifiers::CONTROL), held(KeyModifiers::SHIFT));
            // A letter says by itself whether Shift was held, but not with Ctrl.
            return Some(match c {
                c if ctrl => with(shift, c.to_lowercase().to_string()),
                c => with(shift && !c.is_alphabetic() && held(ALONE), c.to_string()),
            });
        }
        KeyCode::Tab => "tab".into(),
        KeyCode::BackTab => "backtab".into(),
        KeyCode::Esc => "esc".into(),
        KeyCode::Enter => "enter".into(),
        KeyCode::Backspace => "backspace".into(),
        KeyCode::Left => "left".into(),
        KeyCode::Right => "right".into(),
        KeyCode::Up => "up".into(),
        KeyCode::Down => "down".into(),
        KeyCode::Home => "home".into(),
        KeyCode::End => "end".into(),
        KeyCode::PageUp => "pageup".into(),
        KeyCode::PageDown => "pagedown".into(),
        KeyCode::Delete => "delete".into(),
        KeyCode::Insert => "insert".into(),
        KeyCode::F(n) => format!("f{n}"),
        _ => return None,
    };
    Some(with(held(KeyModifiers::SHIFT), base))
}

/// The caller's captions, and sound that is on this machine when the source is
/// not, or the other way round, or that needs limits of its own. The first of
/// each plays when nothing else was chosen.
fn extras(ctx: &mut Context, settings: &Settings) -> Vec<Extra> {
    let far = ctx.sources.iter().any(|s| opening::network(s));
    // Sound that waits for its sender would take a film's own parts from it.
    // What comes over the network with it could have such parts as well.
    let given = |option: &str| {
        let own = ctx.options.iter().rev().find(|(k, _)| k == option).map(|(_, v)| v);
        own.or_else(|| settings.engine.options.get(option)).map(String::as_str)
    };
    let transport = given("rtsp-transport");
    let late = ctx.audio_files.iter().any(|s| opening::may_listen(s, transport));
    let free = |option: &str| given(option).is_none_or(|v| v == "auto");
    let (sound_free, captions_free) = (free("aid"), free("sid"));
    let own = |s: &mut String| opening::network(s) == far && !(far && late) && !opening::needs_own_limits(s);
    let apart: Vec<String> = ctx.audio_files.extract_if(.., |s| !own(s)).collect();
    let first = sound_free && ctx.audio_files.is_empty();
    let sound = apart.into_iter().enumerate().map(|(i, path)| Extra {
        name: crate::text::address_name(&path),
        add: vec![
            "audio-add".into(),
            path.clone(),
            if first && i == 0 { "select" } else { "auto" }.into(),
        ],
        path,
    });
    let primary = captions_free;
    let command = |(i, s): (usize, &crate::session::SubFile)| {
        let mode = if primary && i == 0 { "select" } else { "auto" };
        let mut add = vec!["sub-add".to_string(), s.path.clone(), mode.into()];
        let title = if s.title.is_empty() { &s.lang } else { &s.title };
        if !title.is_empty() {
            add.extend([title.clone(), s.lang.clone()]);
        }
        Extra {
            name: captions_name(s),
            path: s.path.clone(),
            add,
        }
    };
    sound.chain(ctx.sub_files.iter().enumerate().map(command)).collect()
}

fn captions_name(captions: &crate::session::SubFile) -> String {
    let names = [&captions.title, &captions.lang];
    match names.into_iter().find(|name| !name.is_empty()) {
        Some(name) => crate::text::clean(name),
        None => crate::text::address_name(&captions.path),
    }
}

fn theme_override(name: &str) -> String {
    format!("theme.name={}", toml::Value::String(name.into()))
}

fn list_themes() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(config::config_dir().join("themes"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".toml").map(str::to_string))
        .collect();
    names.retain(|n| !n.starts_with('.') && !n.is_empty() && *n == crate::text::clean(n));
    names.extend(config::THEMES.keys().cloned());
    names.sort();
    names.dedup();
    names
}

/// Words that mark a chapter as a skippable part.
fn skip_kind(title: &str) -> Option<&'static str> {
    let title = title.to_lowercase();
    let words: Vec<&str> = title
        .split(|c: char| !c.is_alphanumeric() && !matches!(c, '\'' | '’'))
        // `OP2` is one as well.
        .map(|word| word.trim_end_matches(|c: char| c.is_ascii_digit()))
        .filter(|word| !word.is_empty())
        .collect();
    let has = |names: &[&str]| {
        names.iter().any(|name| {
            let name: Vec<&str> = name.split(' ').collect();
            words.windows(name.len()).any(|part| part == name)
        })
    };
    if has(&["opening", "op", "intro", "openingsong"]) {
        Some("opening")
    } else if has(&["ending", "ed", "credits", "outro"]) {
        Some("ending")
    } else if has(&["recap"]) {
        Some("recap")
    } else if has(&["preview", "next episode"]) {
        Some("preview")
    } else {
        None
    }
}

fn skip_label(kind: &str, label: &str) -> String {
    let label = crate::text::clean(label);
    let label = label.trim();
    if label.is_empty() || label.eq_ignore_ascii_case(kind) {
        format!("Skip {}", crate::text::clean(kind))
    } else if label
        .split_whitespace()
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("skip"))
    {
        label.to_owned()
    } else {
        format!("Skip {label}")
    }
}

impl App {
    #[allow(clippy::too_many_arguments)]
    fn new(
        settings: Settings,
        ctx: Context,
        engine: Arc<crate::mpv::Mpv>,
        renderer_stats: Arc<render::Stats>,
        size: term::Size,
        no_color: bool,
        screen: kitty::Answers,
    ) -> Self {
        let full = settings.ui.full_terminal;
        let caption_scale = settings.subtitles.scale;
        let on_gpu = renderer_stats.gpu.load(Ordering::SeqCst);
        let skipped = vec![false; ctx.skips.len()];
        App {
            file_settings: settings.clone(),
            started: Instant::now(),
            unconfirmed: Vec::new(),
            captions_asked: Vec::new(),
            saving: Vec::new(),
            saving_said: None,
            saving_next: false,
            leaving: None,
            likely: RefCell::default(),
            hurried: false,
            held: None,
            pausing: None,
            replaying: None,
            saver: None,
            settings,
            config_file: None,
            profile_arg: None,
            overrides: Vec::new(),
            launch_overrides: Vec::new(),
            theme_in_file: None,
            media: Media {
                volume: 100.0,
                speed: 1.0,
                ..Media::default()
            },
            ui: Ui {
                size,
                prompt: None,
                before_paste: None,
                searching: false,
                last_command: None,
                history: Default::default(),
                prompt_target: None,
                menus: Vec::new(),
                reveal_until: Some(Instant::now() + Duration::from_secs(3)),
                waiting: true,
                hover: None,
                scrub: None,
                asked: BTreeMap::new(),
                earlier_delays: Vec::new(),
                kept_filter: None,
                pending_seek: None,
                subtitle_position: 100,
                caption_scale,
                message: None,
                full_terminal: full,
                layout: Layout::default(),
                wave: Default::default(),
                wave_shown: None,
                precision: None,
                clip: None,
                thumb_shown: None,
                thumb_asked: None,
                no_color,
                screen,
                themes: list_themes(),
                last_click: None,
            },
            ctx,
            skipped,
            offered: None,
            auto_skip_seek: None,
            renderer_stats,
            pictures: 0,
            inspector: Default::default(),
            end: None,
            last_progress: None,
            last_error: None,
            torn: None,
            refused: None,
            engine,
            next_request: 1,
            quality_pick: None,
            episode_pick: None,
            nav: Default::default(),
            previews: Previews {
                worker: None,
                fine: None,
                leaving: Vec::new(),
                source: String::new(),
                options: Vec::new(),
                tx: mpsc::channel().0,
            },
            reported_failure: None,
            rules: Rules::default(),
            last: Arc::default(),
            on_gpu,
            between_renderers: false,
            aside: None,
            dialogue: None,
        }
    }

    // ---- derived state -------------------------------------------------

    /// The time to show: a pending seek or scrub target, else mpv's clock.
    pub fn shown_time(&self) -> Option<f64> {
        self.ui
            .scrub
            .map(|s| s.target)
            .or(self.ui.pending_seek.map(|s| s.target))
            .or(self.media.time)
    }

    pub fn controls_visible(&self, now: Instant) -> bool {
        let layered = self.ui.precision.is_some()
            || self.nav.prefix.is_some()
            || self.ui.prompt.is_some()
            || !self.ui.menus.is_empty()
            || self.ui.scrub.is_some();
        match self.settings.ui.controls {
            Controls::Always => true,
            Controls::Hidden => layered,
            Controls::OnInput => {
                layered || self.media.paused || self.ui.waiting || self.ui.reveal_until.is_some_and(|t| now < t)
            }
        }
    }

    /// All skip ranges: from the caller, then from chapter titles.
    pub fn skip_ranges(&self) -> Vec<Skip> {
        let mut out = self.ctx.skips.clone();
        if out.is_empty() {
            let chapters = self.chapters();
            for (i, c) in chapters.iter().enumerate() {
                let Some(kind) = skip_kind(&c.title) else { continue };
                let end = chapters.get(i + 1).map(|n| n.time).or(self.media.duration);
                if let Some(end) = end.filter(|e| *e > c.time) {
                    out.push(Skip {
                        kind: kind.into(),
                        start: c.time,
                        end,
                        label: String::new(),
                    });
                }
            }
        }
        out
    }

    pub fn chapters(&self) -> Vec<Chapter> {
        if self.media.chapters.is_empty() {
            self.ctx.chapter_marks.clone()
        } else {
            self.media.chapters.clone()
        }
    }

    pub fn active_skip(&self) -> Option<ActiveSkip> {
        let t = self.media.time?;
        self.skip_ranges()
            .iter()
            .enumerate()
            .find(|(_, s)| t >= s.start && t < s.end - 0.5)
            .map(|(index, s)| ActiveSkip {
                index,
                label: skip_label(&s.kind, &s.label),
                end: s.end,
            })
    }

    pub fn current_chapter_title(&self, at: f64) -> Option<String> {
        let chapters = self.chapters();
        chapters
            .iter()
            .rev()
            .find(|c| c.time <= at)
            .map(|c| crate::text::clean(&c.title))
            .filter(|t| !t.is_empty())
    }

    pub fn display_title(&self) -> String {
        self.ctx.title.clone().unwrap_or_else(|| self.media.title.clone())
    }

    pub fn has_previous(&self) -> bool {
        if self.ctx.is_session() {
            self.ctx.has_previous
        } else {
            self.media.playlist_pos.is_some_and(|p| p > 0)
        }
    }

    pub fn has_next(&self) -> bool {
        if self.ctx.is_session() {
            self.ctx.has_next
        } else {
            self.media
                .playlist_pos
                .is_some_and(|p| p + 1 < self.media.playlist_count)
        }
    }

    /// Where the film stands. A clip that plays on the way does not count.
    fn place(&self) -> Option<f64> {
        let before = self.ui.clip.as_ref().map(|clip| &clip.before);
        before.filter(|b| b.moved).map(|b| b.time).or(self.media.time)
    }

    fn outcome(&self) -> Outcome {
        let (reason, error) = self.end.clone().unwrap_or((EndKind::Cancelled, None));
        Outcome {
            contract: crate::session::CONTRACT,
            reason,
            position: self.place(),
            duration: self.media.duration,
            sub_delay: self.subtitle_delay(),
            quality: self.quality_pick.clone(),
            episode: self.episode_pick.clone(),
            marks: self.nav.changed.clone(),
            error: error
                .or_else(|| self.last_error.clone())
                .map(|e| crate::text::redact(&e)),
        }
    }

    // ---- the loop ------------------------------------------------------

    fn event_loop(&mut self, io: &mut Io<'_>) -> anyhow::Result<()> {
        self.refresh_layout(io);
        let mut schedule = crate::schedule::Schedule::new(Instant::now());
        let mut pace = Duration::from_millis(30);
        loop {
            // The first picture takes the screen from the shell. When that is
            // slow or there is none to come, the controls do.
            let tracks = &self.media.tracks;
            let sound_only = !tracks.is_empty() && tracks.iter().all(|t| t.kind != TrackKind::Video);
            if !io.session.taken() && (sound_only || self.started.elapsed() >= PATIENCE) {
                let _ = io.writer.sender().send(Out::Show);
            }
            let wait = schedule.wait(
                Instant::now(),
                self.media.paused,
                self.ui.reveal_until,
                self.ui.message.as_ref().map(|m| m.until),
            );
            match io.rx.recv_timeout(wait) {
                Ok(ev) => schedule.dirty |= self.handle(ev, io),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.end
                        .get_or_insert((EndKind::Error, Some("the engine stopped".into())));
                }
            }
            // Drain what else is waiting so stale samples and mouse moves
            // cost one redraw, not one each.
            while let Ok(ev) = io.rx.try_recv() {
                schedule.dirty |= self.handle(ev, io);
            }
            if io.signals.end.swap(false, Ordering::SeqCst) {
                self.end.get_or_insert((EndKind::Cancelled, None));
                self.hurried = true;
            }
            if let Some((how, _)) = &self.end {
                let cut = matches!(how, EndKind::Error | EndKind::Cancelled);
                if cut || self.hurried || self.saving.is_empty() {
                    break;
                }
                self.wait_for_files();
            }
            io.asked.seen();
            schedule.dirty |= self.tick();
            if self.ui.menus.last().is_some_and(|m| m.kind == MenuKind::Stats) {
                schedule.dirty |= self.inspector.refresh(
                    &self.engine,
                    &self.renderer_stats,
                    io.writer,
                    self.ui.screen.transport,
                    self.ctx.stream_bps,
                );
            } else {
                self.inspector.hide();
            }
            if schedule.draw_due(Instant::now(), pace) {
                let moving = self.draw(io)?;
                schedule.dirty |= moving;
                // Smooth where drawing costs nothing, and not at the expense
                // of the picture on a link.
                let steps = moving && self.ui.screen.transport == kitty::Transport::SharedMemory;
                pace = Duration::from_millis(if steps { 16 } else { 30 });
            }
        }
        Ok(())
    }

    fn tick(&mut self) -> bool {
        let now = Instant::now();
        let mut dirty = self.check_saved();
        let mut ended = false;
        while let Some(i) = self.saving.iter().position(Saving::done) {
            ended = true;
            let picture = self.saving.remove(i);
            let name = picture.name.clone();
            match picture.end() {
                Ok(size) => {
                    self.say(Tone::Info, format!("Saved {name}  {:.1} MB", size as f64 / 1e6));
                    // Whoever waited for it may be looking at the film.
                    if let Some(m) = &mut self.ui.message {
                        m.until = now + Duration::from_secs(ERROR_SECS);
                    }
                }
                Err(e) => self.say(Tone::Error, format!("Not saved: {name}: {e}")),
            }
            dirty = true;
        }
        // The file that was not there may be now.
        if ended {
            *self.likely.borrow_mut() = None;
        }
        // The rest of them are still to come.
        if ended && !self.saving.is_empty() {
            self.saving_next = true;
        }
        if self.saving_next && (self.leaving.is_some() || self.ui.message.is_none()) {
            self.saving_next = false;
            if !self.saving.is_empty() {
                self.say_saving();
                dirty = true;
            }
        }
        dirty |= self.follow_saving();
        let long = Duration::from_secs(1);
        let still = self.media.seeking.is_none();
        // Of two seeks that mpv made one of, the second hears of no landing.
        if still {
            dirty |= PendingSeek::give_up(&mut self.ui.pending_seek, long);
        }
        if self
            .replaying
            .take_if(|(asked, _)| still && asked.elapsed() > long)
            .is_some()
        {
            self.say(Tone::Info, UNREAD);
            dirty = true;
        }
        if self.dialogue.as_ref().is_some_and(|job| job.ready())
            && let Some(mut job) = self.dialogue.take()
        {
            if !matches!(job.then, Then::Clip(_)) {
                self.ui.message = None;
            }
            if Source::of(&self.engine, job.then.slot()).as_ref() == Some(&job.source) {
                match job.read(&self.engine) {
                    Ok(transcript) => {
                        self.nav.track = Some(job.source.clone());
                        self.nav.transcript = transcript;
                        match &job.then {
                            Then::Browse(query) => self.filter_dialogue(query, true),
                            Then::Find(query) => self.filter_dialogue(query, false),
                            Then::Replay { slot, lines, now } => {
                                self.nav.filter(&self.nav.query.clone());
                                self.replay_from(*slot, *lines, *now);
                            }
                            Then::Clip(_) => {
                                self.nav.filter(&self.nav.query.clone());
                                self.clip_reads();
                            }
                        }
                    }
                    Err(_) if matches!(job.then, Then::Clip(_)) => {}
                    Err(e) => self.say(Tone::Error, e),
                }
            }
            dirty = true;
        }
        if let Some(m) = &self.ui.message
            && now >= m.until
        {
            self.ui.message = None;
            dirty = true;
        }
        if let Some(t) = self.ui.reveal_until
            && now >= t
        {
            self.ui.reveal_until = None;
            dirty = true;
        }
        let pictures = self.renderer_stats.news.load(Ordering::SeqCst);
        if std::mem::replace(&mut self.pictures, pictures) != pictures {
            self.media.landed(now);
        }
        let waiting = self.media.waiting(now);
        dirty |= std::mem::replace(&mut self.ui.waiting, waiting) != waiting;
        if self.on_gpu && self.renderer_stats.gpu_failed.load(Ordering::SeqCst) {
            self.on_gpu = false;
            self.between_renderers = true;
            self.leave_renderer();
            self.renderer_stats.released.store(true, Ordering::SeqCst);
        }
        // A picture that nobody draws is not waited for.
        let late = |held: &Held| held.loaded.is_some_and(|t| t.elapsed() >= PATIENCE);
        if self.held.as_ref().is_some_and(late) && !self.renderer_stats.drawing.load(Ordering::SeqCst) {
            self.let_go();
        }
        if self.between_renderers && !self.renderer_stats.gpu.load(Ordering::SeqCst) {
            self.between_renderers = false;
            self.show_in_software();
        }
        let failure = self
            .renderer_stats
            .failure
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if failure != self.reported_failure {
            if let Some(f) = &failure {
                let msg = format!("The picture stopped ({f}). Press q to quit; audio keeps playing.");
                self.ui.message = Some(Message {
                    text: msg,
                    short: None,
                    tone: Tone::Error,
                    until: now + Duration::from_secs(3600),
                });
                dirty = true;
            }
            self.reported_failure = failure;
        }
        // Automatic skips happen once per range and per session.
        let part = self.active_skip().filter(|_| self.ui.clip.is_none());
        let entered = std::mem::replace(&mut self.offered, part.as_ref().map(|p| p.index));
        if let Some(active) = part {
            let ranges = self.skip_ranges();
            let kind = ranges.get(active.index).map(|s| s.kind.clone()).unwrap_or_default();
            let wanted = self.auto_skips(&kind);
            if self.skipped.len() < ranges.len() {
                self.skipped.resize(ranges.len(), false);
            }
            if entered != Some(active.index) && (!wanted || self.skipped[active.index]) {
                // Without controls it is a message, and waits for the one there is.
                if self.settings.ui.controls == Controls::Hidden && self.ui.message.is_some() {
                    self.offered = entered;
                } else {
                    dirty |= self.offer_skip();
                }
            }
            // A stream that cannot seek is left alone; the range stays open in case it can later.
            if wanted
                && !self.skipped[active.index]
                && !self.media.paused
                && self.ui.scrub.is_none()
                && self.ui.pending_seek.is_none()
                && self.media.seeking.is_none()
                && self.media.can_seek()
                // mpv may not have told of a pause yet.
                && !self.paused()
                && let Some(id) = self.move_to(active.end, Motion::Automatic, None)
            {
                // Taken once whatever the answer; it is announced when mpv confirms the seek.
                self.skipped[active.index] = true;
                self.auto_skip_seek = Some((id, kind));
            }
        }
        if self
            .last_progress
            .is_none_or(|t| now.duration_since(t) >= Duration::from_secs(1))
        {
            self.last_progress = Some(now);
            self.send_progress();
            if let (Some(store), Some(length)) = (&mut self.ctx.store, self.media.duration) {
                store.lasts(length);
            }
            let last = Last {
                outcome: self.outcome(),
                store: self.ctx.store.clone().map(|store| (store, self.nav.marks.clone())),
                news: Vec::new(),
                unsaved: self.saving.iter().map(|p| p.whole.clone()).collect(),
                parts: self.saving.iter().map(|p| p.part.clone()).collect(),
            };
            *self.last.lock().unwrap_or_else(|e| e.into_inner()) = last;
        }
        dirty
    }

    /// Take mpv off a renderer that is about to go.
    fn leave_renderer(&mut self) {
        // With another output mpv seeks to where the film is. In a live
        // stream it cannot, and the sound would wait with the picture for the
        // next key frame. Sound that is running carries the item without it.
        if !self.can_go_back() && self.engine.property("audio-pts").is_some() {
            let track = self.engine.property("current-tracks/video/id");
            self.aside = track.map(|track| (track, playlist::playing(&self.engine)));
        }
        if self.aside.is_some() {
            self.set_now("file-local-options/vid", "no");
        }
        // mpv drops the picture of an item that loses its renderer, and with
        // it a film without sound. This output needs none.
        self.set_now("vo", "null");
    }

    /// Whether mpv can seek to where the film is: in the file, or in what it
    /// keeps of a stream. Whoever takes the picture away loses the latter.
    fn can_go_back(&self) -> bool {
        if self.engine.property("seekable").as_deref() == Some("yes") {
            return true;
        }
        let read = |name| serde_json::from_str::<serde_json::Value>(&self.engine.property(name)?).ok();
        let now = read("time-pos").and_then(|t| t.as_f64());
        let kept = read("demuxer-cache-state");
        let Some((now, kept)) = now.zip(kept) else {
            return false;
        };
        let ranges = kept["seekable-ranges"].as_array();
        let holds = |r: &serde_json::Value| {
            let edge = |name: &str| r[name].as_f64();
            // It plays on until both changes are made.
            edge("start") <= Some(now) && edge("end") >= Some(now + 1.0)
        };
        ranges.is_some_and(|ranges| ranges.iter().any(holds))
    }

    /// Bring the picture to the renderer that took over.
    fn show_in_software(&mut self) {
        // The next item may have come since, with a track of its own.
        let open = playlist::playing(&self.engine);
        let aside = self.aside.take().filter(|(_, item)| *item == open);
        let aside = aside.map(|(track, _)| track);
        crate::engine::turn_for_software(&self.engine, aside.as_deref());
        self.set_now("vo", "libmpv");
        if let Some(track) = aside {
            self.set_now("file-local-options/vid", &track);
        }
    }

    /// Set a property and wait until mpv has it.
    fn set_now(&self, name: &str, value: &str) {
        match self.engine.command(&["set", name, value]) {
            Ok(()) => crate::text::trace(&format!("set {name} {value}")),
            Err(e) => crate::text::trace(&format!("cannot set {name}: {e}")),
        }
    }

    fn send_progress(&mut self) {
        if let Some(pos) = self.place() {
            let ev = serde_json::json!({
                "event": "progress",
                "position": pos,
                "duration": self.media.duration,
                "paused": self.media.paused,
                "sub_delay": self.subtitle_delay(),
            });
            self.ctx.events.send(&ev);
        }
    }

    fn say(&mut self, tone: Tone, text: impl Into<String>) {
        let text = crate::text::safe(&text.into());
        crate::text::trace(&format!("say {text}"));
        let secs = if tone == Tone::Error { ERROR_SECS } else { 2 };
        self.ui.message = Some(Message {
            text,
            short: None,
            tone,
            until: Instant::now() + Duration::from_secs(secs),
        });
    }

    /// Until something else is said.
    fn say_on(&mut self, text: String) {
        self.say(Tone::Info, text);
        if let Some(m) = &mut self.ui.message {
            m.until += Duration::from_secs(3600);
        }
    }

    /// Where a part begins that can be skipped, the controls come up with
    /// the key for it. Without one a message has the words.
    fn offer_skip(&mut self) -> bool {
        let Some([offer, _]) = ui::skip_offer(self) else {
            return false;
        };
        self.reveal();
        if self.settings.ui.controls == Controls::Hidden {
            self.say(Tone::Info, offer);
        }
        true
    }

    fn reveal(&mut self) {
        let secs = self.settings.ui.hide_after;
        let shown = Duration::try_from_secs_f64(secs).unwrap_or(Duration::MAX);
        // Too long to add up means until something hides them.
        let day = Duration::from_secs(24 * 3600);
        self.ui.reveal_until = Some(Instant::now() + shown.min(day));
    }

    fn handle(&mut self, ev: AppEvent, io: &mut Io<'_>) -> bool {
        match ev {
            AppEvent::Input(TermEvent::Key(k)) if k.kind != KeyEventKind::Release => {
                self.on_key(k, io);
                true
            }
            AppEvent::Input(TermEvent::Key(_)) => false,
            AppEvent::Input(TermEvent::Mouse(m)) => self.on_mouse(m, io),
            AppEvent::Input(TermEvent::Paste(text)) => {
                // Pasted text only ever edits; it never triggers bindings.
                let Some(ed) = self.ui.prompt.as_mut() else {
                    return false;
                };
                // A paste can come in parts, and be too long in the end.
                self.ui.before_paste.get_or_insert_with(|| ed.clone());
                ed.insert(&text);
                self.follow_filter();
                true
            }
            AppEvent::Pasted => {
                self.ui.before_paste = None;
                false
            }
            AppEvent::TooLong => {
                if self.ui.prompt.is_none() {
                    return false;
                }
                if let Some(before) = self.ui.before_paste.take() {
                    self.ui.prompt = Some(before);
                    self.follow_filter();
                }
                self.say(Tone::Error, "The paste is over 1 MiB and was left out");
                true
            }
            AppEvent::Resized => {
                self.refresh_layout(io);
                true
            }
            AppEvent::Input(_) => false,
            AppEvent::InputClosed => {
                self.end
                    .get_or_insert((EndKind::Cancelled, Some("the terminal went away".into())));
                true
            }
            AppEvent::Engine(e) => self.on_engine(e, io),
            AppEvent::Thumb(t) if matches!(t.ask.what, What::End(_) | What::Strip(_)) => {
                t.source == self.media.path && self.clip_picture(t)
            }
            AppEvent::Thumb(t) => {
                self.show_thumb(t, io);
                self.ui.layout.cursor.is_some()
            }
            AppEvent::Drawn => {
                self.let_go();
                false
            }
            AppEvent::DialogueRead | AppEvent::NotSaved | AppEvent::Saved => false,
        }
    }

    fn on_engine(&mut self, e: EngineEvent, io: &mut Io<'_>) -> bool {
        match e {
            EngineEvent::Prop(p) => {
                let relayout = matches!(p, Prop::Width(_) | Prop::Height(_) | Prop::Turned(_));
                let m = &mut self.media;
                match p {
                    // It only waits for its first picture.
                    Prop::Pause(_) if self.held.is_some() => return false,
                    Prop::Pause(v) => {
                        let changed = m.paused != v;
                        m.paused = v;
                        if changed {
                            self.send_progress();
                        }
                    }
                    Prop::Time(v) => {
                        v.inspect(|t| self.nav.plays(*t));
                        if v == m.time {
                            return false;
                        }
                        let old = m.time.map(|t| t.floor());
                        m.time = v;
                        // Redraw when the visible second changes. A clip that
                        // plays shows thousandths.
                        let fine = self.ui.clip.as_ref().is_some_and(|clip| clip.playing);
                        if old == v.map(|t| t.floor()) && self.ui.prompt.is_none() && !fine {
                            return false;
                        }
                    }
                    Prop::Duration(v) => m.duration = v,
                    Prop::Seeking(v) => m.seeking = v.then(|| m.seeking.unwrap_or_else(Instant::now)),
                    Prop::Buffering(v) => m.buffering = v,
                    Prop::Seekable(v) => m.seekable = v,
                    Prop::Volume(v) => m.volume = v,
                    Prop::Mute(v) => m.mute = v,
                    Prop::Speed(v) => m.speed = v,
                    Prop::SubDelay(v) => m.sub_delay = v,
                    Prop::AudioDelay(_) => {}
                    Prop::Chapter(v) => m.chapter = v,
                    Prop::Chapters(v) => m.chapters = v,
                    Prop::Tracks(v) => m.tracks = v,
                    Prop::Title(v) => m.title = v,
                    Prop::Cached(v) => m.cached = v,
                    Prop::Width(v) => m.width = v,
                    Prop::Height(v) => m.height = v,
                    Prop::Turned(v) => m.turned = v,
                    Prop::Idle(v) => {
                        m.idle = v;
                        // Idle after something played: the playlist is done.
                        if v && m.loaded {
                            self.end.get_or_insert((EndKind::Eof, None));
                        }
                    }
                    Prop::PlaylistPos(v) => m.playlist_pos = v,
                    Prop::PlaylistCount(v) => m.playlist_count = v,
                    Prop::Path(v) => {
                        if m.path != v {
                            self.previews.close();
                        }
                        m.path = v;
                        self.ui.thumb_asked = None;
                    }
                }
                if relayout {
                    self.refresh_layout(io);
                    // Width, height and turn arrive one by one, and a film may
                    // change its shape while a preview of it is on the screen.
                    if let Some((time, _)) = self.ui.thumb_asked {
                        self.ask_preview(time);
                    }
                }
                true
            }
            // Opening at the saved position, where a seek after loading would show
            // the beginning first and let an early key act on the wrong time.
            EngineEvent::Opening(hook, unopened) => {
                let fixed = self.ctx.start.is_some() || self.settings.engine.options.contains_key("start");
                let saved = || {
                    let store = self.ctx.store.as_ref().filter(|_| !fixed)?;
                    store.position(&self.engine.property("path")?)
                };
                if let Some(at) = saved() {
                    crate::text::trace(&format!("resume at {at:.3}"));
                    let _ = self
                        .engine
                        .command(&["set", "file-local-options/start", &format!("{at:.3}")]);
                }
                if !self.on_gpu {
                    crate::engine::turn_for_software(&self.engine, None);
                }
                self.engine.continue_hook(hook);
                for name in unopened {
                    self.captions_failed(name);
                }
                false
            }
            EngineEvent::Refused(name) => {
                self.refused = Some(format!("{name} is not a media file"));
                false
            }
            EngineEvent::Starting => {
                self.torn = None;
                self.aside = None;
                self.media.opening = Some(Instant::now());
                self.replaying = None;
                true
            }
            EngineEvent::FileLoaded => {
                crate::text::trace("file loaded");
                self.hold_only_a_film();
                self.media.opening = None;
                self.reset_for_item(io);
                let read = |name: &str| self.engine.property(name);
                // The cover beside a film is nothing to come back to.
                let still = read("current-tracks/video/image").is_some_and(|image| image == "yes")
                    && read("current-tracks/audio/id").is_none();
                if let Some(store) = self.ctx.store.as_mut().filter(|_| !still) {
                    let path = read("path").unwrap_or_default();
                    let index = read("playlist-playing-pos").unwrap_or_default();
                    let film = Film {
                        title: media_name(&read("media-title").unwrap_or_default(), &path),
                        duration: read("duration").and_then(|d| d.parse().ok()).filter(lasting),
                        typed: self.rules.origin(&self.engine, &index, &path) == Origin::Typed,
                        path,
                    };
                    match store.open(film) {
                        Ok(saved) => {
                            self.nav.marks = saved.marks;
                        }
                        Err(_) => self.say(Tone::Error, "Cannot read local history"),
                    }
                }
                self.media.loaded = true;
                if let Some(item) = playlist::playing(&self.engine) {
                    self.media.failed.remove(&item);
                }
                // Their change events are still on the way, and a key may not be.
                self.media.seekable = self.engine.property("seekable").as_deref() == Some("yes");
                self.media.frame = self
                    .engine
                    .property("container-fps")
                    .and_then(|v| v.parse::<f64>().ok())
                    .filter(|v| v.is_finite() && *v > 0.)
                    .map(f64::recip)
                    // Cover art plays at one frame a second or less.
                    .filter(|frame| *frame <= 0.25);
                // No event tells that the length of the film before is gone.
                let length = self.engine.property("duration").and_then(|d| d.parse().ok());
                self.media.duration = length.filter(lasting);
                // The film does not wait for a server that keeps them.
                let extras = self.rules.extras.clone();
                for c in extras.into_iter().filter(|c| opening::network(&c.path)) {
                    let args: Vec<&str> = c.add.iter().map(String::as_str).collect();
                    if let Some(id) = self.send_cmd(&args) {
                        self.captions_asked.push((id, c.name));
                    }
                }
                true
            }
            EngineEvent::Restarted => {
                self.media.landed(Instant::now());
                PendingSeek::restarted(&mut self.ui.pending_seek);
                let now = self.engine.property("time-pos").and_then(|t| t.parse().ok());
                if let Some(t) = now {
                    self.nav.lands(t);
                }
                // mpv stays in place when it knows of no line further back.
                if let Some((_, from)) = self.replaying.take() {
                    match now.filter(|t| *t < from - 0.1) {
                        Some(t) => self.play_again(t),
                        None => self.say(Tone::Info, UNREAD),
                    }
                }
                true
            }
            EngineEvent::EndFile(reason, item) => {
                let place = self.place();
                self.drop_clip(io);
                // To mpv a stream that breaks off has come to its end.
                let left = self.media.duration.zip(self.media.time).map(|(end, now)| end - now);
                let early = matches!(reason, EndReason::Eof) && left.is_some_and(|left| left > EARLY);
                let reason = match self.torn.take().filter(|_| early) {
                    Some(why) => EndReason::Error(why),
                    None => reason,
                };
                if let Some(store) = &mut self.ctx.store {
                    let left = match reason {
                        EndReason::Eof => Left::Seen,
                        _ => Left::At(place),
                    };
                    if store.finish(left, &self.nav.marks, &self.nav.changed).is_err() {
                        self.say(Tone::Error, "Cannot save local history");
                    }
                    self.media.time = None;
                }
                match reason {
                    EndReason::Error(e) | EndReason::NotOpened(e) => {
                        let refused = self.refused.take();
                        let why = refused.as_ref().map_or(e.as_str(), |_| "not a media file");
                        self.media.failed.insert(item, why.into());
                        // Among others the item needs its name: the next one is on the screen by now.
                        let items = playlist::read(&self.engine).unwrap_or_default();
                        let label = items.iter().find(|i| i.id == item).filter(|_| items.len() > 1);
                        let msg = match (refused, label) {
                            (Some(refused), _) => refused,
                            (_, Some(Item { label, .. })) => format!("{label} did not play: {e}"),
                            _ => format!("Playback failed: {e}"),
                        };
                        self.last_error = Some(msg.clone());
                        self.say(Tone::Error, msg.clone());
                        // The playlist has the reason.
                        if let (Some(m), Some(item)) = (&mut self.ui.message, label) {
                            m.short = Some(format!("{} did not play", item.label));
                        }
                        if self.ctx.is_session() || !self.has_next() {
                            self.end.get_or_insert((EndKind::Error, Some(msg)));
                        }
                    }
                    EndReason::Eof if self.ctx.is_session() => {
                        self.end.get_or_insert((EndKind::Eof, None));
                    }
                    EndReason::Eof | EndReason::Stop | EndReason::Quit | EndReason::Redirect => {}
                }
                true
            }
            EngineEvent::Reply { id, error } => {
                self.confirm(id, error.is_none());
                PendingSeek::reply(&mut self.ui.pending_seek, id, error.is_none());
                self.pausing.take_if(|(last, _)| *last == id);
                let skip = self
                    .auto_skip_seek
                    .take_if(|(want, _)| *want == id)
                    .map(|(_, kind)| kind);
                let asked = self.captions_asked.iter().position(|(want, _)| *want == id);
                let captions = asked.map(|i| self.captions_asked.swap_remove(i).1);
                match (error, skip) {
                    (Some(_), _) if captions.is_some() => {
                        self.captions_failed(captions.unwrap_or_default());
                    }
                    (Some(e), Some(kind)) => {
                        self.say(Tone::Error, format!("Could not skip {kind}: {e}"));
                    }
                    (Some(e), None) => {
                        self.say(Tone::Error, e);
                    }
                    (None, Some(kind)) => self.say(Tone::Info, format!("Skipped {kind}")),
                    (None, None) => return false,
                }
                true
            }
            EngineEvent::Log(line) => {
                // A live stream says so when its renderer changes, and goes on.
                let refused_seek = ["Cannot seek in this stream", "--force-seekable"];
                let failed = ["] error: ", "] fatal: "].iter().any(|level| line.contains(level));
                if failed && !refused_seek.iter().any(|s| line.contains(s)) {
                    self.last_error = Some(crate::text::redact(&line));
                }
                let broken = |from: &str| line.strip_prefix(from).filter(|_| opening::network(&self.media.path));
                if let Some(why) = broken("[curl] error: ").or_else(|| broken("[ffmpeg] error: ")) {
                    self.torn = Some(crate::text::redact(why));
                }
                false
            }
            // The player's own endings are set before mpv shuts down; one it was
            // not asked for is a failure, not a viewer's cancel.
            EngineEvent::Shutdown => {
                self.end
                    .get_or_insert((EndKind::Error, Some("the engine stopped".into())));
                true
            }
        }
    }

    /// Nothing that belongs to one film goes on to the next.
    fn reset_for_item(&mut self, io: &mut Io<'_>) {
        if self.dialogue.take().is_some() {
            self.ui.message = None;
        }
        // The line at the bottom narrows the list, and goes with it.
        if self.ui.searching && self.browsing() {
            self.ui.prompt = None;
        }
        self.ui.menus.retain(|m| m.kind != MenuKind::Dialogue);
        self.ui.kept_filter = None;
        self.ui.prompt_target = None;
        self.ui.before_paste = None;
        self.close_precision(io);
        self.drop_clip(io);
        self.nav = crate::navigation::Navigation {
            marks: self.ctx.marks.clone(),
            ..Default::default()
        };
        self.ui.pending_seek = None;
        self.ui.scrub = None;
        self.ui.earlier_delays.clear();
        // Tracks have other numbers now. What else was asked for goes on.
        self.ui
            .asked
            .retain(|name, _| !["aid", "sid", "secondary-sid"].contains(name));
        self.offered = None;
        self.replaying = None;
        self.auto_skip_seek = None;
        self.skipped.iter_mut().for_each(|s| *s = false);
        // A caller hears of all that went wrong with the one item it gave.
        self.last_error.take_if(|_| !self.ctx.is_session());
    }

    fn async_cmd(&mut self, args: &[&str]) {
        let pauses = match args {
            ["set", "pause", to] => Some(*to == "yes"),
            ["cycle", "pause"] => Some(!self.paused()),
            _ => None,
        };
        if let (Some(held), Some(paused)) = (&mut self.held, pauses) {
            crate::text::trace(&args.join(" "));
            held.paused = paused;
            self.media.paused = paused;
            return;
        }
        let id = self.send_cmd(args);
        self.pausing = id.zip(pauses).or(self.pausing);
    }

    /// A stream goes on without the player, and sound has no picture to wait for.
    fn hold_only_a_film(&mut self) {
        let read = |name: &str| self.engine.property(name);
        let local = read("path").is_some_and(|path| path != "-" && !path.contains("://"));
        let film = read("vid").is_some_and(|id| id != "no") && read("seekable").as_deref() == Some("yes");
        match &mut self.held {
            Some(held) if local && film => held.loaded = Some(Instant::now()),
            _ => self.let_go(),
        }
    }

    /// The first picture is there, or there is nothing to wait for.
    fn let_go(&mut self) {
        let Some(held) = &mut self.held else { return };
        if !held.paused {
            self.next_request += 1;
            if let Err(e) = self.engine.command_async(self.next_request, &["set", "pause", "no"]) {
                // `tick` comes back to it.
                crate::text::trace(&format!("not started yet: {}", e.message));
                held.loaded.get_or_insert_with(Instant::now);
                return;
            }
            self.pausing = Some((self.next_request, false));
        }
        self.held = None;
    }

    /// Whether the film stands still, or will once mpv has done what it was
    /// asked: a question to mpv overtakes the commands that wait.
    fn paused(&self) -> bool {
        match (&self.held, self.pausing) {
            (Some(held), _) => held.paused,
            (None, Some((_, paused))) => paused,
            (None, None) => self.engine.property("pause").as_deref() == Some("yes"),
        }
    }

    fn captions_failed(&mut self, name: String) {
        if !self.ctx.unopened.contains(&name) {
            self.ctx.unopened.push(name);
        }
        if let Some(names) = self.unused() {
            self.say(Tone::Error, names);
        }
    }

    /// What the caller sent and the player does not use.
    fn unused(&self) -> Option<String> {
        let list = |what: &str, names: &[String]| (!names.is_empty()).then(|| format!("{what}: {}", names.join(", ")));
        let lists = [
            list("Tracks not opened", &self.ctx.unopened),
            list("Left out from the caller", &self.ctx.ignored),
        ];
        let lists: Vec<String> = lists.into_iter().flatten().collect();
        (!lists.is_empty()).then(|| lists.join(". "))
    }

    /// Queue a command; its id, or `None` when mpv refused it at once.
    fn send_cmd(&mut self, args: &[&str]) -> Option<u64> {
        self.next_request += 1;
        crate::text::trace(&args.join(" "));
        match self.engine.command_async(self.next_request, args) {
            Ok(()) => Some(self.next_request),
            Err(e) => {
                self.say(Tone::Error, e.to_string());
                None
            }
        }
    }

    // ---- actions -------------------------------------------------------

    fn seek_to(&mut self, target: f64) -> Option<u64> {
        self.move_to(target, Motion::Jump, self.shown_time())
    }

    fn landing(&self, target: SeekTarget) -> f64 {
        let now = self.shown_time().unwrap_or(0.0);
        let end = self.media.duration.unwrap_or(f64::MAX);
        crate::timeline::resolve(target, now, end, self.media.frame.unwrap_or(0.05))
    }

    fn cannot_seek(&self) -> &'static str {
        if self.media.ready() {
            "This stream cannot seek"
        } else {
            "Waiting for media"
        }
    }

    fn move_to(&mut self, target: f64, motion: Motion, origin: Option<f64>) -> Option<u64> {
        if !self.media.can_seek() {
            self.say(Tone::Info, self.cannot_seek());
            return None;
        }
        let (t, mode) = if self.ui.precision.is_some() {
            (target, "absolute+exact")
        } else {
            (self.landing(SeekTarget::Absolute(target)), "absolute")
        };
        self.replaying = None;
        let id = self.send_cmd(&["seek", &format!("{t:.3}"), mode])?;
        if let Some(from) = origin {
            self.nav.jumps.record(motion, from, t);
        }
        self.ui.pending_seek = Some(PendingSeek::new(id, t));
        Some(id)
    }

    /// Whether ranges of this kind are skipped without asking.
    pub fn auto_skips(&self, kind: &str) -> bool {
        self.ctx.auto_skip.iter().any(|k| k == kind) || self.settings.playback.auto_skip.iter().any(|k| k == kind)
    }

    fn dialogue(&mut self, then: Then) {
        self.dialogue = None;
        if !self.media.ready() {
            self.say(Tone::Info, "Waiting for media");
            return;
        }
        let Some(source) = Source::of(&self.engine, then.slot()) else {
            let none = self.offered(Slot::Subtitles).next().is_none();
            let nothing = match self.chosen(Slot::Subtitles) {
                _ if none => "No subtitles",
                None => "No subtitles selected",
                Some(_) => "Dialogue reads only local files",
            };
            self.say(Tone::Info, nothing);
            return;
        };
        match then {
            _ if self.nav.track.as_ref() != Some(&source) => self.read_dialogue(source, then),
            Then::Browse(query) => self.filter_dialogue(&query, true),
            Then::Find(query) => self.filter_dialogue(&query, false),
            Then::Replay { slot, lines, now } => self.replay_from(slot, lines, now),
            Then::Clip(_) => {}
        }
    }

    fn read_dialogue(&mut self, source: Source, then: Then) {
        let tx = self.previews.tx.clone();
        let wake = move || drop(tx.send(AppEvent::DialogueRead));
        match crate::dialogue::Load::start(source, then, wake) {
            Ok(job) => {
                self.dialogue = Some(job);
                self.say_on("Reading dialogue…".into());
            }
            Err(e) => self.say(Tone::Error, e),
        }
    }

    fn filter_dialogue(&mut self, query: &str, browse: bool) {
        self.ui.menus.retain(|m| m.kind != MenuKind::Dialogue);
        self.nav.filter(query);
        if browse {
            self.open(MenuKind::Dialogue);
            self.focus_spoken();
        } else {
            self.jump_match(false);
        }
    }

    /// The playback time in the track's own clock.
    pub fn cue_time(&self) -> f64 {
        self.shown_time().unwrap_or_default() - self.subtitle_delay()
    }

    fn focus_spoken(&mut self) {
        let cursor = self.nav.nearest(self.cue_time());
        if let Some(menu) = self.ui.menus.last_mut() {
            menu.cursor = cursor;
            menu.shift = None;
        }
    }

    /// Whether the list still belongs to the track on screen.
    fn dialogue_is_current(&self) -> bool {
        self.has_read(Slot::Subtitles)
    }

    fn has_read(&self, slot: Slot) -> bool {
        self.nav.track.is_some() && Source::of(&self.engine, slot) == self.nav.track
    }

    fn jump_match(&mut self, backwards: bool) {
        if !self.dialogue_is_current() {
            self.say(Tone::Info, "Search this subtitle track with /");
            return;
        }
        let Some((i, t)) = self.nav.next(self.cue_time(), backwards) else {
            self.say(Tone::Info, format!("No lines match {}", self.nav.query));
            return;
        };
        if self.seek_to(t + self.subtitle_delay()).is_some() {
            self.say(
                Tone::Info,
                format!("/{}  {}/{}", self.nav.query, i + 1, self.nav.matches.len()),
            );
        }
    }

    /// `=` first shows the delay that would start the focused line at the
    /// playhead; pressed again it applies exactly that.
    fn sync_line(&mut self, entry: usize) {
        if !self.dialogue_is_current() {
            self.ui.menus.pop();
            self.say(Tone::Info, "Subtitle track changed");
            return;
        }
        let Some(delay) = self.shown_time().zip(self.nav.cue(entry)).map(|(now, c)| now - c.start) else {
            return;
        };
        let Some(menu) = self.ui.menus.last_mut() else { return };
        match menu.shift.take() {
            None => menu.shift = Some(delay),
            Some(offered) => {
                self.ui.menus.pop();
                self.set_sub_delay(offered);
            }
        }
    }

    fn loop_point(&mut self) {
        if !self.media.can_seek() {
            self.say(Tone::Info, "This stream cannot loop");
            return;
        }
        let Some(now) = self.ui.precision.map(|p| p.cursor).or(self.shown_time()) else {
            return;
        };
        if self.nav.loop_end.is_some() {
            self.set_prop("ab-loop-b", "no".into());
            self.set_prop("ab-loop-a", "no".into());
            self.nav.loop_end = None;
            self.nav.loop_start = None;
            self.say(Tone::Info, "Loop off");
        } else if let Some(a) = self.nav.loop_start {
            if now <= a {
                self.nav.loop_start = None;
                self.say(Tone::Info, "Loop cancelled · end must follow start");
                return;
            }
            self.set_prop("ab-loop-a", a.to_string());
            self.set_prop("ab-loop-b", now.to_string());
            self.nav.loop_end = Some(now);
            self.seek_to(a);
            self.say(
                Tone::Info,
                format!("Loop {} – {}", crate::text::clock(a), crate::text::clock(now)),
            );
        } else {
            self.nav.loop_start = Some(now);
            self.say(Tone::Info, format!("Loop start · {}", crate::text::clock(now)));
        }
    }

    fn seek_by(&mut self, delta: f64) {
        if self.shown_time().is_some() {
            self.seek_to(self.landing(SeekTarget::Relative(delta)));
        } else {
            self.say(Tone::Info, self.cannot_seek());
        }
    }

    fn set_prop(&mut self, name: &str, value: String) {
        self.async_cmd(&["set", name, &value]);
    }

    /// The track in a slot, or the one asked for that mpv has yet to confirm.
    fn chosen(&self, slot: Slot) -> Option<i64> {
        match self.asked(slot.property()) {
            Some(id) => Some(id as i64).filter(|id| *id != 0),
            None => self.media.track(slot).map(|t| t.id),
        }
    }

    /// Tracks a slot can take. mpv shows none in two slots.
    fn offered(&self, slot: Slot) -> impl Iterator<Item = &Track> {
        let first = (slot == Slot::Second).then(|| self.chosen(Slot::Subtitles)).flatten();
        let tracks = self.media.tracks.iter();
        tracks.filter(move |t| t.kind == slot.kind() && Some(t.id) != first)
    }

    fn cycle_track(&mut self, slot: Slot, forward: bool) {
        let second = self.chosen(Slot::Second);
        let taken = |t: &&Track| slot != Slot::Subtitles || Some(t.id) != second;
        let mut choices: Vec<_> = self.offered(slot).filter(taken).map(|t| Some(t.id)).collect();
        if choices.is_empty() {
            let nothing = match slot {
                Slot::Audio => "No audio tracks",
                Slot::Subtitles if second.is_none() => "No subtitles",
                Slot::Subtitles => "No other subtitles",
                Slot::Second => "No other subtitles",
            };
            self.say(Tone::Info, nothing);
            return;
        }
        // Subtitles pass through "off" after the last track.
        if slot != Slot::Audio {
            choices.push(None);
        }
        let now = self.chosen(slot);
        let next = match choices.iter().position(|c| *c == now) {
            Some(i) if forward => choices[(i + 1) % choices.len()],
            Some(i) => choices[(i + choices.len() - 1) % choices.len()],
            None => choices[0],
        };
        let label = self
            .media
            .tracks
            .iter()
            .find(|t| t.kind == slot.kind() && Some(t.id) == next);
        let label = label.map_or("off".into(), Track::label);
        self.set_track(slot, next);
        self.say(Tone::Info, format!("{} {label}", slot.name()));
    }

    /// The track a typed number or language means for a slot.
    fn find_track(&self, slot: Slot, pick: &TrackPick) -> Result<Option<&Track>, String> {
        // Of those that fit, one the slot can take, or else the one in the way.
        let named = |fits: &dyn Fn(&Track) -> bool| {
            let shown = || self.media.tracks.iter().find(|t| t.kind == slot.kind() && fits(t));
            self.offered(slot).find(|t| fits(t)).ok_or_else(shown)
        };
        let found = match pick {
            TrackPick::Next | TrackPick::Off => return Ok(None),
            TrackPick::Id(id) => named(&|t| t.id == *id),
            TrackPick::Lang(lang) => {
                let same = |t: &Track| language(&t.lang).eq_ignore_ascii_case(language(lang));
                named(&|t| same(t) || t.title.to_lowercase().contains(lang))
            }
        };
        if let Err(Some(shown)) = found {
            return Err(format!("{} is already shown", shown.label()));
        }
        found.ok().map(Some).ok_or_else(|| match pick {
            TrackPick::Lang(lang) => format!("no {lang} track"),
            TrackPick::Id(id) => format!("no track {id}"),
            TrackPick::Next | TrackPick::Off => String::new(),
        })
    }

    fn pick_track(&mut self, slot: Slot, pick: &TrackPick) -> Result<(), String> {
        if *pick == TrackPick::Next {
            self.cycle_track(slot, true);
            return Ok(());
        }
        let id = self.find_track(slot, pick)?.map(|t| t.id);
        self.set_track(slot, id);
        Ok(())
    }

    /// Hear the line on the screen again, or the one before when that has only
    /// begun. `lines` counts back from there.
    fn replay(&mut self, lines: usize) {
        if !self.media.can_seek() {
            self.say(Tone::Info, self.cannot_seek());
            return;
        }
        let slot = match (self.chosen(Slot::Subtitles), self.chosen(Slot::Second)) {
            (Some(_), _) => Slot::Subtitles,
            (None, Some(_)) => Slot::Second,
            (None, None) => {
                self.say(Tone::Info, "No subtitles selected");
                return;
            }
        };
        self.replay_from(slot, lines, self.cue_time());
    }

    /// `now` is when somebody asked, in the track's own clock.
    fn replay_from(&mut self, slot: Slot, lines: usize, now: f64) {
        let read;
        let own = self.has_read(slot);
        let known = if own {
            &self.nav.transcript
        } else {
            let name = match slot {
                Slot::Second => "secondary-sub-lines",
                _ => "sub-lines",
            };
            let Some(text) = self.engine.property(name) else {
                return self.replay_unseen(slot, lines, now);
            };
            read = Transcript::from_mpv(&text).unwrap_or_default();
            &read
        };
        // mpv has a file beside the film as a whole, and a track inside it as
        // far as the film has run.
        let whole = own || self.media.track(slot).is_some_and(|t| t.external);
        // It reads them where the film is, whatever delay they show with.
        let from = if whole { f64::MIN } else { self.nav.heard.0 };
        let beginning = known.first().filter(|t| whole && *t <= now);
        if let Some(t) = known.back(now, lines, from).or(beginning) {
            let t = (t + self.subtitle_delay()).max(0.0);
            if self.move_to(t, Motion::Automatic, None).is_some() {
                self.play_again(t);
            }
        } else if whole {
            self.say(Tone::Info, "No line before this one");
        } else if let Some(source) = Source::of(&self.engine, slot) {
            self.read_dialogue(source, Then::Replay { slot, lines, now });
        } else {
            self.say(Tone::Info, UNREAD);
        }
    }

    /// The same for lines that are pictures. mpv alone knows their times.
    fn replay_unseen(&mut self, slot: Slot, lines: usize, now: f64) {
        let (name, start) = match slot {
            Slot::Second => ("secondary", "secondary-sub-start"),
            _ => ("primary", "sub-start"),
        };
        let shown = self.engine.property(start).and_then(|t| t.parse::<f64>().ok());
        // One that has only begun is not heard yet.
        let begun = shown.is_some_and(|start| now - start < crate::cues::BEGUN);
        let step = 1 - lines.max(1) as i64 - i64::from(begun);
        self.async_cmd(&["sub-seek", &step.to_string(), name]);
        self.replaying = Some((Instant::now(), self.shown_time().unwrap_or_default()));
    }

    fn play_again(&mut self, from: f64) {
        self.say(Tone::Info, format!("Again from {}", crate::text::clock(from)));
        if self.media.paused {
            self.set_prop("pause", "no".into());
        }
    }

    /// The time of the picture that `:w` saves.
    fn can_save_picture(&self) -> Result<[f64; 1], String> {
        if self.media.width.is_none() || !self.media.ready() {
            return Err("no picture to save".into());
        }
        Ok([self.media.time.unwrap_or(0.0)])
    }

    /// The same for what is only shown. The disk is asked again when something
    /// about the name changes, and once a second of the film.
    fn likely_file(&self, kind: Kind, typed: &str, times: &[f64], over: bool) -> Result<PathBuf, String> {
        let moment = |time: &f64| match kind {
            Kind::Picture => time.floor(),
            Kind::Clip => *time,
        };
        let asked = LikelyFile {
            clip: kind == Kind::Clip,
            typed: typed.to_owned(),
            film: self.media.path.clone(),
            times: times.iter().map(moment).collect(),
            over,
            room: self.path_room(),
        };
        if let Some((before, file)) = &*self.likely.borrow()
            && *before == asked
        {
            return file.clone();
        }
        let file = self.new_file(kind, typed, times, over);
        *self.likely.borrow_mut() = Some((asked, file.clone()));
        file
    }

    /// Where something of the film is saved, named after it and its times.
    fn new_file(&self, kind: Kind, typed: &str, times: &[f64], over: bool) -> Result<PathBuf, String> {
        let file = Some(&self.media.path).filter(|p| **p != "-" && !p.contains("://"));
        let stem = file.and_then(|p| Some(crate::text::to_path(p).file_stem()?.to_string_lossy().into_owned()));
        let film = self.ctx.title.clone().or(stem).unwrap_or_else(|| self.display_title());
        crate::save::target(kind, typed, &film, times, over, (self.path_room(), self.ascii()))
    }

    fn ascii(&self) -> bool {
        self.settings.ui.glyphs == config::Glyphs::Ascii
    }

    /// How much of a path a message shows: there are words beside it.
    fn path_room(&self) -> usize {
        usize::from(self.ui.size.cols).saturating_sub(70).max(24)
    }

    fn save_picture(&mut self, typed: &str, over: bool, renderer: &Renderer) -> Result<(), String> {
        let file = self.new_file(Kind::Picture, typed, &self.can_save_picture()?, over)?;
        let shown = |v: Option<f64>| v.unwrap_or_default();
        let name = crate::save::shown(&file, self.path_room(), self.ascii());
        let (mut width, mut height) = render::still_size(shown(self.media.width), shown(self.media.height));
        if self.media.turned {
            std::mem::swap(&mut width, &mut height);
        }
        let tx = self.previews.tx.clone();
        let wake = move || drop(tx.send(AppEvent::Saved));
        let picture = Saving::picture(file, name, over, width, renderer.still((width, height)), wake);
        let picture = picture.map_err(|e| e.to_string())?;
        self.saving.push(picture);
        self.say_saving();
        Ok(())
    }

    /// Asked to leave with something still on its way.
    fn wait_for_files(&mut self) {
        if self.leaving.is_none() {
            self.leaving = Some(self.paused());
            self.set_prop("pause", "yes".into());
            self.say_saving();
        }
    }

    /// Whether the viewer asked to leave, and there is a film to come back to.
    fn can_stay(&self) -> bool {
        !matches!(
            self.end,
            None | Some((EndKind::Eof | EndKind::Error | EndKind::Cancelled, _))
        )
    }

    /// Go on with the film after all.
    fn stay(&mut self) {
        if let Some(paused) = self.leaving.take() {
            self.end = None;
            // What a caller was to play next goes with it.
            (self.quality_pick, self.episode_pick) = (None, None);
            self.set_prop("pause", if paused { "yes" } else { "no" }.into());
            self.reveal();
            self.say_saving();
        }
    }

    /// Leave, the second time without waiting for anything.
    fn quit(&mut self) {
        self.hurried |= self.end.is_some();
        // The last word of the viewer counts, also over the next episode. How
        // the film ended by itself stays.
        if self.end.is_none() || self.can_stay() {
            self.end = Some((EndKind::Quit, None));
            (self.quality_pick, self.episode_pick) = (None, None);
        }
    }

    fn chapter_step(&mut self, forward: bool) {
        let chapters = self.chapters();
        let Some(now) = self.shown_time() else { return };
        if chapters.is_empty() {
            self.say(Tone::Info, "No chapters");
            return;
        }
        let target = if forward {
            chapters.iter().find(|c| c.time > now + 0.5).map(|c| c.time)
        } else {
            // Back to this chapter's start, or the previous one when near it.
            chapters.iter().rev().find(|c| c.time < now - 2.0).map(|c| c.time)
        };
        match target {
            Some(t) => {
                if let Some(title) = self.current_chapter_title(t + 0.01) {
                    self.say(Tone::Info, title);
                }
                self.seek_to(t);
            }
            None if !forward => {
                self.seek_to(0.0);
            }
            None => self.say(Tone::Info, "Last chapter"),
        }
    }

    fn skip(&mut self) {
        match self.active_skip() {
            Some(a) => {
                if let Some(s) = self.skipped.get_mut(a.index) {
                    *s = true;
                }
                self.seek_to(a.end);
            }
            None => self.say(Tone::Info, "Nothing to skip here"),
        }
    }

    fn go(&mut self, next: bool) {
        if next && !self.has_next() || !next && !self.has_previous() {
            self.say(
                Tone::Info,
                if next {
                    "This is the last item"
                } else {
                    "This is the first item"
                },
            );
            return;
        }
        if self.ctx.is_session() {
            self.end = Some((if next { EndKind::Next } else { EndKind::Previous }, None));
        } else {
            self.async_cmd(&[if next { "playlist-next" } else { "playlist-prev" }]);
        }
    }

    pub fn palette(&self) -> config::Palette {
        let preview = self.ui.menus.last().and_then(|m| m.preview.as_ref());
        let theme = preview.unwrap_or(&self.settings.theme);
        theme.palette(self.ui.screen.ink, self.ui.screen.paper)
    }

    /// Who decides `key` for this run when it is not the settings file: a
    /// `--set` given at launch, or the active profile.
    fn controller(&self, key: &str) -> Option<String> {
        if self
            .launch_overrides
            .iter()
            .any(|o| o.split_once('=').is_some_and(|(k, _)| k == key))
        {
            return Some("the command line".into());
        }
        self.settings
            .origins
            .get(key)
            .filter(|o| o.starts_with("profile "))
            .cloned()
    }

    /// Write the current value of a setting to the settings file. `None` means
    /// it lasts for this run: a caller session, or a value a profile or the
    /// command line decides. A write that fails is reported by `check_saved`.
    fn save(&mut self, key: &'static str) -> Option<u64> {
        if self.ctx.is_session() {
            return None;
        }
        if let Some(by) = self.controller(key) {
            self.say(Tone::Info, format!("For this run only: {by} sets {key}"));
            return None;
        }
        Some(self.saver.as_ref()?.set(key, config::saved(&self.settings, key)))
    }

    /// Hear what became of saved settings. `file_settings` follows the file and
    /// not the wish, so a value that did not get there lasts for this run. True
    /// when there was one.
    fn check_saved(&mut self) -> bool {
        let written = self.saver.as_ref().map(config::Saver::written).unwrap_or_default();
        let mut failed = false;
        for config::Written { key, id, error } in written {
            let (heard, rest) = std::mem::take(&mut self.unconfirmed)
                .into_iter()
                .partition(|w: &Unconfirmed| w.key == key && w.id <= id);
            self.unconfirmed = rest;
            let Some(e) = error else {
                if let Some(newest) = Vec::into_iter(heard).last() {
                    (newest.apply)(&mut self.file_settings);
                }
                continue;
            };
            failed = true;
            if key == "theme.name" {
                let name = self.settings.theme.name.as_deref().unwrap_or("default");
                self.overrides.push(theme_override(name));
                self.theme_in_file = self.saved_theme();
            }
            self.say(Tone::Error, format!("Not saved: {e}"));
        }
        failed
    }

    fn remember<T: Clone + 'static>(&mut self, key: &'static str, field: fn(&mut Settings) -> &mut T) {
        if let Some(id) = self.save(key) {
            let now = field(&mut self.settings).clone();
            let apply = Box::new(move |s: &mut Settings| *field(s) = now);
            self.unconfirmed.push(Unconfirmed { key, id, apply });
        }
    }

    /// The theme the file names. None when it cannot be read.
    fn saved_theme(&self) -> Option<Option<String>> {
        let own = config::load(self.profile_arg.as_deref(), &[], self.config_file.as_deref());
        Some(own.ok()?.theme.name)
    }

    fn theme_choice(&self, index: usize) -> Result<(config::Theme, Vec<String>), String> {
        let mut overrides = self.overrides.clone();
        overrides.retain(|o| !o.starts_with("theme.name="));
        if index == 0 {
            overrides.push(theme_override("default"));
            return Ok((config::Theme::default(), overrides));
        }
        let name = &self.ui.themes[index - 1];
        overrides.push(theme_override(name));
        let s = config::load(self.profile_arg.as_deref(), &overrides, self.config_file.as_deref())?;
        Ok((s.theme, overrides))
    }

    fn open(&mut self, kind: MenuKind) {
        let kind = if kind == MenuKind::Episodes && !self.ctx.is_session() {
            if self
                .ui
                .menus
                .last()
                .is_some_and(|m| matches!(m.kind, MenuKind::Playlist(_)))
            {
                self.ui.menus.pop();
                return;
            }
            match playlist::read(&self.engine) {
                Ok(items) => MenuKind::Playlist(items.into()),
                Err(e) => return self.say(Tone::Error, e),
            }
        } else {
            kind
        };
        if self.ui.menus.last().is_some_and(|m| m.kind == kind) {
            self.ui.menus.pop();
            return;
        }
        self.ui.prompt = None;
        let soon = Instant::now() + Duration::from_secs(ERROR_SECS);
        self.ui.message.take_if(|m| m.tone == Tone::Error && m.until <= soon);
        let cursor = ui::menu_rows(self, &kind)
            .iter()
            .position(|r| {
                if matches!(kind, MenuKind::Themes | MenuKind::Episodes | MenuKind::Playlist(_)) {
                    r.active
                } else {
                    !r.heading
                }
            })
            .unwrap_or(0);
        self.ui.menus.push(Menu {
            preview: None,
            kind,
            cursor,
            scroll: 0,
            shift: None,
        });
    }

    fn toggle_full(&mut self, io: &mut Io<'_>) {
        self.ui.full_terminal = !self.ui.full_terminal;
        self.set_prop("panscan", if self.ui.full_terminal { "1" } else { "0" }.into());
        self.say(
            Tone::Info,
            if self.ui.full_terminal {
                "Fill · crop to terminal"
            } else {
                "Fit · entire frame"
            },
        );
        self.refresh_layout(io);
    }

    pub fn run_action(&mut self, id: ActionId, io: &mut Io<'_>) {
        // Somebody who goes on no longer waits for the line.
        self.replaying = None;
        let prefix = self.nav.prefix.take();
        let count = match prefix {
            Some(Prefix::Count(n)) => Some(n),
            _ => None,
        };
        let p = &self.settings.playback;
        let steps = f64::from(count.unwrap_or(1));
        let needs_media = matches!(
            id,
            ActionId::Loop
                | ActionId::Precision
                | ActionId::CycleAudio
                | ActionId::CycleSub
                | ActionId::CycleSecond
                | ActionId::Replay
                | ActionId::Frame
                | ActionId::BackFrame
                | ActionId::ChapterPrev
                | ActionId::ChapterNext
                | ActionId::Skip
        );
        if needs_media && !self.media.ready() {
            return self.say(Tone::Info, "Waiting for media");
        }
        match id {
            ActionId::Beginning if matches!(prefix, Some(Prefix::Beginning)) => {
                self.seek_to(0.0);
            }
            ActionId::Beginning => self.nav.prefix = Some(Prefix::Beginning),
            ActionId::End => {
                self.seek_to(self.landing(SeekTarget::Percent(100.0)));
            }
            ActionId::Percent => match count {
                Some(n @ 0..=100) => {
                    self.seek_to(self.landing(SeekTarget::Percent(f64::from(n))));
                }
                _ => self.say(Tone::Error, "Enter a percentage from 0 to 100 before %"),
            },
            ActionId::Repeat => self.nav.prefix = Some(Prefix::Repeat),
            ActionId::TogglePause => self.async_cmd(&["cycle", "pause"]),
            ActionId::JumpBack | ActionId::JumpForward => {
                let motion = if id == ActionId::JumpBack {
                    Motion::Back
                } else {
                    Motion::Forward
                };
                if let Some(t) = self.nav.jumps.destination(motion) {
                    self.move_to(t, motion, self.shown_time());
                } else {
                    self.say(Tone::Info, "No more jumps");
                }
            }
            ActionId::SeekBack => self.seek_by(-p.seek * steps),
            ActionId::SeekForward => self.seek_by(p.seek * steps),
            ActionId::SeekBackLong => self.seek_by(-p.seek_long * steps),
            ActionId::SeekForwardLong => self.seek_by(p.seek_long * steps),
            ActionId::VolumeUp => self.set_volume(self.volume() + p.volume_step * steps),
            ActionId::VolumeDown => self.set_volume(self.volume() - p.volume_step * steps),
            ActionId::Mute => self.async_cmd(&["cycle", "mute"]),
            ActionId::CycleAudio => self.cycle_track(Slot::Audio, true),
            ActionId::CycleSub => self.cycle_track(Slot::Subtitles, true),
            ActionId::CycleSecond => self.cycle_track(Slot::Second, true),
            ActionId::Replay => self.replay(steps as usize),
            ActionId::SubDelayDown => self.set_sub_delay(self.subtitle_delay() - p.sub_delay_step * steps),
            ActionId::SubDelayUp => self.set_sub_delay(self.subtitle_delay() + p.sub_delay_step * steps),
            ActionId::UndoDelay => match self.ui.earlier_delays.pop() {
                Some(v) => {
                    let left = self.ui.earlier_delays.len();
                    self.set_sub_delay(v);
                    self.ui.earlier_delays.truncate(left);
                }
                None => self.say(Tone::Info, "No subtitle delay to undo"),
            },
            ActionId::ChapterPrev => self.chapter_step(false),
            ActionId::ChapterNext => self.chapter_step(true),
            ActionId::Previous => self.go(false),
            ActionId::Next => self.go(true),
            ActionId::Skip => self.skip(),
            ActionId::SpeedDown => self.set_speed(self.speed() - p.speed_step * steps),
            ActionId::SpeedUp => self.set_speed(self.speed() + p.speed_step * steps),
            ActionId::SpeedReset => self.set_speed(1.0),
            ActionId::Tracks => self.open(MenuKind::Tracks),
            ActionId::Settings => self.open(MenuKind::Settings),
            ActionId::Stats => self.open(MenuKind::Stats),
            ActionId::Help => self.open(MenuKind::Help),
            ActionId::Episodes => {
                if self.ctx.is_session() && self.ctx.episodes.is_empty() {
                    self.say(Tone::Info, "No episodes supplied");
                } else {
                    self.open(MenuKind::Episodes)
                }
            }
            ActionId::Frame => self.async_cmd(&["frame-step"]),
            ActionId::BackFrame => self.async_cmd(&["frame-back-step"]),
            ActionId::Precision => {
                if self.ui.precision.is_some() {
                    self.close_precision(io);
                } else if self.media.can_seek() && self.media.duration.is_some_and(|d| d > 0.) {
                    self.update_thumb(None, 0, io);
                    self.ui.hover = None;
                    self.ui.message = None;
                    self.ui.precision = Some(crate::timeline::Precision {
                        cursor: self.shown_time().unwrap_or_default(),
                        zoom: 1.,
                        step: self.media.frame,
                    });
                } else {
                    self.say(Tone::Info, "Preview needs a seekable timeline");
                }
            }
            ActionId::CopyTime | ActionId::CopyRange => {
                use crate::timeline::timestamp;
                use base64::Engine as _;
                let value = if id == ActionId::CopyTime {
                    self.ui.precision.map(|p| p.cursor).or(self.shown_time()).map(timestamp)
                } else {
                    self.nav
                        .loop_start
                        .zip(self.nav.loop_end)
                        .map(|(a, b)| format!("{} {}", timestamp(a), timestamp(b)))
                };
                if let Some(value) = value {
                    let data = base64::engine::general_purpose::STANDARD.encode(&value);
                    if io
                        .writer
                        .sender()
                        .send(Out::Text(format!("\x1b]52;c;{data}\x07").into_bytes()))
                        .is_ok()
                    {
                        self.say(Tone::Info, format!("Copy requested · {value}"));
                    }
                } else {
                    self.say(Tone::Info, "No timestamp or loop available");
                }
            }
            ActionId::Loop => self.loop_point(),
            ActionId::Clip => {
                if let Err(e) = self.open_clip(String::new(), false, io) {
                    let mut e = e;
                    e[..1].make_ascii_uppercase();
                    self.say(Tone::Info, e);
                }
            }
            ActionId::Dialogue => {
                if self.ui.menus.last().is_some_and(|m| m.kind == MenuKind::Dialogue) {
                    self.ui.menus.pop();
                } else {
                    self.dialogue(Then::Browse(String::new()));
                }
            }
            ActionId::MatchNext | ActionId::MatchPrev => self.jump_match(id == ActionId::MatchPrev),
            ActionId::Mark | ActionId::Jump => {
                self.nav.mark_pending = Some(id == ActionId::Mark);
                self.say(
                    Tone::Info,
                    if id == ActionId::Mark {
                        "Set mark · a–z"
                    } else {
                        "Jump to mark · a–z"
                    },
                );
            }
            ActionId::Command | ActionId::Search => {
                self.ui.searching = id == ActionId::Search;
                self.ui.history.reset();
                self.ui.menus.clear();
                self.ui.message = None;
                self.ui.prompt = Some(Editor::default());
            }
            ActionId::FullTerminal => self.toggle_full(io),
            ActionId::Back => {
                if self.ui.menus.pop().is_none() && self.ui.prompt.take().is_none() {
                    self.ui.reveal_until = None;
                }
            }
            ActionId::Quit => self.quit(),
        }
        self.reveal();
    }

    fn asked(&self, property: &str) -> Option<f64> {
        self.ui.asked.get(property).map(|(_, v)| *v)
    }

    fn ask(&mut self, property: &'static str, v: f64, text: &str) -> bool {
        let sent = self.send_cmd(&["set", property, text]);
        if let Some(id) = sent {
            self.ui.asked.insert(property, (id, v));
        }
        sent.is_some()
    }

    /// mpv answered request `id`; its own change event may still be on the way.
    fn confirm(&mut self, id: u64, done: bool) {
        let Some((&property, &(_, v))) = self.ui.asked.iter().find(|(_, (request, _))| *request == id) else {
            return;
        };
        self.ui.asked.remove(property);
        if !done {
            return;
        }
        let slot = match property {
            "sub-delay" => return self.media.sub_delay = v,
            "volume" => return self.media.volume = v,
            "speed" => return self.media.speed = v,
            "aid" => Slot::Audio,
            "sid" => Slot::Subtitles,
            _ => Slot::Second,
        };
        for track in self.media.tracks.iter_mut().filter(|t| t.kind == slot.kind()) {
            if track.id == v as i64 {
                track.slot = Some(slot);
            } else if track.slot == Some(slot) {
                track.slot = None;
            }
        }
    }

    pub fn subtitle_delay(&self) -> f64 {
        self.asked("sub-delay").unwrap_or(self.media.sub_delay)
    }

    pub fn volume(&self) -> f64 {
        self.asked("volume").unwrap_or(self.media.volume)
    }

    pub fn speed(&self) -> f64 {
        self.asked("speed").unwrap_or(self.media.speed)
    }

    fn set_volume(&mut self, v: f64) {
        let v = v.clamp(0.0, 130.0);
        self.ask("volume", v, &format!("{v}"));
    }

    /// Select a track, or none.
    fn set_track(&mut self, slot: Slot, id: Option<i64>) {
        // mpv refuses a track that shows in the other place already.
        if slot == Slot::Subtitles && id.is_some() && id == self.chosen(Slot::Second) {
            self.set_track(Slot::Second, None);
        }
        if slot == Slot::Second && id.is_some() {
            self.delay_second(self.subtitle_delay());
        }
        let text = id.map_or("no".into(), |id| id.to_string());
        self.ask(slot.property(), id.unwrap_or(0) as f64, &text);
    }

    /// mpv keeps one delay for each slot. Here it belongs to the film.
    fn delay_second(&mut self, v: f64) {
        self.async_cmd(&["set", "secondary-sub-delay", &format!("{v:.3}")]);
    }

    fn set_sub_delay(&mut self, v: f64) {
        // As far as a clock goes: 99:59:59.
        let v = (v.clamp(-359_999.0, 359_999.0) * 1000.0).round() / 1000.0;
        let before = self.subtitle_delay();
        if self.ask("sub-delay", v, &format!("{v:.3}")) {
            self.delay_second(v);
            self.ui.earlier_delays.push(before);
            self.say(Tone::Info, format!("Subtitle delay {v:+.3} s"));
        }
    }

    fn set_speed(&mut self, v: f64) {
        let v = ((v.clamp(0.1, 8.0)) * 100.0).round() / 100.0;
        self.ask("speed", v, &format!("{v}"));
    }

    // ---- the command line ----------------------------------------------

    /// What the typed command would do, for the live preview.
    pub fn preview(&self, line: &str) -> Result<(String, Option<f64>), String> {
        self.preview_command(command::resolve(line, &self.settings.aliases)?)
    }

    /// What a command that changes a value starts from.
    pub fn now_at(&self, command: &str) -> String {
        match command {
            "volume" => format!("   now {:.0}%", self.volume()),
            "speed" => format!("   now {:.2}×", self.speed()),
            "sub-delay" => format!("   now {}", crate::text::seconds(self.subtitle_delay())),
            _ => String::new(),
        }
    }

    fn preview_command(&self, cmd: Command) -> Result<(String, Option<f64>), String> {
        let now = self.shown_time().unwrap_or(0.0);
        Ok(match cmd {
            Command::Seek(t) => {
                if !self.media.can_seek() {
                    return Err(self.cannot_seek().into());
                }
                let target = self.landing(t);
                let chap = self
                    .current_chapter_title(target)
                    .map(|c| format!(" · {c}"))
                    .unwrap_or_default();
                (format!("{}{chap}", crate::text::clock(target)), Some(target))
            }
            Command::Speed(a) => (format!("speed {:.2}×", a.apply(self.speed()).clamp(0.1, 8.0)), None),
            Command::Volume(a) => (format!("volume {:.0}%", a.apply(self.volume()).clamp(0.0, 130.0)), None),
            Command::SubDelay(a) => (format!("subtitle delay {:+.2} s", a.apply(self.subtitle_delay())), None),
            Command::Chapter(c) => {
                let chapters = self.chapters();
                let idx = match c {
                    ChapterPick::Number(n) => n.checked_sub(1).filter(|i| *i < chapters.len()),
                    ChapterPick::Next => chapters.iter().position(|ch| ch.time > now + 0.5),
                    ChapterPick::Prev => chapters.iter().rposition(|ch| ch.time < now - 2.0),
                };
                let i = idx.ok_or("no such chapter")?;
                let ch = &chapters[i];
                (
                    format!("{} · {}", crate::text::clock(ch.time), crate::text::clean(&ch.title)),
                    Some(ch.time),
                )
            }
            Command::Track(slot, pick) => {
                let track = self.find_track(slot, &pick)?;
                let next = if pick == TrackPick::Next { "next track" } else { "off" };
                (track.map_or(next.into(), Track::label), None)
            }
            Command::Write(name, over) => {
                let file = self.likely_file(Kind::Picture, &name, &self.can_save_picture()?, over)?;
                (
                    format!("save {}", crate::save::shown(&file, self.path_room(), self.ascii())),
                    None,
                )
            }
            Command::Clip(name, over) => {
                self.can_clip()?;
                if !name.is_empty() {
                    self.likely_file(Kind::Clip, &name, &[], over)?;
                }
                ("cut a clip".into(), None)
            }
            Command::Profile(name) => (format!("profile {name}"), None),
            Command::Episode(ep) if !self.ctx.is_session() => {
                let index = playlist::index(&ep, self.media.playlist_count)?;
                (format!("play item {}", index + 1), None)
            }
            Command::Episode(ep) => {
                let (_, title) = self
                    .ctx
                    .episodes
                    .iter()
                    .find(|(num, _)| num == &ep)
                    .ok_or("no such episode")?;
                (format!("episode {ep}  {title}"), None)
            }
            Command::Next if !self.has_next() => return Err("this is the last item".into()),
            Command::Previous if !self.has_previous() => return Err("this is the first item".into()),
            Command::Mute => (if self.media.mute { "unmute" } else { "mute" }.into(), None),
            Command::Pause => (if self.media.paused { "play" } else { "pause" }.into(), None),
            Command::Skip => match self.active_skip() {
                Some(a) => (format!("{} → {}", a.label, crate::text::clock(a.end)), Some(a.end)),
                None => return Err("nothing to skip here".into()),
            },
            Command::Next => ("next item".into(), None),
            Command::Previous => ("previous item".into(), None),
            Command::Open(Panel::Episodes) if !self.ctx.is_session() => ("open playlist".into(), None),
            Command::Open(Panel::Episodes) if self.ctx.episodes.is_empty() => return Err("No episodes supplied".into()),
            Command::Open(p) => (format!("open {p:?}").to_lowercase(), None),
            Command::FullTerminal => ("fill or fit".into(), None),
            Command::Reload => ("read settings again".into(), None),
            Command::Quit => ("leave playback".into(), None),
        })
    }

    /// The dialogue panel is open under whatever else is.
    fn browsing(&self) -> bool {
        self.ui.menus.last().is_some_and(|m| m.kind == MenuKind::Dialogue)
    }

    fn submit(&mut self, io: &mut Io<'_>) {
        let Some(ed) = self.ui.prompt.take() else { return };
        let target = self.ui.prompt_target.take();
        if self.ui.searching && self.browsing() {
            if self.nav.matches.is_empty() {
                self.ui.prompt = Some(ed);
            } else {
                self.ui.kept_filter = None;
            }
            return;
        }
        if self.ui.searching && !ed.text.trim().is_empty() {
            self.dialogue(Then::Find(ed.text));
            return;
        }
        if ed.text.trim().is_empty() {
            return;
        }
        self.ui.history.record(ed.text.clone());
        // Now the disk is asked itself.
        *self.likely.borrow_mut() = None;
        let cmd = match command::resolve(&ed.text, &self.settings.aliases) {
            Ok(c) => c,
            Err(e) => {
                self.say(Tone::Error, e);
                return;
            }
        };
        self.execute(cmd, target.filter(|(text, _)| *text == ed.text).map(|(_, t)| t), io);
    }

    fn execute(&mut self, cmd: Command, target: Option<f64>, io: &mut Io<'_>) {
        let saves = matches!(cmd, Command::Write(..) | Command::Clip(..));
        let wrong = |e: String| if saves { format!("Not saved: {e}") } else { e };
        let preview = match self.preview_command(cmd.clone()) {
            Ok((_, t)) => t,
            Err(e) => {
                self.say(Tone::Error, wrong(e));
                return;
            }
        };
        // Preserve the last displayed seek target when playback has moved on.
        let shown = target.or(preview);
        let repeat = cmd.clone();
        let result = match cmd {
            Command::Seek(_) => {
                // Commit the target the preview showed, not a recomputation.
                if let Some(t) = shown {
                    self.seek_to(t);
                }
                Ok(())
            }
            Command::Speed(a) => {
                self.set_speed(a.apply(self.speed()));
                Ok(())
            }
            Command::Volume(a) => {
                self.set_volume(a.apply(self.volume()));
                Ok(())
            }
            Command::SubDelay(a) => {
                self.set_sub_delay(a.apply(self.subtitle_delay()));
                Ok(())
            }
            Command::Chapter(_) => {
                if let Some(t) = shown {
                    self.seek_to(t);
                }
                Ok(())
            }
            Command::Track(slot, pick) => self.pick_track(slot, &pick),
            Command::Write(name, over) => self.save_picture(&name, over, io.renderer),
            Command::Clip(name, over) => self.open_clip(name, over, io),
            Command::Mute => {
                self.run_action(ActionId::Mute, io);
                Ok(())
            }
            Command::Pause => {
                self.run_action(ActionId::TogglePause, io);
                Ok(())
            }
            Command::Skip => {
                self.skip();
                Ok(())
            }
            Command::Episode(ep) if !self.ctx.is_session() => playlist::index(&ep, self.media.playlist_count)
                .and_then(|i| playlist::play(&self.engine, i))
                .map_err(String::from),
            Command::Episode(ep) => {
                self.pick_episode(ep);
                Ok(())
            }
            Command::Next => {
                self.go(true);
                Ok(())
            }
            Command::Previous => {
                self.go(false);
                Ok(())
            }
            Command::Open(p) => {
                self.open(match p {
                    Panel::Episodes => MenuKind::Episodes,
                    Panel::Themes => MenuKind::Themes,
                    Panel::Help => MenuKind::Help,
                    Panel::Settings => MenuKind::Settings,
                    Panel::Tracks => MenuKind::Tracks,
                    Panel::Stats => MenuKind::Stats,
                });
                Ok(())
            }
            Command::FullTerminal => {
                self.toggle_full(io);
                Ok(())
            }
            Command::Reload => {
                self.reload(None, io);
                Ok(())
            }
            Command::Profile(name) => {
                self.reload(Some(name), io);
                Ok(())
            }
            Command::Quit => {
                self.quit();
                Ok(())
            }
        };
        if let Err(e) = result {
            self.say(Tone::Error, wrong(e));
        } else if !matches!(repeat, Command::Quit) {
            self.ui.last_command = Some(repeat);
        }
    }

    /// The value of a setting, or what the player would have started with.
    fn option_or_default(&self, name: &str, value: Option<String>) -> String {
        value
            .or_else(|| self.settings.engine.options.get(name).cloned())
            .or_else(|| self.engine.property(&format!("option-info/{name}/default-value")))
            .unwrap_or_default()
    }

    /// Re-read settings. A broken file leaves the working settings in place.
    /// Bring what is playing in line with settings read again.
    fn apply_settings(&mut self, before: &Settings, io: &mut Io<'_>) {
        let old = player_options(before);
        for ((name, value), (_, was)) in player_options(&self.settings).into_iter().zip(old) {
            if value == was || self.ctx.options.iter().any(|(k, _)| k == name) {
                continue;
            }
            let value = self.option_or_default(name, value);
            match name {
                "volume" => self.set_volume(value.parse().unwrap_or(100.0)),
                "sub-scale" if !self.caption_size_given() => self.fit_captions(),
                _ => self.set_prop(name, value),
            }
            if name == "sub-pos" {
                // The next draw places captions itself unless a setting does.
                self.ui.subtitle_position = u32::MAX;
            }
        }
        for (slot, was, now) in [
            (
                Slot::Audio,
                &before.playback.audio_lang,
                self.settings.playback.audio_lang.clone(),
            ),
            (
                Slot::Subtitles,
                &before.playback.sub_lang,
                self.settings.playback.sub_lang.clone(),
            ),
        ] {
            if *was != now && !now.is_empty() {
                let _ = self.pick_track(slot, &TrackPick::Lang(now));
            }
        }
        let full = self.settings.ui.full_terminal;
        if full != before.ui.full_terminal && full != self.ui.full_terminal {
            self.toggle_full(io);
        }
        if !self.settings.ui.thumbnails {
            self.previews.close();
        }
    }

    fn no_theme(&self) -> Option<String> {
        let name = self.settings.missing_theme.as_ref()?;
        Some(format!("No theme named {name:?}; these are the default colours"))
    }

    fn reload(&mut self, profile: Option<String>, io: &mut Io<'_>) {
        let profile = profile.or_else(|| self.profile_arg.clone());
        if let Some(saver) = &self.saver {
            saver.flush();
        }
        let unsaved = self.check_saved();
        // One the file did not take stays until somebody writes another there.
        let now = self.saved_theme();
        if self.theme_in_file.is_some() && now.is_some() && now != self.theme_in_file {
            self.theme_in_file = None;
            self.overrides.retain(|o| !o.starts_with("theme.name="));
        }
        match config::load(profile.as_deref(), &self.overrides, self.config_file.as_deref()) {
            Ok(mut s) => {
                let engine_changed = s.engine != self.settings.engine;
                let file = std::mem::replace(&mut self.file_settings, s.clone());
                keep_adjustments(&mut s, &file, &self.settings);
                let before = std::mem::replace(&mut self.settings, s);
                self.apply_settings(&before, io);
                self.profile_arg = profile;
                self.ui.themes = list_themes();
                let note = if engine_changed {
                    " (engine options apply when the player starts again)"
                } else {
                    ""
                };
                // What went wrong a moment ago stays on the screen.
                if !unsaved {
                    let done = self.no_theme().unwrap_or_else(|| "Settings reloaded".into());
                    self.say(Tone::Info, format!("{done}{note}"));
                }
            }
            Err(e) => self.say(Tone::Error, format!("Kept the previous settings: {e}")),
        }
    }

    // ---- keys ------------------------------------------------------------

    fn close_precision(&mut self, io: &mut Io<'_>) {
        self.ui.precision = None;
        self.ui.hover = None;
        self.update_thumb(None, 0, io);
    }

    fn on_key(&mut self, k: KeyEvent, io: &mut Io<'_>) {
        crate::text::trace(&format!("raw {:?}", k.code));
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            self.end = Some((EndKind::Quit, None));
            self.hurried = true;
            return;
        }
        if ctrl && k.code == KeyCode::Char('z') {
            self.suspend(io);
            return;
        }
        // On the way out the film stands still, and only that is up for a change.
        if self.end.is_some() {
            if k.code == KeyCode::Esc && self.can_stay() {
                self.stay();
            } else if key_name(&k).and_then(|name| self.settings.keys.get(&name)) == Some(ActionId::Quit) {
                self.quit();
            }
            return;
        }
        if k.code == KeyCode::Esc
            && let Some(scrub) = self.ui.scrub.take()
        {
            // Back to where the drag began; its release then does nothing.
            if let Some(origin) = scrub.origin {
                self.move_to(origin, Motion::Automatic, None);
            }
            return;
        }
        if self.ui.clip.is_some() {
            return self.clip_key(k, io);
        }
        if let Some(mut p) = self.ui.precision {
            let duration = self.media.duration.unwrap_or_default();
            let width = self.ui.layout.bar.map_or(self.ui.size.cols, |bar| bar.width);
            let cell = crate::timeline::time_at(1, width.into(), duration / p.zoom);
            self.ui.message = None;
            let name = key_name(&k).unwrap_or_default();
            match name.as_str() {
                "esc" => return self.close_precision(io),
                "enter" => {
                    self.seek_to(p.cursor);
                    return self.close_precision(io);
                }
                "h" | "left" => p.shift(-cell, duration),
                "l" | "right" => p.shift(cell, duration),
                "k" | "up" => p.zoom = (p.zoom * 2.).min((duration / p.step.unwrap_or(0.001)).max(1.)),
                "j" | "down" => p.zoom = (p.zoom / 2.).max(1.),
                "," | "." => {
                    if let Some(step) = p.step {
                        p.shift(if name == "," { -step } else { step }, duration)
                    } else {
                        self.say(Tone::Info, "Unknown frame rate");
                    }
                }
                _ => {
                    if let Some(id) = self.settings.keys.get(&name) {
                        if !matches!(
                            id,
                            ActionId::Precision | ActionId::CopyTime | ActionId::CopyRange | ActionId::Loop
                        ) {
                            self.close_precision(io);
                        }
                        self.run_action(id, io);
                    }
                    return;
                }
            }
            self.ui.precision = Some(p);
            return;
        }
        // Read by now: what the key brings must not look like the cause.
        let read = Instant::now() + Duration::from_secs(ERROR_SECS - 1);
        self.ui.message.take_if(|m| m.tone == Tone::Error && m.until < read);
        if let Some(job) = &self.dialogue {
            let action = key_name(&k).and_then(|name| self.settings.keys.get(&name));
            // The line is on its way.
            if action == Some(ActionId::Replay) && matches!(job.then, Then::Replay { .. }) {
                return;
            }
            self.dialogue = None;
            self.ui.message = None;
            if k.code == KeyCode::Esc {
                return;
            }
        }
        if let Some(set) = self.nav.mark_pending.take() {
            self.ui.message = None;
            if let KeyCode::Char(c) = k.code
                && c.is_ascii_lowercase()
            {
                if set {
                    if let Some(t) = self.shown_time().filter(|_| self.media.ready()) {
                        self.nav.marks.insert(c, t);
                        self.nav.changed.insert(c, t);
                        self.say(Tone::Info, format!("Mark {c} · {}", crate::text::clock(t)));
                    } else {
                        self.say(Tone::Info, "Waiting for media");
                    }
                } else if let Some(&t) = self.nav.marks.get(&c) {
                    self.seek_to(t);
                } else {
                    self.say(Tone::Error, format!("No mark {c}"));
                }
            }
            return;
        }
        if self.ui.prompt.is_some() {
            self.prompt_key(k, io);
            return;
        }
        if !self.ui.menus.is_empty() && self.menu_key(k, io) {
            return;
        }
        let Some(name) = key_name(&k) else { return };
        crate::text::trace(&format!("key {name}"));
        if !self.ui.menus.is_empty() {
            self.nav.prefix = None;
        } else if matches!(self.nav.prefix, Some(Prefix::Repeat))
            && self.settings.keys.get(&name) == Some(ActionId::Command)
        {
            self.nav.prefix = None;
            if let Some(cmd) = self.ui.last_command.clone() {
                self.execute(cmd, None, io);
            } else {
                self.say(Tone::Info, "No command to repeat");
            }
            return;
        }
        if let Some(id) = self.settings.keys.get(&name) {
            self.run_action(id, io);
        } else if self.ui.menus.is_empty()
            && let Ok(digit) = name.parse::<u32>()
        {
            let n = match self.nav.prefix.take() {
                Some(Prefix::Count(n)) => n,
                _ => 0,
            };
            if let Some(value) = n.checked_mul(10).and_then(|n| n.checked_add(digit)) {
                self.nav.prefix = Some(Prefix::Count(value));
            } else {
                self.say(Tone::Error, "Count too large");
            }
        } else {
            self.nav.prefix = None;
        }
    }

    fn prompt_key(&mut self, k: KeyEvent, io: &mut Io<'_>) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let command = ctrl || k.modifiers.intersects(COMMANDS);
        self.ui.before_paste = None;
        let Some(ed) = self.ui.prompt.as_mut() else { return };
        match k.code {
            KeyCode::Esc => {
                self.ui.prompt = None;
                self.ui.prompt_target = None;
            }
            KeyCode::Enter => self.submit(io),
            KeyCode::Up | KeyCode::Down if !self.ui.searching => {
                ed.text = self.ui.history.recall(&ed.text, k.code == KeyCode::Up);
                ed.end();
            }
            KeyCode::Tab if !self.ui.searching => ed.complete(&self.settings.aliases),
            KeyCode::Backspace => {
                if !ed.backspace() && ed.text.is_empty() {
                    self.ui.prompt = None;
                }
            }
            KeyCode::Delete => ed.delete(),
            KeyCode::Left => ed.left(),
            KeyCode::Right => ed.right(),
            KeyCode::Home => ed.home(),
            KeyCode::End => ed.end(),
            KeyCode::Char('r') if ctrl && !self.ui.searching => {
                ed.text = self.ui.history.search_back(&ed.text);
                ed.end();
            }
            KeyCode::Char('w') if ctrl => ed.clear_word(),
            KeyCode::Char('u') if ctrl => *ed = Editor::default(),
            KeyCode::Char('a') if ctrl => ed.home(),
            KeyCode::Char('e') if ctrl => ed.end(),
            KeyCode::Char(c) if !command => ed.insert(c.encode_utf8(&mut [0; 4])),
            _ => {}
        }
        self.follow_filter();
    }

    /// Narrow the open dialogue list to the phrase being typed.
    fn follow_filter(&mut self) {
        if !self.ui.searching || !self.browsing() {
            return;
        }
        let query = match &self.ui.prompt {
            Some(ed) => ed.text.trim().to_owned(),
            None => match self.ui.kept_filter.take() {
                Some(kept) => kept,
                None => return,
            },
        };
        if query != self.nav.query {
            self.nav.filter(&query);
            self.focus_spoken();
            crate::text::trace(&format!("filter kept {}", self.nav.matches.len()));
        }
    }

    /// The wheel moves the rows and brings the focus along, so the keyboard
    /// goes on from what is visible.
    fn scroll_menu(&mut self, up: bool) {
        let Some(menu) = self.ui.menus.last().cloned() else {
            return;
        };
        let rows = ui::menu_rows(self, &menu.kind);
        let dialogue = menu.kind == MenuKind::Dialogue;
        let count = if dialogue { self.nav.matches.len() } else { rows.len() };
        let body = self.ui.layout.menu_body();
        let to = |from: usize, last: usize| {
            if up {
                from.saturating_sub(1)
            } else {
                (from + 1).min(last)
            }
        };
        let Some(m) = self.ui.menus.last_mut() else {
            return;
        };
        if dialogue {
            // The list is centred on the focused line.
            m.cursor = to(m.cursor, count.saturating_sub(1));
            m.shift = None;
            return;
        }
        let last = count.saturating_sub(body);
        loop {
            m.scroll = to(m.scroll, last);
            let seen = m.scroll..(m.scroll + body).min(count);
            if seen.contains(&m.cursor) {
                break;
            }
            let mut near = seen.filter(|i| !rows[*i].heading);
            if let Some(row) = if up { near.next_back() } else { near.next() } {
                m.cursor = row;
                break;
            }
            // Only headings in view: go on to a row that can take the focus.
            if m.scroll == 0 || m.scroll == last {
                break;
            }
        }
        self.preview_theme(&menu);
    }

    /// Keys inside a menu. Returns false to let the key reach bindings.
    fn menu_key(&mut self, k: KeyEvent, io: &mut Io<'_>) -> bool {
        let Some(menu) = self.ui.menus.last().cloned() else {
            return false;
        };
        let rows = ui::menu_rows(self, &menu.kind);
        let count = if menu.kind == MenuKind::Dialogue {
            self.nav.matches.len()
        } else {
            rows.len()
        };
        let selectable = !matches!(menu.kind, MenuKind::Help | MenuKind::Stats);
        let visible = self.ui.layout.menu_body();
        let last = count.saturating_sub(visible);
        // Move to the next row that is not a heading.
        let step = |m: &mut Menu, d: isize| {
            for _ in 0..count {
                m.cursor = (m.cursor as isize + d).rem_euclid(count.max(1) as isize) as usize;
                if menu.kind == MenuKind::Dialogue || !rows[m.cursor].heading {
                    break;
                }
            }
        };
        match k.code {
            KeyCode::Char('=') if menu.kind == MenuKind::Dialogue => {
                self.sync_line(menu.cursor);
                return true;
            }
            KeyCode::Char('/') if menu.kind == MenuKind::Dialogue => {
                self.ui.searching = true;
                self.ui.kept_filter = Some(self.nav.query.clone());
                self.ui.prompt = Some(Editor::default());
            }
            KeyCode::Char(key @ ('J' | 'K' | 'd'))
                if matches!(menu.kind, MenuKind::Playlist(_))
                    && !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                let edit = match key {
                    'J' => Edit::Down,
                    'K' => Edit::Up,
                    _ => Edit::Remove,
                };
                self.edit_playlist(menu.cursor, edit);
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if let Some(m) = self.ui.menus.last_mut() {
                    if selectable {
                        step(m, 1)
                    } else {
                        m.scroll = (m.scroll + 1).min(last)
                    }
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(m) = self.ui.menus.last_mut() {
                    if selectable {
                        step(m, -1)
                    } else {
                        m.scroll = m.scroll.min(last).saturating_sub(1)
                    }
                }
            }
            KeyCode::Char('l') | KeyCode::Right if !selectable => {
                if let Some(m) = self.ui.menus.last_mut() {
                    m.scroll = (m.scroll + visible).min(last);
                }
            }
            KeyCode::Char('l') | KeyCode::Right if selectable => self.menu_activate(menu.cursor, 1, io),
            KeyCode::Enter if selectable => self.menu_activate(menu.cursor, 0, io),
            KeyCode::Char('h') | KeyCode::Left => {
                if selectable && rows.get(menu.cursor).is_some_and(|r| r.adjustable) {
                    self.menu_activate(menu.cursor, -1, io);
                } else {
                    self.ui.menus.pop();
                }
            }
            // It takes back the offer below, and the list stays.
            KeyCode::Esc if menu.shift.is_some() => {}
            KeyCode::Esc | KeyCode::Backspace => {
                self.ui.menus.pop();
            }
            _ => return false,
        }
        if let Some(m) = self.ui.menus.last_mut() {
            m.shift = None;
        }
        self.preview_theme(&menu);
        true
    }

    /// Show the theme under the focus when it has moved.
    fn preview_theme(&mut self, before: &Menu) {
        if before.kind == MenuKind::Themes
            && let Some(m) = self.ui.menus.last()
            && m.kind == MenuKind::Themes
            && m.cursor != before.cursor
        {
            let preview = self.theme_choice(m.cursor).ok().map(|(theme, _)| theme);
            if let Some(m) = self.ui.menus.last_mut() {
                m.preview = preview;
            }
        }
    }

    fn edit_playlist(&mut self, index: usize, edit: Edit) {
        let Some(menu) = self.ui.menus.last_mut() else { return };
        let MenuKind::Playlist(items) = &menu.kind else { return };
        let play = matches!(edit, Edit::Play);
        match playlist::apply(&self.engine, items, index, edit) {
            Ok(_) if play => {
                self.ui.menus.pop();
            }
            Ok(cursor) => match playlist::read(&self.engine) {
                Ok(updated) => {
                    // Keys sent together can precede mpv's position and count events.
                    self.media.playlist_count = updated.len();
                    self.media.playlist_pos = playlist::position(&self.engine);
                    menu.cursor = cursor.min(updated.len() - 1);
                    menu.kind = MenuKind::Playlist(updated.into());
                }
                Err(e) => {
                    self.ui.menus.pop();
                    self.say(Tone::Error, e);
                }
            },
            Err(e) => self.say(Tone::Error, e),
        }
    }

    fn pick_episode(&mut self, ep: String) {
        if self.ctx.episode.as_ref() != Some(&ep) {
            self.episode_pick = Some(ep);
            self.end = Some((EndKind::Episode, None));
        }
    }

    /// Act on a menu row. `dir` is -1/+1 for adjustable values, 0 for Enter.
    pub fn menu_activate(&mut self, row: usize, dir: i32, io: &mut Io<'_>) {
        let Some(menu) = self.ui.menus.last().cloned() else {
            return;
        };
        let rows = ui::menu_rows(self, &menu.kind);
        if menu.kind == MenuKind::Dialogue {
            if !self.dialogue_is_current() {
                self.ui.menus.pop();
                self.say(Tone::Info, "Subtitle track changed");
            } else if let Some(t) = self.nav.cue(row).map(|c| c.start) {
                self.ui.menus.pop();
                self.seek_to(t + self.subtitle_delay());
            }
            return;
        }
        let Some(r) = rows.get(row) else { return };
        let up = dir >= 0;
        match r.action.clone() {
            ui::RowAction::None => {}
            ui::RowAction::Track(slot, id) => self.set_track(slot, id),
            ui::RowAction::Second => self.cycle_track(Slot::Second, up),
            ui::RowAction::SubScale => {
                let v = self.settings.subtitles.scale + if up { 0.1 } else { -0.1 };
                self.settings.subtitles.scale = (v.clamp(0.3, 3.0) * 10.0).round() / 10.0;
                self.fit_captions();
                self.remember("subtitles.scale", |s| &mut s.subtitles.scale);
            }
            ui::RowAction::SubPos => {
                let cur = self.settings.subtitles.position.unwrap_or(100.0);
                let v = (cur + if up { 2.0 } else { -2.0 }).clamp(0.0, 150.0);
                // Back at the bottom, captions follow the controls again.
                self.settings.subtitles.position = (v != 100.0).then_some(v);
                self.set_prop("sub-pos", format!("{v}"));
                self.ui.subtitle_position = v as u32;
                self.remember("subtitles.position", |s| &mut s.subtitles.position);
            }
            ui::RowAction::SubDelay => {
                let s = self.settings.playback.sub_delay_step;
                self.set_sub_delay(self.subtitle_delay() + if up { s } else { -s });
            }
            ui::RowAction::SubStyle => {
                self.settings.subtitles.keep_ass_style = !self.settings.subtitles.keep_ass_style;
                let v = if self.settings.subtitles.keep_ass_style {
                    "no"
                } else {
                    "force"
                };
                self.set_prop("sub-ass-override", v.into());
                self.remember("subtitles.keep_ass_style", |s| &mut s.subtitles.keep_ass_style);
            }
            ui::RowAction::Speed => {
                let s = self.settings.playback.speed_step;
                self.set_speed(self.speed() + if up { s } else { -s });
            }
            ui::RowAction::Language(slot) => {
                // Cycle the preferred language through those on offer.
                let mut langs: Vec<String> = self
                    .media
                    .tracks
                    .iter()
                    .filter(|t| t.kind == slot.kind() && !t.lang.is_empty())
                    .map(|t| t.lang.clone())
                    .collect();
                let mut seen = HashSet::new();
                langs.retain(|lang| seen.insert(lang.clone()));
                // An empty preference is automatic: the file's default.
                langs.push(String::new());
                if langs.len() == 1 {
                    self.say(Tone::Info, "No tagged languages");
                } else {
                    let field = if slot == Slot::Audio {
                        &mut self.settings.playback.audio_lang
                    } else {
                        &mut self.settings.playback.sub_lang
                    };
                    let next = if up { 1 } else { langs.len() - 1 };
                    let pos = langs
                        .iter()
                        .position(|l| l == field)
                        .map_or(0, |p| (p + next) % langs.len());
                    *field = langs[pos].clone();
                    let value = field.clone();
                    if !value.is_empty() {
                        let _ = self.pick_track(slot, &TrackPick::Lang(value.clone()));
                    }
                    if slot == Slot::Audio {
                        self.set_prop("alang", value);
                        self.remember("playback.audio_lang", |s| &mut s.playback.audio_lang);
                    } else {
                        self.set_prop("slang", value);
                        self.remember("playback.sub_lang", |s| &mut s.playback.sub_lang);
                    }
                }
            }
            ui::RowAction::Quality => self.open(MenuKind::Quality),
            ui::RowAction::PickQuality(label) => {
                let current = self.ctx.qualities.iter().find(|q| q.1).map(|q| q.0.clone());
                if current.as_deref() == Some(label.as_str()) {
                    self.ui.menus.pop();
                } else {
                    self.quality_pick = Some(label);
                    self.end = Some((EndKind::Quality, None));
                }
            }
            ui::RowAction::AutoSkip(kind) => {
                // The row shows the caller's choice and the viewer's together; turning it
                // off clears both, turning it on is the viewer's own setting.
                if self.auto_skips(&kind) {
                    self.settings.playback.auto_skip.retain(|k| *k != kind);
                    self.ctx.auto_skip.retain(|k| *k != kind);
                } else {
                    self.settings.playback.auto_skip.push(kind);
                }
                self.remember("playback.auto_skip", |s| &mut s.playback.auto_skip);
            }
            ui::RowAction::PlayItem => self.edit_playlist(row, Edit::Play),
            ui::RowAction::Episode(ep) => {
                self.ui.menus.pop();
                self.pick_episode(ep);
            }
            ui::RowAction::Theme => self.open(MenuKind::Themes),
            ui::RowAction::PickTheme => match self.theme_choice(row) {
                Ok((theme, overrides)) => {
                    self.settings.theme = theme;
                    self.ui.menus.pop();
                    // A saved pick lives in the file; any other stays an
                    // override so that reloading keeps it for the run.
                    if self.save("theme.name").is_some() {
                        self.overrides.retain(|o| !o.starts_with("theme.name="));
                    } else {
                        self.overrides = overrides;
                    }
                }
                Err(e) => self.say(Tone::Error, e),
            },
            ui::RowAction::Glyphs => {
                self.settings.ui.glyphs = match self.settings.ui.glyphs {
                    config::Glyphs::Unicode => config::Glyphs::Ascii,
                    config::Glyphs::Ascii => config::Glyphs::Unicode,
                };
                self.remember("ui.glyphs", |s| &mut s.ui.glyphs);
            }
            ui::RowAction::Controls => {
                let all = [Controls::OnInput, Controls::Always, Controls::Hidden];
                let next = if up { 1 } else { all.len() - 1 };
                let at = all.iter().position(|c| *c == self.settings.ui.controls);
                self.settings.ui.controls = all[(at.unwrap_or(0) + next) % all.len()];
                self.remember("ui.controls", |s| &mut s.ui.controls);
            }
            ui::RowAction::Thumbnails => {
                self.settings.ui.thumbnails = !self.settings.ui.thumbnails;
                if !self.settings.ui.thumbnails {
                    self.previews.close();
                }
                self.remember("ui.thumbnails", |s| &mut s.ui.thumbnails);
            }
            ui::RowAction::FullTerminal => {
                self.toggle_full(io);
                self.settings.ui.full_terminal = self.ui.full_terminal;
                self.remember("ui.full_terminal", |s| &mut s.ui.full_terminal);
            }
            ui::RowAction::Stats => self.open(MenuKind::Stats),
        }
        if let Some(m) = self.ui.menus.last_mut()
            && m.kind == menu.kind
        {
            m.cursor = row;
        }
    }

    fn suspend(&mut self, io: &mut Io<'_>) {
        let was_paused = self.paused();
        let _ = self.engine.command(&["set", "pause", "yes"]);
        let written = io.writer.hold();
        if written {
            io.writer.settle(io.tty);
        }
        let left = written && io.session.suspend().is_ok();
        if left {
            let mut asked;
            loop {
                asked = Instant::now();
                term::stop_job();
                let stopped = asked.elapsed() > Duration::from_millis(5);
                // A signal sent meanwhile arrives together with the wake-up.
                std::thread::sleep(Duration::from_millis(20));
                // `bg` wakes the player too, but the screen is still the shell's.
                let ended = io.signals.end.load(Ordering::SeqCst);
                if ended || !stopped || !term::in_background(io.tty) {
                    break;
                }
            }
            if io.signals.end.load(Ordering::SeqCst) || io.session.resume().is_err() {
                // Ended while stopped, or the shell is gone: the screen is
                // someone else's now. The writer stays on hold.
                term::ignore_background_stops();
                self.end.get_or_insert((EndKind::Cancelled, None));
                return;
            }
            if asked.elapsed() < Duration::from_millis(120) {
                self.say(Tone::Info, "No shell to return to");
            }
        } else {
            self.say(Tone::Error, "The terminal is not taking output");
        }
        io.writer.release();
        self.redraw_clip();
        self.ui.wave_shown = None;
        io.renderer.redraw();
        // One that waits for its first picture starts with that.
        if self.held.is_none() {
            let _ = self
                .engine
                .command(&["set", "pause", if was_paused { "yes" } else { "no" }]);
        }
        // Not `clear`: it asks for the cursor position through stdout, which
        // may be a file or a caller's pipe.
        if let Ok(area) = io.terminal.size() {
            let _ = io
                .terminal
                .resize(ratatui::layout::Rect::from((ratatui::layout::Position::ORIGIN, area)));
        }
        self.refresh_layout(io);
    }

    // ---- mouse -----------------------------------------------------------

    fn on_mouse(&mut self, m: MouseEvent, io: &mut Io<'_>) -> bool {
        if !self.settings.ui.mouse || self.leaving.is_some() {
            return false;
        }
        if self.ui.clip.is_some() {
            return self.clip_mouse(m);
        }
        if self.ui.precision.is_some() {
            if matches!(m.kind, MouseEventKind::Moved) {
                return false;
            }
            self.close_precision(io);
            return true;
        }
        if !matches!(m.kind, MouseEventKind::Moved) {
            self.nav.prefix = None;
            // Like a key it ends the wait for a line.
            if !matches!(m.kind, MouseEventKind::Up(_)) && self.dialogue.take().is_some() {
                self.ui.message = None;
            }
        }
        let (col, row) = (m.column, m.row);
        let was_visible = self.controls_visible(Instant::now());
        self.ui.hover = Some((col, row));
        self.reveal();
        let hit = self.ui.layout.hit(col, row);
        match m.kind {
            MouseEventKind::Moved => {
                self.update_thumb(hit.as_ref(), col, io);
                // A mouse move over video only matters when it reveals controls.
                !was_visible
                    || matches!(hit, Some(Hit::Timeline) | Some(Hit::Button(_)) | Some(Hit::MenuRow(_)))
                    || self.ui.layout.hover_tip.is_some()
            }
            MouseEventKind::Down(MouseButton::Left) => {
                match hit {
                    Some(Hit::Timeline) => {
                        if let Some(t) = self.ui.layout.time_at(col, self.media.duration)
                            && self.media.can_seek()
                        {
                            self.ui.scrub = Some(Scrub {
                                origin: self.shown_time(),
                                target: t,
                                last_sent: None,
                            });
                        }
                    }
                    Some(Hit::Button(id)) => self.run_action(id, io),
                    Some(Hit::Skip) => self.skip(),
                    Some(Hit::MenuRow(i)) => {
                        if let Some(menu) = self.ui.menus.last_mut() {
                            menu.cursor = i;
                        }
                        self.menu_activate(i, 0, io);
                    }
                    Some(Hit::MenuBack) => {
                        self.ui.menus.pop();
                    }
                    Some(Hit::Panel | Hit::ClipEnd(_) | Hit::ClipStrip) => {}
                    Some(Hit::Video) | None => {
                        if !self.ui.menus.is_empty() || self.ui.prompt.is_some() {
                            self.ui.menus.clear();
                            self.ui.prompt = None;
                        } else {
                            let double = self.ui.last_click.is_some_and(|(t, c, r)| {
                                t.elapsed() < Duration::from_millis(350) && c == col && r == row
                            });
                            if double {
                                // The first click paused; undo it and go full.
                                self.async_cmd(&["cycle", "pause"]);
                                self.toggle_full(io);
                                self.ui.last_click = None;
                            } else {
                                self.async_cmd(&["cycle", "pause"]);
                                self.ui.last_click = Some((Instant::now(), col, row));
                            }
                        }
                    }
                }
                true
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.ui.scrub.is_some() {
                    if let Some(t) = self.ui.layout.time_at(col, self.media.duration) {
                        let now = Instant::now();
                        let send = self
                            .ui
                            .scrub
                            .and_then(|s| s.last_sent)
                            .is_none_or(|l| now.duration_since(l) > Duration::from_millis(90));
                        if send {
                            self.replaying = None;
                            self.async_cmd(&["seek", &format!("{t:.3}"), "absolute+keyframes"]);
                        }
                        let last_sent = if send {
                            Some(now)
                        } else {
                            self.ui.scrub.and_then(|s| s.last_sent)
                        };
                        if let Some(scrub) = &mut self.ui.scrub {
                            scrub.target = t;
                            scrub.last_sent = last_sent;
                        }
                    }
                    self.update_thumb(Some(&Hit::Timeline), col, io);
                }
                true
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(s) = self.ui.scrub.take() {
                    // The button can come up in a column no drag reported.
                    let at = self.ui.layout.time_at(col, self.media.duration).unwrap_or(s.target);
                    let settled = self.media.duration.map_or(at, |d| at.min((d - 0.5).max(0.0)));
                    self.move_to(settled, Motion::Jump, s.origin);
                }
                true
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = matches!(m.kind, MouseEventKind::ScrollUp);
                match hit {
                    Some(Hit::MenuRow(_)) | Some(Hit::Panel) | Some(Hit::MenuBack) => self.scroll_menu(up),
                    Some(Hit::Timeline) => self.seek_by(if up {
                        self.settings.playback.seek
                    } else {
                        -self.settings.playback.seek
                    }),
                    _ => self.run_action(if up { ActionId::VolumeUp } else { ActionId::VolumeDown }, io),
                }
                true
            }
            _ => false,
        }
    }

    // ---- thumbnails ------------------------------------------------------

    fn update_thumb(&mut self, hit: Option<&Hit>, col: u16, io: &mut Io<'_>) {
        let over = self.ui.menus.is_empty()
            && self.ui.prompt.is_none()
            && matches!(hit, Some(Hit::Timeline))
            && self.settings.ui.thumbnails
            && self.media.can_seek();
        let time = if over {
            self.ui.layout.time_at(col, self.media.duration)
        } else {
            None
        };
        match time {
            Some(t) => {
                // Quantize so small moves reuse the picture in flight.
                let dur = self.media.duration.unwrap_or(1.0);
                let q = (dur / 400.0).max(1.0);
                let t = self.ui.precision.map_or_else(|| (t / q).round() * q, |p| p.cursor);
                // The picture goes along with the pointer until the next one
                // is there. One from too far away would show another scene.
                if self.ui.thumb_shown.is_some_and(|(shown, _)| self.far(t, shown)) {
                    self.ui.thumb_shown = None;
                    io.writer.remove(&[render::THUMB_ID]);
                }
                self.ask_preview(t);
            }
            None => {
                let requested = self.ui.thumb_asked.take();
                let shown = self.ui.thumb_shown.take();
                if requested.is_some() || shown.is_some() {
                    if let Some(w) = &self.previews.worker {
                        w.cancel();
                    }
                    io.writer.remove(&[render::THUMB_ID]);
                }
            }
        }
    }

    /// Whether two times lie further apart on the timeline than half a preview.
    fn far(&self, a: f64, b: f64) -> bool {
        let film = self.media.duration.unwrap_or(1.0);
        let width = f64::from(ui::thumb_size(self).0) / f64::from(self.ui.size.cell_w());
        let span = self.ui.precision.map_or(film, |p| p.window(film).1);
        let bar = self.ui.layout.bar.map_or(1.0, |bar| f64::from(bar.width));
        (a - b).abs() / span * bar > width / 2.0
    }

    /// Bring the preview to the cursor.
    fn follow_cursor(&mut self, io: &mut Io<'_>) {
        let (width, height) = ui::thumb_size(self);
        let place = ui::thumb_place(self, width, height);
        if let (Some((_, at)), Some(place)) = (&mut self.ui.thumb_shown, place)
            && *at != place
        {
            *at = place;
            io.writer.place(render::THUMB_ID, place, THUMB_Z);
        }
    }

    /// Ask once for the picture at `time`, in the shape the film has now.
    fn ask_preview(&mut self, time: f64) {
        let size = ui::thumb_size(self);
        if self.ui.thumb_asked == Some((time, size)) {
            return;
        }
        let exact = self.ui.precision.is_some();
        let Some(thumbs) = self.preview_worker() else { return };
        thumbs.request(Ask {
            time,
            size,
            exact,
            what: What::Preview,
        });
        self.ui.thumb_asked = Some((time, size));
    }

    /// The decoder for the item playing now, started on demand.
    fn preview_worker(&mut self) -> Option<&Thumbnailer> {
        let path = self.media.path.clone();
        // An item that is still opening may yet be refused.
        if !self.media.ready() || path.is_empty() || path == "-" || path.starts_with("fd://") {
            return None;
        }
        if self.previews.worker.is_none() || self.previews.source != path {
            self.previews.close();
            self.previews.worker = Some(self.decoder(false)?);
            self.previews.source = path;
        } else if self.ui.thumb_asked.is_none() && self.previews.worker.as_ref().is_some_and(Thumbnailer::ended) {
            // Its server may be back by the time the cursor is.
            self.previews.worker = Some(self.decoder(false)?);
        }
        self.previews.worker.as_ref()
    }

    fn decoder(&self, fine: bool) -> Option<Thumbnailer> {
        let path = self.media.path.clone();
        let rules = self.rules.again(&self.engine, &path)?;
        let p = &self.previews;
        let (options, headers) = (p.options.clone(), self.ctx.headers.clone());
        Thumbnailer::spawn(path, options, headers, rules, fine, p.tx.clone()).ok()
    }

    fn show_thumb(&mut self, t: Thumb, io: &mut Io<'_>) {
        // A picture from the previous item's decoder is stale.
        if t.source != self.previews.source {
            return;
        }
        let Ask {
            time,
            size: (width, height),
            ..
        } = t.ask;
        let Some((asked, size)) = self.ui.thumb_asked else {
            return;
        };
        if size != t.ask.size || t.ask.what != What::Preview || self.far(asked, time) {
            return;
        }
        // It can be there before the first draw with the cursor in it.
        if self.ui.layout.hover_tip.is_none() {
            self.relayout(Instant::now());
        }
        let Some(place) = ui::thumb_place(self, width, height) else {
            return;
        };
        self.ui.thumb_shown = Some((time, place));
        let frame = Frame {
            width,
            height,
            pixels: FramePixels::Bytes(t.pixels),
            place,
            stretch: None,
            png: None,
            z: THUMB_Z,
            image_id: render::THUMB_ID,
            transient: self.ui.screen.transient,
        };
        io.writer.frames().put(frame);
    }

    // ---- drawing ---------------------------------------------------------

    fn relayout(&mut self, now: Instant) {
        self.ui.layout = ui::layout(self, now);
        // The keyboard moves rows by keeping the focus in view; the wheel
        // starts from where that left them.
        if let Some(menu) = self.ui.menus.last_mut()
            && self.ui.layout.menu.is_some()
        {
            menu.scroll = self.ui.layout.menu_first;
        }
    }

    fn refresh_layout(&mut self, io: &mut Io<'_>) {
        if let Ok(s) = term::size(io.tty) {
            if s != self.ui.size {
                self.ui.hover = None;
                self.update_thumb(None, 0, io);
                self.redraw_clip();
                self.ui.wave_shown = None;
            }
            self.ui.size = s;
        }
        self.relayout(Instant::now());
        self.update_target(io);
    }

    fn update_target(&self, io: &mut Io<'_>) {
        let v = self.ui.layout.video_px;
        let hidden = self.ui.clip.as_ref().is_some_and(|clip| !clip.playing);
        io.writer.film(!hidden);
        io.renderer.set_target(Target {
            width: v.2,
            height: v.3,
            place: ui::pixel_place(self.ui.size, v.0, v.1),
            cell: (self.ui.size.cell_w(), self.ui.size.cell_h()),
            visible: !hidden && v.2 > 0 && v.3 > 0,
        });
    }

    /// Whether an mpv option decides how large the captions are.
    fn caption_size_given(&self) -> bool {
        ["sub-scale", "sub-font-size"].iter().any(|name| {
            self.settings.engine.options.contains_key(*name) || self.ctx.options.iter().any(|(key, _)| key == name)
        })
    }

    /// Captions shrink with the picture. Where they would end up smaller than
    /// the text around it, or too coarse to read on a slow link, they grow.
    /// What the settings say counts from there.
    fn fit_captions(&mut self) {
        // mpv draws a line 38 units high where the picture has 720.
        let line = |height: u32| 38.0 * f64::from(height) / 720.0;
        let (shown, sent) = (
            self.ui.layout.video_px.3,
            self.renderer_stats.size.load(Ordering::Relaxed) as u32,
        );
        let cell = 1.25 * f64::from(self.ui.size.cell_h());
        let mut grown: f64 = 1.0;
        if !self.caption_size_given() {
            for (least, height) in [(cell, shown), (16.0, sent)] {
                if height > 0 {
                    grown = grown.max(least / line(height));
                }
            }
        }
        let scale = (self.settings.subtitles.scale * grown.min(3.0) * 100.0).round() / 100.0;
        if scale != self.ui.caption_scale {
            self.ui.caption_scale = scale;
            self.set_prop("sub-scale", format!("{scale}"));
        }
    }

    /// Bring the swell of the timeline to the cursor. Returns whether it is
    /// still on its way.
    fn draw_wave(&mut self, now: Instant, io: &mut Io<'_>) -> bool {
        let waves = self.settings.ui.glyphs == config::Glyphs::Unicode && !self.ui.no_color;
        let cell = (self.ui.size.cell_w(), self.ui.size.cell_h());
        let mut moves = false;
        let mut swell = None;
        match self.ui.layout.bar.filter(|_| waves) {
            Some(bar) => {
                moves = self.ui.wave.step(self.ui.layout.cursor, now);
                if !self.ui.wave.at_rest() {
                    let line = ui::line_colours(self);
                    swell = self.ui.wave.picture(&line, cell).map(|swell| (bar, swell));
                }
            }
            None => self.ui.wave = Default::default(),
        }
        if swell == self.ui.wave_shown {
            return moves;
        }
        let Some((bar, picture)) = &swell else {
            self.ui.wave_shown = None;
            io.writer.remove(&[render::WAVE_ID]);
            return moves;
        };
        io.writer.frames().put(Frame {
            width: picture.size.0,
            height: picture.size.1,
            pixels: FramePixels::Clear(picture.rgba.clone()),
            place: kitty::Placement {
                col: bar.x + picture.cell as u16,
                row: bar.y,
                ..Default::default()
            },
            stretch: None,
            png: None,
            // Under the letters and the play head.
            z: -1,
            image_id: render::WAVE_ID,
            transient: false,
        });
        self.ui.wave_shown = swell;
        moves
    }

    /// Returns whether the wave on the timeline is still moving.
    fn draw(&mut self, io: &mut Io<'_>) -> anyhow::Result<bool> {
        let now = Instant::now();
        // A preview belongs to the visible timeline; it goes when that hides.
        if !self.controls_visible(now) || self.ui.prompt.is_some() || !self.ui.menus.is_empty() {
            self.ui.hover = None;
            self.update_thumb(None, 0, io);
        }
        // The preview target is computed here so Enter commits what was shown.
        self.ui.prompt_target = self
            .ui
            .prompt
            .as_ref()
            .filter(|_| !self.ui.searching)
            .and_then(|ed| Some((ed.text.clone(), self.preview(&ed.text).ok()?.1?)));
        self.relayout(now);
        if self.settle_clip(io) {
            self.relayout(now);
        }
        if self.ui.precision.is_some() {
            let before = self.ui.thumb_asked.is_some();
            self.update_thumb(self.ui.layout.bar.map(|_| Hit::Timeline).as_ref(), 0, io);
            // The captions make room for the preview from its first moment on.
            if self.ui.thumb_asked.is_some() != before {
                self.relayout(now);
            }
        }
        let moves = self.draw_wave(now, io);
        self.fit_captions();
        // Respect explicit placement and authored ASS styling. Move only
        // default text captions, without changing the video viewport.
        if self.settings.subtitles.position.is_none()
            && !self.settings.engine.options.contains_key("sub-pos")
            && !self.ctx.options.iter().any(|(key, _)| key == "sub-pos")
        {
            // Its lines keep off the lower edge, by about 5 percent of the
            // height at their usual size. Pictures of lines may go down to it.
            let margin = "sub-margin-y";
            let own = self.settings.engine.options.contains_key(margin)
                || self.ctx.options.iter().any(|(key, _)| key == margin);
            let pictures = self.media.track(Slot::Subtitles).is_some_and(Track::pictures);
            let free = if own || pictures {
                0.0
            } else {
                4.0 * self.ui.caption_scale.min(1.0)
            };
            let position = self.ui.layout.subtitle_position(free as u32);
            if position != self.ui.subtitle_position {
                self.ui.subtitle_position = position;
                self.set_prop("sub-pos", position.to_string());
            }
        }
        self.update_target(io);
        self.follow_cursor(io);
        let app = &*self;
        io.terminal.draw(|f| ui::draw(f, app, &app.ui.layout))?;
        Ok(moves)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_is_what_takes_longer_than_half_a_second() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut m = Media::default();
        assert!(m.waiting(at(0)), "nothing is open yet");
        m.loaded = true;
        assert!(!m.waiting(at(0)));
        // A held key: one seek after another, each with its picture.
        m.seeking = Some(at(0));
        for landed in [300, 600, 900, 1200] {
            assert!(!m.waiting(at(landed)), "at {landed}");
            m.landed(at(landed));
        }
        assert!(m.waiting(at(1700)));
        m.seeking = None;
        m.landed(at(1800));
        assert!(m.seeking.is_none() && !m.waiting(at(5000)));
        // The next item of a list.
        m.opening = Some(at(6000));
        assert!(!m.waiting(at(6400)) && m.waiting(at(6500)));
    }

    #[test]
    fn key_names_match_binding_names() {
        let k = |code, m| KeyEvent::new(code, m);
        assert_eq!(key_name(&k(KeyCode::Char(' '), KeyModifiers::NONE)).unwrap(), "space");
        assert_eq!(key_name(&k(KeyCode::Char('H'), KeyModifiers::SHIFT)).unwrap(), "H");
        assert_eq!(key_name(&k(KeyCode::Left, KeyModifiers::SHIFT)).unwrap(), "shift-left");
        assert_eq!(
            key_name(&k(KeyCode::Char('C'), KeyModifiers::CONTROL)).unwrap(),
            "ctrl-c"
        );
        let all = KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT | KeyModifiers::SUPER;
        for (key, name) in [
            (k(KeyCode::Char('q'), KeyModifiers::SUPER), "super-q"),
            (
                k(KeyCode::Char('a'), KeyModifiers::CONTROL | KeyModifiers::ALT),
                "ctrl-alt-a",
            ),
            (
                k(KeyCode::Char('1'), KeyModifiers::SHIFT | KeyModifiers::ALT),
                "alt-shift-1",
            ),
            (k(KeyCode::Up, all), "super-ctrl-alt-shift-up"),
        ] {
            assert_eq!(key_name(&key).unwrap(), name);
        }
        assert_eq!(key_name(&k(KeyCode::Tab, KeyModifiers::NONE)).unwrap(), "tab");
    }

    #[test]
    fn skip_actions_keep_custom_titles_and_one_verb() {
        assert_eq!(skip_label("ending", "Ending"), "Skip ending");
        assert_eq!(skip_label("opening", ""), "Skip opening");
        assert_eq!(skip_label("opening", "Skip intro"), "Skip intro");
        assert_eq!(skip_label("recap", "Last week"), "Skip Last week");
    }

    #[test]
    fn chapter_titles_become_skip_kinds() {
        assert_eq!(skip_kind("Opening"), Some("opening"));
        assert_eq!(skip_kind("OP"), Some("opening"));
        for (title, kind) in [
            ("Chapter 2 OP2", Some("opening")),
            ("[ED] Song", Some("ending")),
            ("Next Episode: Fire", Some("preview")),
            ("Grand Opera", None),
            ("The Options", None),
            ("Special Edition", None),
            ("Edward's Cut", None),
            ("Meet Ed's Friends", None),
        ] {
            assert_eq!(skip_kind(title), kind, "{title}");
        }
        assert_eq!(skip_kind("Ending Credits"), Some("ending"));
        assert_eq!(skip_kind("Part A"), None);
        assert_eq!(skip_kind("Episode"), None);
    }
}
