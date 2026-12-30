//! A playback session from the first query to the restored terminal.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossterm::event::Event as TermEvent;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;

use super::keys::key_name;
use super::{App, AppEvent, Context, Held, Io, Last, Previews, Tone};
use crate::config::{self, Settings};
use crate::engine::Engine;
use crate::input::{Heard, Input, Listener};
use crate::kitty;
use crate::link::Link;
use crate::opening::{self, Extra, Rules};
use crate::playlist;
use crate::render::Renderer;
use crate::save::Saving;
use crate::session::{EndKind, Outcome};
use crate::term::{self, TextSink};
use crate::watch::Left;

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
    // mpv begins with the top of its list once it is up, whatever it was told
    // before. Those above the film to begin with join when it has begun.
    let load = |i: usize, place: &[&str]| {
        let source = opening::source(&ctx.sources[i], ctx.is_session());
        mpv.command(&[&["loadfile", &source], place].concat())
            .map_err(|e| anyhow::anyhow!("{e}"))
    };
    let first = ctx.queue_start.unwrap_or(0);
    for i in first..ctx.sources.len() {
        load(i, if i == first { &["replace"] } else { &["append"] })?;
    }
    if first > 0 {
        let asked = Instant::now();
        while playlist::playing(&mpv).is_none() && asked.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    for i in 0..first {
        load(i, &["insert-at", &i.to_string()])?;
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
    // Nobody wants to hear of those they stopped themselves.
    let stopped: Vec<bool> = pictures.iter().map(Saving::given_up).collect();
    for picture in &pictures {
        picture.give_up();
    }
    let mut unsaved: Vec<String> = app.ctx.store.iter().map(|_| queue.into()).collect();
    unsaved.extend((!app.unconfirmed.is_empty()).then(|| setting.into()));
    let wanted = pictures.iter().zip(&stopped).filter(|(_, stopped)| !**stopped);
    unsaved.extend(wanted.map(|(p, _)| p.whole.clone()));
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
    for (picture, stopped) in pictures.into_iter().zip(stopped) {
        let name = picture.whole.clone();
        let lost = picture.end().err().filter(|_| !stopped);
        settled(&name, lost.map(|_| format!("not saved: {name}")));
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
    file.write_all(include_bytes!("../lines.glsl"))?;
    let path = format!("/proc/self/fd/{}", file.as_raw_fd());
    mpv.command(&["change-list", "glsl-shaders", "append", &path])?;
    Ok(file)
}

/// The mpv options the settings decide, unset where they leave mpv's own.
pub(super) fn player_options(s: &Settings) -> [(&'static str, Option<String>); 9] {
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

/// The caller's captions, and sound that is on this machine when the source is
/// not, or the other way round, or that needs limits of its own. The first of
/// each plays when nothing else was chosen.
pub(super) fn extras(ctx: &mut Context, settings: &Settings) -> Vec<Extra> {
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

pub(super) fn captions_name(captions: &crate::session::SubFile) -> String {
    let names = [&captions.title, &captions.lang];
    match names.into_iter().find(|name| !name.is_empty()) {
        Some(name) => crate::text::clean(name),
        None => crate::text::address_name(&captions.path),
    }
}
