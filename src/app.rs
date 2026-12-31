//! The event loop. One thread owns all state: it applies input, engine
//! events and timers, sends commands to mpv and redraws.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossterm::event::{Event as TermEvent, KeyEventKind};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use self::dialogue::UNREAD;
use self::run::captions_name;
use self::settings::list_themes;
use crate::command::{Choice, Command, Editor};
use crate::config::{self, Controls, Settings};
use crate::dialogue::{Source, Then};
use crate::engine::{Chapter, EngineEvent, Slot, Track, TrackKind};
use crate::kitty;
use crate::opening::{self, Rules};
use crate::playlist;
use crate::render::{self, Renderer};
use crate::save::Saving;
use crate::session::{EndKind, Events, Manifest, Outcome, Skip};
use crate::term::{self, Out, TextSink};
use crate::thumbs::{Thumb, Thumbnailer, What};
use crate::timeline::{Motion, PendingSeek, Scrub};
use crate::ui::Layout;

pub use self::run::{PANICKED, run};

mod commands;
mod cutting;
mod dialogue;
mod draw;
pub mod keys;
mod menus;
mod playback;
mod previews;
mod run;
mod saves;
mod seeking;
mod settings;
mod skips;
mod tracks;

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
    /// How far ahead of a picture an exact seek starts, see `engine::early`.
    pub early: f64,
    /// Nominal length of one frame, when the file declares a rate.
    pub frame: Option<f64>,
    pub volume: f64,
    pub mute: bool,
    pub speed: f64,
    pub sub_delay: f64,
    /// Subtitles are kept off the picture, whichever are chosen.
    pub subs_hidden: bool,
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
        let captions = m.sub_files.iter().map(|captions| &captions.path);
        let named = [&m.source].into_iter().chain(&m.audio_files).chain(captions);
        named.for_each(|address| crate::text::given(address));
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
                    title: crate::text::safe(&c.title),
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
    /// What Tab found for the command line that reads so.
    pub choices: Option<(String, Vec<Choice>)>,
    /// The file `:cancel` spoke of when the last key was typed, by its part.
    cancels: Option<std::path::PathBuf>,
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
    pub halo: crate::halo::Halo,
    /// The pictures of it on the screen, as far as that is known.
    halo_shown: Option<Vec<crate::halo::Shade>>,
    /// Text stands on the film.
    on_film: bool,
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
    /// Pictures to draw once mpv has answered this request and all before it.
    stills: Vec<(u64, render::Still)>,
    /// The latest request mpv has answered.
    answered: u64,
    /// Knows the disks that do not answer.
    disk: crate::disk::Disk,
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
    /// Until when the message with that offer stands.
    offer_stands: Option<Instant>,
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
    /// What waits for a track mpv has yet to take.
    later: Option<Then>,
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

/// How soon the text on the film follows a cut.
const CUT: Duration = Duration::from_millis(50);

/// How long the shell's screen may stay without a picture to replace it.
const PATIENCE: Duration = Duration::from_millis(500);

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

/// A setting on its way to the file.
struct Unconfirmed {
    key: &'static str,
    id: u64,
    apply: Box<dyn FnOnce(&mut Settings)>,
}

/// What hiding the subtitles says.
pub const HIDDEN: &str = "Subtitles hidden";

/// How long an error stays, unless a key comes first.
const ERROR_SECS: u64 = 6;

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
            leaving: None,
            likely: RefCell::default(),
            stills: Vec::new(),
            answered: 0,
            disk: Default::default(),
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
                choices: None,
                cancels: None,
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
                halo: Default::default(),
                halo_shown: None,
                on_film: false,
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
            offer_stands: None,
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
            later: None,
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

    pub fn display_title(&self) -> String {
        self.ctx.title.clone().unwrap_or_else(|| self.media.title.clone())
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
            error: error.or_else(|| self.last_error.clone()).map(|e| crate::text::safe(&e)),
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
            let mut wait = schedule.wait(
                Instant::now(),
                self.media.paused,
                self.ui.reveal_until,
                self.ui.message.as_ref().map(|m| m.until),
            );
            if self.ui.on_film && (!self.media.paused || self.ui.halo.follows()) {
                // A cut must not leave the text on a picture it does not suit.
                wait = wait.min(CUT);
            }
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
                if cut || self.hurried || self.wanted_files().next().is_none() {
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
        let mut dirty = self.check_saved() | self.follow_film(now);
        let mut ended = false;
        while let Some(i) = self.saving.iter().position(Saving::done) {
            ended = true;
            let picture = self.saving.remove(i);
            let (name, stopped) = (picture.name.clone(), picture.given_up());
            match picture.end() {
                Ok(size) => {
                    self.say(Tone::Info, format!("Saved {name}  {:.1} MB", size as f64 / 1e6));
                    // Whoever waited for it may be looking at the film.
                    if let Some(m) = &mut self.ui.message {
                        m.until = now + Duration::from_secs(ERROR_SECS);
                    }
                }
                Err(_) if stopped => self.say(Tone::Info, format!("Stopped saving {name}")),
                Err(e) => self.say(Tone::Error, format!("Not saved: {name}: {e}")),
            }
            dirty = true;
        }
        // The file that was not there may be now.
        if ended {
            *self.likely.borrow_mut() = None;
        }
        dirty |= self.follow_saving(ended);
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
                    // What the player cannot read, mpv may still show.
                    Err(_) if self.lines_unlisted(job.then.slot()) && matches!(job.then, Then::Replay { .. }) => {
                        if let Then::Replay { slot, lines, now } = job.then {
                            self.replay_unseen(slot, lines, now);
                        }
                    }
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
        // What took its place before its time puts the offer off.
        let other = |until: &Instant| self.ui.message.as_ref().is_some_and(|m| m.until != *until);
        if let Some(until) = self.offer_stands.take_if(|until| now >= *until || other(until))
            && now < until
        {
            self.offered = None;
        }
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
                unsaved: self.wanted_files().map(|p| p.whole.clone()).collect(),
                parts: self.saving.iter().map(|p| p.part.clone()).collect(),
            };
            *self.last.lock().unwrap_or_else(|e| e.into_inner()) = last;
        }
        dirty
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
            AppEvent::Engine(e) => {
                let dirty = self.on_engine(e, io);
                self.draw_stills(io.renderer);
                dirty
            }
            AppEvent::Thumb(t) if matches!(t.ask.what, What::End(_) | What::Strip(_)) => {
                t.source == self.media.path && self.clip_picture(t)
            }
            AppEvent::Thumb(t) => {
                self.show_thumb(t, io);
                self.ui.layout.cursor.is_some()
            }
            AppEvent::Drawn => {
                self.let_go();
                // What stood on an empty screen stands on the film from now on.
                true
            }
            // The badge counts on where the message does not stand.
            AppEvent::Saved => self.saving_badge().is_some(),
            AppEvent::DialogueRead | AppEvent::NotSaved => false,
        }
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
}
