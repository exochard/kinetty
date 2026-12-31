//! The terminal before, between and after: refusals, signals, job control and what the
//! shell gets back.

use std::io::Write;
use std::os::fd::AsRawFd;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::harness::{
    BIN, LINK, NO_ANSWER, NO_PIXELS, NOISE, PATIENCE, SHELL_JOB, SOURCE, TAKEN, Term, args, clip, manifest,
    more_pictures, scratch, serve, termios, unread, wait_for_trace,
};

#[test]
fn refuses_a_terminal_without_graphics_and_restores_it() {
    let mut t = Term::spawn("nographics", false, &args(&[SOURCE]), Stdio::null(), &[]);
    let before = termios(&t.slave);
    assert_eq!(t.wait_exit(), Some(1));
    let err = t.stderr();
    assert!(err.contains("Kitty graphics"), "{err}");
    assert!(err.contains("windowed player"), "recovery hint missing: {err}");
    assert_eq!(termios(&t.slave), before);
    assert!(!t.output().contains(TAKEN), "the shell's screen was touched");
    assert_eq!(t.stdout(), "");
}

#[test]
fn output_into_a_closed_pipe_ends_quietly() {
    for flag in ["--print-config", "--sample-config", "--capabilities"] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let dir = scratch("closed-pipe");
        let out = Command::new(BIN)
            .arg(flag)
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .stdout(writer)
            .output()
            .unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(out.status.signal(), Some(libc::SIGPIPE), "{flag}: {out:?}");
        assert!(out.stderr.is_empty(), "{flag}: {out:?}");
    }
}

#[test]
fn no_answer_of_the_terminal_reaches_the_shell() {
    // A distant link, and one so slow that a picture takes a while.
    for (link, trip) in [("20 300", 300), ("0.5 400", 400)] {
        let late = Duration::from_millis(trip + 300);
        let env = [
            (LINK, link),
            ("SSH_CONNECTION", "1"),
            (
                SHELL_JOB,
                "\"$0\" \"$@\"; echo STOPPED >/dev/tty; sleep 2; fg >/dev/null",
            ),
        ];
        // Job control needs the shell's stderr on the terminal.
        let media = args(&[NOISE]);
        let mut t = Term::spawn_with_output("answers", true, &media, Stdio::null(), Stdio::piped(), true, &env);
        assert!(t.playing());
        more_pictures(&t, 6);
        t.send(b"\x1a");
        assert!(t.wait_for("STOPPED"));
        std::thread::sleep(late);
        assert_eq!(unread(&t), "", "{link}: stopped");
        // Back in front, it goes on.
        more_pictures(&t, 6);
        t.send(b"q");
        assert_eq!(t.wait_exit(), Some(0));
        std::thread::sleep(late);
        assert_eq!(unread(&t), "", "{link}: closed");
    }
}

#[test]
fn what_is_typed_before_the_terminal_answers_is_heard() {
    let film = clip(30);
    let env = [(LINK, "20 700"), ("SSH_CONNECTION", "1")];
    for (key, code) in [("\x03", 130), ("q", 0)] {
        let mut t = Term::spawn("typed-early", true, &args(&[&film]), Stdio::null(), &env);
        assert!(t.wait_for("\x1b[c"));
        t.send(key.as_bytes());
        assert_eq!(t.wait_exit(), Some(code), "{key:?}");
        std::thread::sleep(Duration::from_millis(900));
        assert_eq!(unread(&t), "", "{key:?}");
    }
}

#[test]
fn plays_quits_and_leaves_the_terminal_as_found() {
    let mut t = Term::spawn("quit", true, &args(&[SOURCE]), Stdio::null(), &[]);
    let before = termios(&t.slave);
    assert!(t.wait_for("\x1b_Ga=T,f=24"), "no frame: {:?}", t.output().get(..300));
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    let out = t.output();
    let tail = &out[out.rfind("\x1b_Ga=d").expect("images deleted on exit")..];
    assert!(tail.contains("\x1b[?1003l") && tail.contains("\x1b[?25h") && tail.ends_with("\x1b[?1049l"));
    assert_eq!(termios(&t.slave), before);
    assert_eq!(t.stdout(), "", "stdout must stay clean for callers");
}

#[test]
fn a_signal_ends_playback_and_restores_the_terminal() {
    let mut t = Term::spawn("signal", true, &args(&[SOURCE]), Stdio::null(), &[]);
    let before = termios(&t.slave);
    assert!(t.playing());
    unsafe { libc::kill(t.child.id() as i32, libc::SIGTERM) };
    assert_eq!(t.wait_exit(), Some(130));
    assert_eq!(termios(&t.slave), before);
    assert!(t.output().ends_with("\x1b[?1049l"));
}

#[test]
fn a_signal_or_ctrl_c_before_the_terminal_answers_restores_it() {
    for (name, extra) in [("play", SOURCE), ("check", "--check")] {
        for stop in ["TERM", "INT", "HUP", "ctrl-c"] {
            let tag = format!("probe-{name}-{stop}");
            let mut t = Term::spawn(&tag, true, &args(&[extra]), Stdio::null(), &[(NO_ANSWER, "1")]);
            let before = termios(&t.slave);
            assert!(t.wait_for("\x1b[c"), "{tag}: no probe");
            let sent = Instant::now();
            let signal = match stop {
                "TERM" => libc::SIGTERM,
                "INT" => libc::SIGINT,
                "HUP" => libc::SIGHUP,
                _ => 0,
            };
            if signal == 0 {
                t.send(b"\x03");
            } else {
                unsafe { libc::kill(t.child.id() as i32, signal) };
            }
            assert_eq!(t.wait_exit(), Some(130), "{tag}");
            assert!(
                sent.elapsed() < Duration::from_millis(1200),
                "{tag} waited for the answer"
            );
            assert_eq!(termios(&t.slave), before, "{tag}");
            assert!(!t.output().contains(TAKEN), "{tag}: the shell's screen was touched");
        }
    }
}

#[test]
fn a_terminal_without_pixel_sizes_is_refused_before_playback() {
    let mut t = Term::spawn("nopixels", true, &args(&[SOURCE]), Stdio::null(), &[(NO_PIXELS, "1")]);
    let before = termios(&t.slave);
    assert_eq!(t.wait_exit(), Some(1));
    let err = t.stderr();
    assert!(err.contains("size in pixels"), "{err}");
    assert_eq!(termios(&t.slave), before);
}

#[test]
fn ctrl_z_without_a_shell_to_resume_it_keeps_playing() {
    let mut t = Term::spawn("ctrlz", true, &args(&[SOURCE]), Stdio::null(), &[]);
    assert!(t.playing());
    t.send(b"\x1a");
    assert!(t.wait_for("\x1b[?1049l"), "did not leave the screen");
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn library_messages_stay_off_the_picture() {
    let spawn = |name: &str, source: &str| {
        let media = args(&[source]);
        Term::spawn_with_output(name, true, &media, Stdio::null(), Stdio::piped(), true, &[])
    };
    let mut t = spawn("quiet", SOURCE);
    assert!(t.playing());
    // Drivers print to the player's stderr, which is this terminal.
    let stderr = std::fs::read_link(format!("/proc/{}/fd/2", t.child.id())).unwrap();
    assert_eq!(stderr, std::path::Path::new("/dev/null"));
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    // The player's own words still arrive, on the shell's own screen.
    let folder = scratch("quiet-broken");
    let broken = folder.join("film.mkv");
    std::fs::write(&broken, "not a film").unwrap();
    let mut t = spawn("quiet-error", broken.to_str().unwrap());
    assert_eq!(t.wait_exit(), Some(1));
    let out = t.output();
    assert!(out.contains("kinetty: ") && !out.contains(TAKEN), "{out:?}");
}

#[test]
fn ctrl_z_stops_the_whole_job_and_fg_brings_it_back() {
    // The player's parent is a script, as when a program starts it.
    let script = r#"bash -c '"$@"; exit $?' script "$0" "$@"; echo "stopped $?"; fg >/dev/null; echo "ended $?""#;
    let shell = [(SHELL_JOB, script)];
    // Job control needs the shell's stderr on the terminal.
    let mut t = Term::spawn_with_output(
        "job",
        true,
        &args(&[SOURCE]),
        Stdio::null(),
        Stdio::piped(),
        true,
        &shell,
    );
    assert!(t.playing());
    t.send(b" ");
    t.sees("PAUSE");
    t.send(b"\x1a");
    assert!(t.wait_for("\x1b[?1049l"));
    // Nothing new is decoded while paused, so the picture has to be asked for.
    let start = Instant::now();
    let drawn = |out: &str| {
        let (away, back) = out.split_once("\x1b[?1049l")?.1.split_once("\x1b[?1049h")?;
        assert!(!away.contains("\x1b_Ga=T"), "a picture landed on the shell's screen");
        back.contains("\x1b_Ga=T").then_some(())
    };
    while drawn(&t.output()).is_none() {
        assert!(start.elapsed() < PATIENCE, "no picture after fg");
        std::thread::sleep(Duration::from_millis(20));
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    assert_eq!(t.stdout(), "stopped 148\nended 0\n");
}

#[test]
fn signed_addresses_stay_out_of_every_output() {
    let dir = scratch("signed");
    std::fs::copy(clip(6), dir.join("part.mkv")).unwrap();
    std::fs::write(dir.join("en.srt"), "1\n00:00:00,000 --> 00:00:05,000\nHello\n").unwrap();
    let (base, _) = serve(&dir);
    let host = base.trim_start_matches("http://");
    let captions = format!("engine.options.sub-files={base}/en.srt?ticket=QA_SAMPLE");
    let trace = dir.join("trace.txt");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let play = format!("http://user:QA_SAMPLE@{host}/part.mkv?ticket=QA_SAMPLE&x=1#QA_SAMPLE");
    let mut t = Term::spawn(
        "signed-tty",
        true,
        &args(&["--set", &captions, &play]),
        Stdio::null(),
        &env,
    );
    assert!(t.playing());
    assert!(t.wait_for("part.mkv"), "no name with the controls");
    t.send(b" i");
    assert!(t.wait_for("Playback inspector"));
    for (panel, title) in [
        (b":tracks\r".as_slice(), "Audio and subtitles"),
        (b":episodes\r", "Playlist"),
    ] {
        t.escape();
        t.send(panel);
        t.sees(title);
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    let seen = [t.output(), t.stderr(), std::fs::read_to_string(&trace).unwrap()].concat();
    let lead = seen.split("QA_SAMPLE").next().unwrap();
    let from = lead.char_indices().rev().nth(200).map_or(0, |(i, _)| i);
    assert!(!seen.contains("QA_SAMPLE"), "leaked after {:?}", &lead[from..]);

    let gone = format!("{base}/missing.mkv?ticket=QA_SAMPLE");
    let mut t = Term::spawn("signed-gone", true, &args(&[&gone]), Stdio::null(), &env);
    assert_eq!(t.wait_exit(), Some(1));
    let seen = [t.output(), t.stderr(), std::fs::read_to_string(&trace).unwrap()].concat();
    assert!(!seen.contains("QA_SAMPLE"), "leaked on failure");
}

#[test]
fn a_player_mpv_holds_still_ends_when_asked_to() {
    let dir = scratch("held");
    // mpv opens this for its sound and waits for a reader that never comes.
    let pipe = dir.join("sound.wav");
    let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
    // SAFETY: a NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let film = clip(30);
    let (session, result) = manifest(&dir, &film, "", None);
    let text = std::fs::read_to_string(&session).unwrap();
    std::fs::write(&session, text.replace(r#""ao":"null","#, "")).unwrap();
    let file = format!("engine.options.ao-pcm-file={}", pipe.display());
    let sound = ["--set", "engine.options.ao=pcm", "--set", &file];
    let typed = args(&[&[film.as_str()][..], &sound].concat());
    let called = [&["--session", session.to_str().unwrap()][..], &sound].concat();
    for (how, args) in [("ctrl-c", typed), ("signal", called)] {
        let mut t = Term::spawn(&format!("held-{how}"), true, &args, Stdio::null(), &[]);
        wait_for_trace(&t.trace, "file loaded", 1);
        std::thread::sleep(Duration::from_millis(500));
        // The panel asks mpv, should nothing else have.
        t.send(b"i");
        std::thread::sleep(Duration::from_millis(700));
        if how == "ctrl-c" {
            t.send(b"\x03");
        } else {
            // SAFETY: the player this test started.
            unsafe { libc::kill(t.child.id() as i32, libc::SIGTERM) };
        }
        assert_eq!(t.wait_exit(), Some(130), "{how}");
        let trace = std::fs::read_to_string(&t.trace).unwrap();
        assert!(trace.contains("leaving without it"), "mpv was not held: {trace}");
        assert_eq!(termios(&t.slave), t.found, "{how}");
    }
    let ended = std::fs::read_to_string(result).unwrap();
    assert!(ended.contains(r#""reason":"cancelled""#), "{ended}");
}

#[test]
fn a_multiplexer_is_named_when_it_keeps_the_pictures() {
    let film = clip(30);
    let mut t = Term::spawn(
        "inside-tmux",
        false,
        &args(&[&film]),
        Stdio::null(),
        &[("TMUX", "/tmp/x,1,0")],
    );
    assert_eq!(t.wait_exit(), Some(1));
    let said = t.stderr();
    assert!(said.contains("Run kinetty outside tmux"), "{said}");
}

#[test]
fn report_checks_the_terminal_without_echoing_broken_config() {
    let dir = scratch("private-sentinel");
    std::fs::create_dir(dir.join("kinetty")).unwrap();
    std::fs::write(dir.join("kinetty/config.toml"), "private-sentinel = [").unwrap();
    let mut t = Term::spawn(
        "report",
        true,
        &["--report"],
        Stdio::null(),
        &[("XDG_CONFIG_HOME", dir.to_str().unwrap())],
    );
    assert_eq!(t.wait_exit(), Some(1));
    let report = t.stdout();
    assert!(report.contains("config: invalid"), "{report}");
    assert!(report.contains("1200x800 px") && report.contains("Direct"), "{report}");
    assert!(!report.contains("private-sentinel"));
    assert!(t.stderr().is_empty());
}

#[test]
fn blocked_output_still_restores_termios_on_quit() {
    let mut t = Term::spawn_with_output(
        "blocked",
        true,
        &args(&[SOURCE]),
        Stdio::null(),
        Stdio::piped(),
        true,
        &[],
    );
    let before = termios(&t.slave);
    assert!(t.playing());
    // SAFETY: apply output flow control only to our live PTY slave.
    assert_eq!(unsafe { libc::tcflow(t.slave.as_raw_fd(), libc::TCOOFF) }, 0);
    std::thread::sleep(Duration::from_millis(250));
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    assert_eq!(termios(&t.slave), before);
}

#[test]
fn the_shell_keeps_its_screen_until_there_is_a_picture() {
    let start = Instant::now();
    let mut t = Term::spawn("first-picture", true, &args(&["-"]), Stdio::piped(), &[]);
    // The film comes late, though before the player loses patience.
    std::thread::sleep(Duration::from_millis(350));
    let early = t.output();
    if start.elapsed() < Duration::from_millis(450) {
        assert!(!early.contains(TAKEN) && !early.contains("a=T"), "{early:?}");
    }
    let mut stdin = t.child.stdin.take().unwrap();
    let film = std::fs::read(clip(30)).unwrap();
    let feed = std::thread::spawn(move || stdin.write_all(&film));
    assert!(t.wait_for(TAKEN));
    // The same write carries the picture, so there is no empty screen between.
    std::thread::sleep(Duration::from_millis(30));
    let out = t.output();
    if start.elapsed() < Duration::from_millis(500) {
        let (before, after) = out.split_once(TAKEN).unwrap();
        assert!(!before.contains("\x1b[2J"), "{before:?}");
        assert!(after.contains("a=T"), "{after:?}");
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    assert_eq!(t.output().matches("\x1b[?1049l").count(), 1);
    let _ = feed.join();

    // Leaving before there was anything to see leaves no trace of the player.
    let mut t = Term::spawn("no-picture", true, &args(&["-"]), Stdio::piped(), &[]);
    let start = Instant::now();
    assert!(t.wait_for("\x1b[c"));
    std::thread::sleep(Duration::from_millis(100));
    t.send(b"q");
    let left = t.wait_exit();
    if start.elapsed() < Duration::from_millis(450) {
        assert_eq!(left, Some(0));
        assert!(!t.output().contains("\x1b[2J"), "{:?}", t.output());
    }
}

#[test]
fn a_password_shows_nowhere_when_its_address_does_not_open() {
    let dir = scratch("login");
    let list = dir.join("list.m3u");
    std::fs::write(&list, "http://me:12 zz9/zz9 zz9@cam.invalid\n").unwrap();
    for address in [
        "http://me:zz9@cam.invalid",
        "http://me:zz9@cam.invalid/live",
        "http://me:zz9/zz9@cam.invalid",
        "me:12 zz9 zz9@cam.invalid/live",
        "http://me:12 zz9 zz9@cam.invalid",
        "http://me:12 zz9/zz9 zz9@cam.invalid",
        "http://me:#zz9@cam",
        "http://me:2024#zz9@cam",
        "http://me:pä9zz9/zz9@cam.invalid",
        "http://me:Azz9.é?x@cam.invalid",
        "me:zz9@cam",
        list.to_str().unwrap(),
        "http://me:zz9%20zz9.zz9@cam.invalid",
    ] {
        let mut t = Term::spawn("spaced", true, &args(&[address]), Stdio::null(), &[]);
        assert_eq!(t.wait_exit(), Some(1));
        let trace = std::fs::read_to_string(&t.trace).unwrap_or_default();
        let told = t.stderr();
        assert!(
            told.contains("no such file") || told.contains("Playback failed: "),
            "{told}"
        );
        for seen in [told, t.output(), trace] {
            assert!(!seen.contains("zz9"), "{address} shows: {seen}");
        }
    }
}
