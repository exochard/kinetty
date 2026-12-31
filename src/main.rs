//! kinetty: video inside the terminal, decoded by libmpv and drawn
//! with the Kitty graphics protocol. See ARCHITECTURE.md for the map.

mod actions;
mod app;
mod clip;
mod command;
mod config;
mod cues;
mod dialogue;
mod disk;
mod engine;
#[cfg(test)]
mod fuzz;
mod gl;
mod halo;
mod input;
mod inspector;
mod kitty;
mod link;
mod mpv;
mod navigation;
mod opening;
mod playlist;
mod png;
mod recent;
mod render;
mod save;
mod schedule;
mod session;
mod term;
mod text;
mod thumbs;
mod timeline;
mod ui;
mod watch;
mod wave;

use std::ffi::OsString;
use std::io::IsTerminal;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;

#[derive(Parser, Debug)]
#[command(name = "kinetty", version, about = "Play video inside the terminal")]
struct Cli {
    /// Files, URLs or playlists to play; `-` reads standard input.
    media: Vec<OsString>,
    /// Reopen the last local queue at the playing item.
    #[arg(long, conflicts_with_all = ["session","media","no_history"])]
    resume: bool,
    /// List the films played before, or play one by its number or a part of its name.
    #[arg(short, long, value_name = "FILM", num_args = 0..)]
    #[arg(conflicts_with_all = ["session", "media", "resume", "no_history"])]
    recent: Option<Vec<OsString>>,
    /// Print the films `-r` can play, for the completion of a shell.
    #[arg(long, exclusive = true, hide = true)]
    complete_recent: bool,
    /// Play without reading or updating local history.
    #[arg(long, conflicts_with = "session")]
    no_history: bool,
    /// Play the session a caller described in a private manifest (contract 1).
    #[arg(long, value_name = "MANIFEST", conflicts_with = "media")]
    session: Option<PathBuf>,
    /// Print the caller contract and features as JSON, then exit.
    #[arg(long)]
    capabilities: bool,
    /// Print saved marks for a local file as JSON without starting playback.
    #[arg(long, exclusive = true, value_name = "FILE")]
    list_marks: Option<OsString>,
    /// Settings profile to use.
    #[arg(long)]
    profile: Option<String>,
    /// Settings file instead of the default one.
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Override a setting for this run, for example ui.glyphs=ascii.
    #[arg(long = "set", value_name = "KEY=VALUE")]
    set: Vec<String>,
    /// Print the effective settings and where each came from.
    #[arg(long)]
    print_config: bool,
    /// Print a sample settings file built from the defaults.
    #[arg(long)]
    sample_config: bool,
    /// Check the terminal and the engine without playing anything.
    #[arg(long)]
    check: bool,
    /// Print shareable config, libmpv and terminal checks without opening media.
    #[arg(long, exclusive = true)]
    report: bool,
    /// Start position, in seconds or [h:]m:s.
    #[arg(long)]
    start: Option<String>,
    /// Title to show instead of the media's own.
    #[arg(long)]
    title: Option<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let media = cli.media.iter().map(|media| text::from_bytes(media.as_bytes()));
    media.for_each(|media| text::given(&media));
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            text::complain(&format!("{e:#}"));
            ExitCode::from(1)
        }
    }
}

fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let prints = cli.report || cli.check || cli.capabilities || cli.sample_config || cli.print_config;
    if prints || cli.list_marks.is_some() || cli.complete_recent {
        end_with_the_pipe();
    }
    if cli.complete_recent {
        return recent::complete().map(|()| ExitCode::SUCCESS);
    }
    if let Some(path) = &cli.list_marks {
        let path = text::from_bytes(path.as_bytes());
        anyhow::ensure!(text::to_path(&path).is_file(), "expected a local file");
        let store = watch::Store::new().ok_or_else(|| anyhow::anyhow!("no state directory"))?;
        println!(
            "{}",
            serde_json::json!({"contract":session::CONTRACT,"marks":store.marks(&path)?})
        );
        return Ok(ExitCode::SUCCESS);
    }
    if cli.report {
        println!("kinetty {}", env!("CARGO_PKG_VERSION"));
        println!("session contract {}", session::CONTRACT);
        let valid = config::load(None, &[], None).is_ok();
        println!("config: {}", if valid { "valid" } else { "invalid" });
        let result = check(true).unwrap_or_else(|_| {
            println!("terminal: probe failed");
            ExitCode::FAILURE
        });
        return Ok(if valid { result } else { ExitCode::FAILURE });
    }
    if cli.capabilities {
        println!("{}", session::capabilities());
        return Ok(ExitCode::SUCCESS);
    }
    if cli.sample_config {
        print!("{}", config::sample());
        return Ok(ExitCode::SUCCESS);
    }
    let settings = || config::load(cli.profile.as_deref(), &cli.set, cli.config.as_deref()).map_err(anyhow::Error::msg);
    if cli.print_config {
        print_config(&settings()?);
        return Ok(ExitCode::SUCCESS);
    }
    if cli.check {
        settings()?;
        return check(false);
    }

    let chosen = match &cli.recent {
        None => None,
        Some(words) => {
            let words: Vec<String> = words.iter().map(|w| text::from_bytes(w.as_bytes())).collect();
            match recent::choose(&words.join(" "), &settings().unwrap_or_default())? {
                Ok(film) => Some(film),
                Err(printed) => return Ok(printed),
            }
        }
    };

    // The caller waits for a result file, so from here on every end writes one,
    // and a signal must not end the player before it could.
    let signals = term::Signals::install()?;
    let (manifest, result_path) = match &cli.session {
        None => (None, None),
        Some(path) => match session::Manifest::load(path) {
            Ok(m) => {
                let result = m.result.clone();
                (Some(m), Some(result))
            }
            Err(refusal) => {
                let error = refusal.error.into();
                report_failure(refusal.result.as_deref(), &error);
                return Err(error);
            }
        },
    };
    let play = || {
        let settings = settings()?;
        let ctx = context(&cli, manifest, chosen)?;
        app::run(
            settings,
            ctx,
            &signals,
            cli.config.clone(),
            cli.profile.clone(),
            cli.set.clone(),
        )
    };
    let outcome = caught(play).inspect_err(|e| report_failure(result_path.as_deref(), e))?;
    if let Some(p) = &result_path {
        session::write_result(p, &outcome).map_err(|e| anyhow::anyhow!("could not write the result: {e}"))?;
    }
    if outcome.reason == session::EndKind::Error
        && result_path.is_none()
        && let Some(e) = &outcome.error
    {
        text::complain(e);
    }
    Ok(ExitCode::from(outcome.exit_code()))
}

/// `kinetty --print-config | head` ends as quietly as `cat` does.
fn end_with_the_pipe() {
    // SAFETY: no other thread runs yet, and the default action is valid.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
}

/// Tell the caller why nothing was played.
fn report_failure(result: Option<&std::path::Path>, error: &anyhow::Error) {
    let Some(path) = result else { return };
    let failed = session::Outcome::unplayed(session::EndKind::Error, Some(text::safe(&format!("{error:#}"))));
    if let Err(e) = session::write_result(path, &failed) {
        text::complain(&format!("could not write the result: {e}"));
    }
}

/// What to play: the caller's session, a film from before, the last queue, or
/// what was typed.
fn context(
    cli: &Cli,
    manifest: Option<session::Manifest>,
    chosen: Option<watch::Film>,
) -> anyhow::Result<app::Context> {
    let mut ctx = match (manifest, chosen) {
        (Some(m), _) => {
            if m.source == "-" {
                stdin_holds_media()?;
            }
            app::Context::from_manifest(m).map_err(anyhow::Error::msg)?
        }
        (None, Some(film)) => {
            let listed = (!film.typed).then(|| film.path.clone());
            let mut ctx = app::Context::standalone(vec![film.path]);
            ctx.listed = listed.into_iter().collect();
            ctx
        }
        (None, None) if cli.resume => {
            let queue = watch::resume()?;
            let listed = queue.listed();
            let mut ctx = app::Context::standalone(queue.files);
            ctx.listed = listed;
            ctx.queue_start = Some(queue.index);
            ctx
        }
        (None, None) => {
            if cli.media.is_empty() {
                anyhow::bail!("nothing to play. Give a file, a URL or - for standard input (see --help).");
            }
            if cli.media.iter().any(|m| m == "-") {
                stdin_holds_media()?;
            }
            let media: Vec<String> = cli.media.iter().map(|m| text::from_bytes(m.as_bytes())).collect();
            for m in &media {
                let looks_remote = m.contains("://");
                if m != "-" && !looks_remote && !text::to_path(m).exists() {
                    anyhow::bail!("{m}: no such file");
                }
            }
            app::Context::standalone(media)
        }
    };
    if !cli.no_history && cli.session.is_none() && ctx.sources.iter().all(|s| s != "-" && !s.contains("://")) {
        ctx.store = watch::Store::new();
    }
    if let Some(s) = &cli.start {
        let secs = text::parse_clock(s).ok_or_else(|| anyhow::anyhow!("--start {s}: not a time"))?;
        ctx.start = Some(secs);
    }
    if let Some(t) = &cli.title {
        ctx.title = Some(text::clean(t));
    }
    Ok(ctx)
}

fn stdin_holds_media() -> anyhow::Result<()> {
    if std::io::stdin().is_terminal() {
        anyhow::bail!("`-` reads media from standard input, but standard input is the terminal.");
    }
    Ok(())
}

/// Run the player and turn a panic into an error. Its message would appear on
/// the alternate screen and vanish with it.
fn caught(run: impl FnOnce() -> anyhow::Result<session::Outcome>) -> anyhow::Result<session::Outcome> {
    use std::sync::Mutex;
    static MESSAGE: Mutex<Option<String>> = Mutex::new(None);
    std::panic::set_hook(Box::new(|info| {
        let mut first = MESSAGE.lock().unwrap_or_else(|e| e.into_inner());
        first.get_or_insert_with(|| info.to_string());
    }));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
    let _ = std::panic::take_hook();
    let message = MESSAGE.lock().unwrap_or_else(|e| e.into_inner()).take();
    let message = message.map(|m| text::safe(&format!("internal error: {m}")));
    match (result, message) {
        (Ok(result), None) => result,
        (Ok(Ok(mut outcome)), Some(message)) => {
            let known = outcome.error.as_deref().is_some_and(|e| e != app::PANICKED);
            // Another thread failed while playback went on.
            if known || outcome.reason != session::EndKind::Error {
                text::complain(&message);
            }
            if !known {
                outcome.error = Some(message);
            }
            Ok(outcome)
        }
        (Ok(Err(e)), Some(message)) => Err(e.context(message)),
        (Err(_), message) => anyhow::bail!(message.unwrap_or_else(|| "internal error".into())),
    }
}

fn print_config(s: &config::Settings) {
    println!("# effective settings; keys not listed come from the built-in defaults");
    println!("profile = {:?}", s.profile);
    for (key, origin) in &s.origins {
        println!("{key:<28} from {origin}");
    }
    println!("\n{:#?}\n{:#?}\n{:#?}\n{:#?}", s.ui, s.theme, s.playback, s.subtitles);
    let mut opts: Vec<_> = s.engine.options.keys().collect();
    opts.sort();
    println!("engine options: {opts:?} (values not shown)");
    println!("\nkeys:");
    for spec in actions::ACTIONS {
        println!("  {:<18} {}", spec.name, s.keys.keys_for(spec.id).join(" "));
    }
}

/// Probe what playback needs, without media: the terminal and libmpv.
fn check(report: bool) -> anyhow::Result<ExitCode> {
    let (maj, min) = mpv::client_api_version();
    println!("libmpv client API {maj}.{min}");
    if maj != 2 {
        println!("unsupported libmpv major version {maj}; this build needs 2.x");
        return Ok(ExitCode::from(1));
    }
    let tty = match term::open_tty() {
        Ok(t) => t,
        Err(e) => {
            if report {
                println!("terminal: none");
            } else {
                println!("terminal: none ({e})");
            }
            return Ok(ExitCode::from(1));
        }
    };
    let size = term::size(&tty)?;
    let _sharing = kitty::Sharing::start();
    let signals = term::Signals::install()?;
    let probe = {
        let _session = term::Session::enter(&signals)?;
        let mut t = tty.try_clone()?;
        kitty::probe(&mut t, kitty::allow_shm(), &signals.end)
    };
    if matches!(probe, Err(kitty::ProbeError::Cancelled)) {
        return Ok(ExitCode::from(130));
    }
    println!(
        "terminal: {}x{} cells, {}x{} px",
        size.cols, size.rows, size.px_w, size.px_h
    );
    match probe {
        Ok((t, _)) => {
            println!("graphics: Kitty protocol, {:?} transport", t.transport);
            if size.px_w == 0 || size.px_h == 0 {
                println!("warning: the terminal reports no pixel size; video cannot be scaled");
                return Ok(ExitCode::from(1));
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => {
            if report {
                let reason = match e {
                    kitty::ProbeError::NoAnswer => "no response",
                    kitty::ProbeError::Refused(_) => "unsupported",
                    kitty::ProbeError::Cancelled => "cancelled",
                    kitty::ProbeError::Io(_) => "I/O failure",
                };
                println!("graphics: {reason}");
            } else {
                println!("graphics: {e}");
            }
            if let Some(name) = kitty::multiplexer() {
                println!("{name} does not pass pictures on to the terminal; run kinetty outside {name}");
            }
            Ok(ExitCode::from(1))
        }
    }
}
