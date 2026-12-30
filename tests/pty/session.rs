//! Playing for a caller, through the session contract.

use std::io::Write;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::harness::{BIN, SHELL_JOB, Term, args, clip, ffmpeg, manifest, scratch, wait_for_trace};

#[test]
fn a_caller_session_never_writes_settings() {
    let dir = scratch("session-settings");
    let (path, _) = manifest(&dir, &clip(30), "", None);
    let mut t = Term::spawn(
        "session-settings-tty",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    t.send(b":theme\rk\r");
    t.see("the menu closed", |s| !s.iter().any(|r| r.contains("tokyo-night")));
    t.send(b"o");
    t.sees("Timeline previews");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    let written: Vec<_> = std::fs::read_dir(t.dir.join("config")).unwrap().collect();
    assert!(written.is_empty(), "{written:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

fn collect_events(stream: std::os::unix::net::UnixStream) -> std::thread::JoinHandle<Vec<serde_json::Value>> {
    std::thread::spawn(move || {
        let reader = std::io::BufReader::new(stream);
        use std::io::BufRead;
        reader
            .lines()
            .map_while(Result::ok)
            .filter_map(|l| serde_json::from_str(&l).ok())
            .collect()
    })
}

#[test]
fn session_selects_primary_captions_without_input() {
    let dir = scratch("captions");
    let path = dir.join("session.json");
    let primary = dir.join("main.vtt");
    let alt = dir.join("alt.vtt");
    for sub in [&primary, &alt] {
        std::fs::write(sub, "WEBVTT\n\n00:00.000 --> 00:25.000\nCaption\n").unwrap();
    }
    let body = serde_json::json!({
        "contract": 1, "source": clip(30), "result": dir.join("result.json"),
        "options": {"ao":"null","hwdec":"no"},
        "sub_files": [{"path":primary,"lang":"eng"}, {"path":alt,"lang":"ita"}]
    });
    std::fs::write(&path, body.to_string()).unwrap();
    let mut t = Term::spawn(
        "primary",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        &[],
    );
    assert!(!t.sees("subs en").is_empty());
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_session_reports_events_and_a_result() {
    let dir = scratch("session-quit");
    let (reader, writer) = std::os::unix::net::UnixStream::pair().unwrap();
    let (path, result) = manifest(&dir, &clip(30), "", Some(Path::new("-")));
    let events = collect_events(reader);
    let mut t = Term::spawn_with_output(
        "session",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        Stdio::from(OwnedFd::from(writer)),
        false,
        &[],
    );
    assert!(t.playing(Duration::from_secs(10)));
    std::thread::sleep(Duration::from_millis(2500));
    t.send(b">");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    let r: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&result).unwrap()).unwrap();
    assert_eq!(r["reason"], "next");
    assert!(r["position"].as_f64().unwrap() > 0.5, "{r}");
    let ev = events.join().unwrap();
    assert_eq!(ev[0]["event"], "hello");
    assert_eq!(ev[0]["contract"], 1);
    assert!(
        ev.iter()
            .any(|e| e["event"] == "progress" && e["duration"].as_f64().is_some_and(|d| (d - 30.0).abs() < 0.1)),
        "{ev:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_session_that_plays_to_the_end_reports_eof_once_and_skips_on_request() {
    let dir = scratch("session-eof");
    let (path, result) = manifest(&dir, &clip(5), r#","auto_skip":["opening"]"#, None);
    let trace = dir.join("trace.txt");
    let mut t = Term::spawn(
        "session-eof-term",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    let code = t.wait_exit(Duration::from_secs(15));
    assert_eq!(code, Some(0), "{}", t.stderr());
    let r: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&result).unwrap()).unwrap();
    assert_eq!(r["reason"], "eof");
    let log = std::fs::read_to_string(&trace).unwrap();
    assert_eq!(log.lines().filter(|l| l.starts_with("seek 3.000")).count(), 1, "{log}");
    assert!(
        log.contains("say Skipped opening"),
        "the confirmed skip was not announced"
    );
    assert!(r["position"].as_f64().is_some_and(|p| p >= 3.0), "{r}");
    assert_eq!(r["duration"], 5.0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_film_that_stands_still_is_not_skipped_ahead() {
    let dir = scratch("session-still");
    let (path, _) = manifest(&dir, &clip(30), r#","auto_skip":["opening"]"#, None);
    let trace = dir.join("trace.txt");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let session = ["--session", path.to_str().unwrap()];
    let mut t = Term::spawn("session-still-term", true, &session, Stdio::null(), &env);
    assert!(t.playing(Duration::from_secs(20)));
    t.send(b" :20\r");
    wait_for_trace(&trace, "seek 20.000", 1);
    let skips = || std::fs::read_to_string(&trace).unwrap().matches("say Skipped").count();
    let before = skips();
    t.send(b":2\r");
    t.see("a part to skip", |s| {
        s.iter().any(|r| r.contains("PAUSE  0:02")) && s.concat().contains("skip opening")
    });
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(skips(), before);
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(20)).is_some());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_automatic_skip_on_a_stream_that_cannot_seek_is_not_announced() {
    let dir = scratch("session-noseek");
    let (path, result) = manifest(&dir, "-", r#","auto_skip":["opening"]"#, None);
    let trace = dir.join("trace.txt");
    let mut t = Term::spawn(
        "session-noseek-term",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::piped(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    let mut stdin = t.child.stdin.take().unwrap();
    let bytes = std::fs::read(clip(5)).unwrap();
    let feeder = std::thread::spawn(move || {
        let _ = stdin.write_all(&bytes);
    });
    let code = t.wait_exit(Duration::from_secs(15));
    assert_eq!(code, Some(0), "{}", t.stderr());
    let r: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&result).unwrap()).unwrap();
    assert_eq!(r["reason"], "eof");
    let log = std::fs::read_to_string(&trace).unwrap_or_default();
    assert!(!log.lines().any(|l| l.starts_with("seek ")), "{log}");
    let screen = t.output();
    assert!(
        !screen.contains("Skipped") && !screen.contains("cannot seek"),
        "a skip was claimed"
    );
    let _ = feeder.join();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_incompatible_caller_is_refused_before_the_terminal_is_touched() {
    let dir = scratch("session-v2");
    let path = dir.join("session.json");
    std::fs::write(&path, r#"{"contract":2,"source":"x","result":"/tmp/x"}"#).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut t = Term::spawn("v2", true, &["--session", path.to_str().unwrap()], Stdio::null(), &[]);
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(1));
    assert!(t.stderr().contains("contract 2"));
    assert_eq!(t.output(), "", "the screen was touched");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn capabilities_name_the_contract() {
    let out = Command::new(BIN).arg("--capabilities").output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["contract"], 1);
    assert!(v["features"].as_array().unwrap().iter().any(|f| f == "result-file"));
}

#[test]
fn a_caller_that_names_standard_input_does_not_get_the_keyboard() {
    let dir = scratch("keyboard");
    let (session, result) = manifest(&dir, "-", "", None);
    let mut t = Term::spawn(
        "keyboard-tty",
        true,
        &["--session", session.to_str().unwrap()],
        Stdio::null(),
        &[(SHELL_JOB, "exec \"$0\" \"$@\" < /dev/tty")],
    );
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(1));
    let ended = std::fs::read_to_string(result).unwrap();
    assert!(ended.contains("standard input is the terminal"), "{ended}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_callers_filters_are_left_out_and_the_viewer_is_told() {
    let dir = scratch("filters");
    std::fs::write(dir.join("broken.srt"), [0; 3000]).unwrap();
    let broken = dir.join("broken.srt").display().to_string();
    let captions = serde_json::json!([
        {"path": broken, "title": "First"},
        {"path": broken, "lang": "it"},
        {"path": dir.join("gone.srt")},
    ]);
    let captions = format!(r#","sub_files":{captions}"#);
    for (extra, told) in [
        ("", "Left out from the caller: af, vf"),
        (
            &*captions,
            "Tracks not opened: gone.srt, First, it. Left out from the caller: af, vf",
        ),
    ] {
        let (session, result) = manifest(&dir, &clip(30), extra, None);
        let text = std::fs::read_to_string(&session).unwrap();
        // Either filter would fail loudly if mpv ever saw it.
        let text = text.replace(
            r#""hwdec":"no""#,
            r#""hwdec":"no","vf":"vapoursynth=/x.py","af":"nonsense""#,
        );
        std::fs::write(&session, text).unwrap();
        let session = ["--session", session.to_str().unwrap()];
        let mut t = Term::spawn("filters-tty", true, &session, Stdio::null(), &[]);
        let wait = Duration::from_secs(5);
        assert!(t.wait_for(told, wait), "{}", std::fs::read_to_string(&t.trace).unwrap());
        assert!(t.playing(wait));
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
        let ended = std::fs::read_to_string(result).unwrap();
        assert!(ended.contains(r#""reason":"quit""#), "{ended}");
        assert_eq!(ended.contains("error"), !extra.is_empty(), "{ended}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_session_that_never_starts_still_leaves_a_result() {
    let dir = scratch("early-errors");
    let film = clip(2);
    let gone = dir.join("nobody-listens");
    let broken = dir.join("broken.toml");
    std::fs::write(&broken, "[ui]\nglyfs = 1\n").unwrap();
    let broken = broken.to_str().unwrap().to_owned();
    for (name, extra, sock, config, says) in [
        ("early-option", r#","sharpen":7"#, None, None, "sharpen"),
        ("early-field", r#","surprise":1"#, None, None, "surprise"),
        ("early-events", "", Some(gone.as_path()), None, "event socket"),
        ("early-config", "", None, Some(&broken), "glyfs"),
    ] {
        let (session, result) = manifest(&scratch(name), &film, extra, sock);
        let mut args = vec!["--session", session.to_str().unwrap()];
        args.extend(config.into_iter().flat_map(|c| ["--config", c.as_str()]));
        let mut t = Term::spawn(&format!("{name}-tty"), true, &args, Stdio::null(), &[]);
        assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(1), "{name}");
        assert_eq!(t.output(), "", "{name}: the screen was touched");
        let ended = std::fs::read_to_string(&result).unwrap_or_else(|e| panic!("{name}: no result, {e}"));
        assert!(
            ended.contains(r#""reason":"error""#) && ended.contains(says),
            "{name}: {ended}"
        );
    }
}

#[test]
fn the_review_example_runs_with_an_ordinary_umask() {
    let dir = scratch("review");
    std::fs::create_dir_all(dir.join("kinetty")).unwrap();
    std::fs::write(
        dir.join("kinetty/config.toml"),
        "[engine.options]\nao = 'null'\nhwdec = 'no'\n",
    )
    .unwrap();
    let script = r#"umask 022; PATH="${0%/*}:$PATH" python3 examples/review.py "$1""#;
    let env = [(SHELL_JOB, script), ("XDG_CONFIG_HOME", dir.to_str().unwrap())];
    let mut t = Term::spawn("review-tty", true, &[&clip(30)], Stdio::null(), &env);
    let wait = Duration::from_secs(5);
    assert!(t.playing(Duration::from_secs(10)), "{}", t.output());
    t.send(b" 50%Ma");
    wait_for_trace(&t.trace, "say Mark a", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert_eq!(t.stdout(), "{\"a\": 15.0}\n");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn captions_a_caller_supplies_are_listed_once() {
    let dir = scratch("once");
    let media = dir.join("film.mkv");
    std::fs::copy(clip(6), &media).unwrap();
    let cue = "1\n00:00:00,000 --> 00:00:05,000\nHello\n";
    std::fs::write(dir.join("film.en.srt"), cue).unwrap();
    std::fs::write(dir.join("Primary (EN).srt"), cue).unwrap();
    let subs = format!(
        r#","sub_files":[{{"path":"{}","lang":"eng","title":"Primary"}}]"#,
        dir.join("Primary (EN).srt").display()
    );
    let (path, _) = manifest(&dir, media.to_str().unwrap(), &subs, None);
    let session = ["--session", path.to_str().unwrap()];
    let mut t = Term::spawn("once-tty", true, &session, Stdio::null(), &[]);
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    t.send(b" t");
    let screen = t.sees("Primary (EN).srt");
    assert_eq!(screen.iter().filter(|r| r.ends_with(".srt")).count(), 1, "{screen:?}");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    // Without a caller's list, captions beside the file still load.
    let mut t = Term::spawn("alone-tty", true, &args(&[media.to_str().unwrap()]), Stdio::null(), &[]);
    assert!(t.playing(wait));
    t.send(b" t");
    t.sees("* en ");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_caller_hears_the_last_word_of_whoever_leaves() {
    let dir = scratch("last-word");
    let film = dir.join("long.mkv");
    let noise = "testsrc2=size=1920x1080:rate=25:duration=120";
    ffmpeg(&["-f", "lavfi", "-i", noise, "-c:v", "mpeg4", "-q:v", "3"], &film);
    let (path, result) = manifest(&dir, film.to_str().unwrap(), "", None);
    let trace = dir.join("trace.txt");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let session = ["--session", path.to_str().unwrap()];
    let mut t = Term::spawn("last-word-term", true, &session, Stdio::null(), &env);
    assert!(t.playing(Duration::from_secs(60)));
    t.send(format!(" :0\rv:1:58\rv:clip {}/one\r\r", dir.display()).as_bytes());
    wait_for_trace(&trace, "say Saving", 1);
    t.send(b":next\r");
    t.sees("q leaves without it");
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(60)).is_some());
    let r: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&result).unwrap()).unwrap();
    assert_eq!(r["reason"], "quit", "{r}");
    std::fs::remove_dir_all(dir).unwrap();
}
