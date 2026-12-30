//! What may be opened, by whom, and what is said when it does not.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::harness::{
    BIN, LINK, PATIENCE, QUIET, SHELL_JOB, TAKEN, Term, args, clip, ffmpeg, manifest, scratch, serve, termios,
    wait_for_trace, ytdlp,
};

#[test]
fn a_name_that_is_not_utf8_plays_and_is_remembered() {
    use std::os::unix::ffi::OsStrExt;
    let dir = scratch("odd-name");
    let state = dir.join("state");
    let film = dir.join(std::ffi::OsStr::from_bytes(b"Part: caf\xe9.mkv"));
    let captions = dir.join("talk.srt");
    std::fs::write(&captions, "1\n00:00:04,000 --> 00:00:06,000\nHello world\n").unwrap();
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-i", &clip(30), "-i"])
        .arg(&captions)
        .args([
            "-map",
            "0:v",
            "-map",
            "1:s",
            "-c",
            "copy",
            "-disposition:s:0",
            "default",
        ])
        .arg(format!("file:{}", dir.join("talk.mkv").display()))
        .status()
        .unwrap();
    assert!(made.success());
    std::fs::remove_file(captions).unwrap();
    std::fs::rename(dir.join("talk.mkv"), &film).unwrap();
    let wait = Duration::from_secs(5);
    let script = format!("cd '{}' && exec \"$0\" \"$@\" $'Part: caf\\xe9.mkv'", dir.display());
    let mut t = Term::spawn(
        "odd-name-tty",
        true,
        &QUIET,
        Stdio::null(),
        &[("XDG_STATE_HOME", state.to_str().unwrap()), (SHELL_JOB, &script)],
    );
    assert!(t.playing(wait), "{}", t.output());
    t.send(b" ");
    t.sees("Part: caf\u{fffd}.mkv");
    t.send(b"50%Ma");
    wait_for_trace(&t.trace, "say Mark a", 1);
    t.send(b"\x1b[<35;42;39M");
    wait_for_trace(&t.trace, "thumbnail ", 1);
    t.send(b"D");
    t.sees("Hello world");
    t.send(b"\x1b");
    t.see("the panel closed", |s| !s.iter().any(|r| r.contains("Hello world")));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));

    let marks = Command::new(BIN)
        .arg("--list-marks")
        .arg(&film)
        .env("XDG_STATE_HOME", &state)
        .output()
        .unwrap();
    assert!(marks.status.success(), "{marks:?}");
    let marks: serde_json::Value = serde_json::from_slice(&marks.stdout).unwrap();
    assert_eq!(marks["marks"]["a"], 15.0, "{marks}");
    let mut again = Term::spawn(
        "odd-name-again",
        true,
        &args(&["--resume"]),
        Stdio::null(),
        &[("XDG_STATE_HOME", state.to_str().unwrap())],
    );
    assert!(again.playing(wait), "{}", again.output());
    again.send(b"q");
    assert_eq!(again.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn media_on_stdin_with_keys_from_the_terminal() {
    let dir = scratch("stdin-media");
    let clip = dir.join("clip.mkv");
    let made = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=20",
            "-c:v",
            "ffv1",
        ])
        .arg(&clip)
        .status();
    if !made.is_ok_and(|s| s.success()) {
        eprintln!("ffmpeg unavailable; skipping the stdin case");
        return;
    }
    let mut t = Term::spawn("stdin", true, &args(&["-"]), Stdio::piped(), &[]);
    let mut stdin = t.child.stdin.take().unwrap();
    let bytes = std::fs::read(&clip).unwrap();
    let feeder = std::thread::spawn(move || stdin.write_all(&bytes).map_err(|e| e.kind()));
    assert!(t.playing(Duration::from_secs(10)));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    // The producer sees either a full write or a broken pipe, never a hang.
    let fed = feeder.join().unwrap();
    assert!(fed.is_ok() || fed == Err(std::io::ErrorKind::BrokenPipe), "{fed:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_playlist_with_a_device_in_it_goes_on_to_the_next_item() {
    let dir = scratch("device-list");
    let link = dir.join("film.mkv");
    std::os::unix::fs::symlink("/dev/tty", &link).unwrap();
    let list = dir.join("list.m3u");
    let body = format!(
        "/dev/tty\nfile:///dev/tty\nedl:///dev/tty\n{}\n{}\n",
        link.display(),
        clip(30)
    );
    std::fs::write(&list, body).unwrap();
    let wait = Duration::from_secs(5);
    let mut t = Term::spawn("device-tty", true, &args(&[list.to_str().unwrap()]), Stdio::null(), &[]);
    assert!(t.wait_for("not a media file", wait));
    assert!(t.playing(wait), "the film after the devices never opened");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
}

#[test]
fn an_item_that_did_not_play_is_named_and_marked() {
    let dir = scratch("unplayable");
    let notes = dir.join("notes.mp4");
    std::fs::write(&notes, "not a film").unwrap();
    let film = clip(30);
    let mut t = Term::spawn(
        "unplayable-tty",
        true,
        &args(&[notes.to_str().unwrap(), &film]),
        Stdio::null(),
        &[],
    );
    t.sees("notes.mp4 did not play: unrecognized file format");
    t.send(b"e");
    t.see("the mark", |rows| {
        rows.iter()
            .any(|r| r.contains("notes.mp4") && r.contains("did not play: unrec"))
    });
    // Once it plays the mark goes.
    std::fs::copy(&film, &notes).unwrap();
    t.send(b"e<");
    wait_for_trace(&t.trace, "file loaded", 2);
    t.send(b">");
    wait_for_trace(&t.trace, "file loaded", 3);
    t.send(b"e");
    let list = t.see("the list", |rows| rows.iter().any(|r| r.contains("  1  notes.mp4")));
    assert!(!list.iter().any(|r| r.contains("did not")), "{}", list.join("\n"));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_page_that_ytdlp_cannot_read_says_why() {
    let dir = scratch("page-gone");
    std::fs::write(dir.join("watch"), "<!doctype html><title>One</title>").unwrap();
    let (base, _) = serve(dir.clone());
    let (path, log) = ytdlp("page-gone", None);
    let says = "#!/bin/sh\necho 'ERROR: [site] One: Video unavailable' >&2\nexit 1\n";
    std::fs::write(log.with_file_name("yt-dlp"), says).unwrap();
    let page = format!("{base}/watch");
    let page = args(&[&page]);
    let mut t = Term::spawn("page-gone-tty", true, &page, Stdio::null(), &[("PATH", &path)]);
    assert_eq!(t.wait_exit(Duration::from_secs(10)), Some(1));
    let told = t.stderr();
    let why = "Playback failed: [site] One: Video unavailable";
    assert!(told.contains(why), "{told}");
    // The same where the page sends mpv away.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let page = format!("http://{}/watch", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    let page = args(&[&page]);
    let mut t = Term::spawn("page-shut-tty", true, &page, Stdio::null(), &[("PATH", &path)]);
    assert_eq!(t.wait_exit(Duration::from_secs(10)), Some(1));
    assert!(t.stderr().contains(why), "{}", t.stderr());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_address_that_does_not_open_says_why() {
    let dir = scratch("nothing-here");
    let (base, _) = serve(dir.clone());
    let (path, log) = ytdlp("nothing-here", None);
    let says = "#!/bin/sh\necho 'ERROR: [generic] Unable to download webpage' >&2\nexit 1\n";
    std::fs::write(log.with_file_name("yt-dlp"), says).unwrap();
    let address = format!("{base}/film.mkv?key=secret");
    let mut t = Term::spawn(
        "nothing-tty",
        true,
        &args(&[&address]),
        Stdio::null(),
        &[("PATH", &path)],
    );
    assert_eq!(t.wait_exit(Duration::from_secs(10)), Some(1));
    let told = t.stderr();
    assert!(
        told.contains("Playback failed: HTTP error 404") && !told.contains("secret"),
        "{told}"
    );
    // In a list the next item plays.
    let list = dir.join("list.m3u");
    std::fs::write(&list, format!("{address}\n{}\n", clip(30))).unwrap();
    let list = args(&[list.to_str().unwrap()]);
    let mut t = Term::spawn("nothing-next", true, &list, Stdio::null(), &[("PATH", &path)]);
    t.sees("film.mkv did not play: HTTP error 404");
    assert!(t.playing(Duration::from_secs(8)));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

/// Runs a player until it gives up, and returns what yt-dlp was asked for.
fn asked_of_ytdlp(name: &str, args: &[&str], found: Option<String>) -> String {
    let (path, log) = ytdlp(name, found);
    let mut t = Term::spawn(name, true, args, Stdio::null(), &[("PATH", &path)]);
    assert_eq!(t.wait_exit(Duration::from_secs(10)), Some(1));
    std::fs::read_to_string(&log).unwrap_or_default()
}

#[test]
fn a_page_plays_with_the_captions_ytdlp_found() {
    let dir = scratch("page-captions");
    std::fs::write(dir.join("watch"), "<html>no media here</html>").unwrap();
    std::fs::copy(clip(30), dir.join("film.mkv")).unwrap();
    std::fs::write(dir.join("c.srt"), "1\n00:00:00,000 --> 00:00:29,000\nHello\n").unwrap();
    let (base, _) = serve(dir.clone());
    let page = format!("{base}/watch");
    let found = serde_json::json!({"extractor": "x", "webpage_url": page, "title": "One", "ext": "mkv",
        "protocol": "http", "url": format!("{base}/film.mkv"),
        "requested_subtitles": {"en": {"ext": "srt", "url": format!("{base}/c.srt")}}});
    let (path, _) = ytdlp("page-captions", Some(found.to_string()));
    let mut t = Term::spawn("page-tty", true, &args(&[&page]), Stdio::null(), &[("PATH", &path)]);
    assert!(t.playing(Duration::from_secs(10)), "{}", t.output());
    t.send(b" t");
    t.sees("en · Stream");
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn only_a_page_somebody_typed_goes_to_ytdlp() {
    let dir = scratch("pages");
    std::fs::write(dir.join("watch"), "<html>no media here</html>").unwrap();
    std::fs::write(dir.join("list.m3u8"), "http://127.0.0.1:9/inner\n").unwrap();
    let (base, _) = serve(dir.clone());
    let page = format!("{base}/watch");
    assert!(asked_of_ytdlp("typed-page", &args(&[&page]), None).contains(&page));
    // What yt-dlp finds on that page is part of what was asked for.
    std::fs::write(dir.join("episode"), "<html>no media here</html>").unwrap();
    let episode = format!("{base}/episode");
    let found = serde_json::json!({"_type": "playlist", "extractor": "x", "webpage_url": page,
        "entries": [{"_type": "url", "url": episode, "ie_key": "Generic", "title": "One"}]});
    let asked = asked_of_ytdlp("typed-channel", &args(&[&page]), Some(found.to_string()));
    assert!(asked.contains(&episode), "{asked}");

    for (name, source) in [("session-page", "watch"), ("session-list", "list.m3u8")] {
        let (session, result) = manifest(&scratch(&format!("{name}-in")), &format!("{base}/{source}"), "", None);
        assert_eq!(
            asked_of_ytdlp(name, &["--session", session.to_str().unwrap()], None),
            "",
            "{source}"
        );
        let ended = std::fs::read_to_string(result).unwrap();
        assert!(ended.contains(r#""reason":"error""#), "{ended}");
    }
    // A list on disk is no page either, whoever wrote its lines.
    let local = dir.join("local.m3u");
    std::fs::write(&local, format!("{page}\n")).unwrap();
    let local = local.to_str().unwrap();
    assert_eq!(asked_of_ytdlp("local-list", &args(&[local]), None), "");
    // Nor when a page is typed beside it and yt-dlp is to come first.
    let first = ["--set", "engine.options.script-opts=ytdl_hook-try_ytdl_first=yes"];
    std::fs::write(local, format!("{episode}\n")).unwrap();
    let asked = asked_of_ytdlp("first", &args(&[&[local, &*page][..], &first].concat()), None);
    assert!(asked.contains(&page) && !asked.contains(&episode), "{asked}");
    // Nor when a page is typed beside it.
    std::fs::write(
        local,
        format!("{episode}\nytdl://ytsearch:anything\n{base}/list.m3u8\n"),
    )
    .unwrap();
    for (name, order) in [("page-first", [&*page, local]), ("list-first", [local, &*page])] {
        let asked = asked_of_ytdlp(name, &args(&order), None);
        let pages = asked.lines().map(|l| l.rsplit(' ').next().unwrap());
        assert_eq!(pages.collect::<Vec<_>>(), [page.as_str()], "{name}: {asked}");
    }
    // A list a server keeps is no page yt-dlp found.
    let served = format!("{base}/list.m3u8");
    assert_eq!(asked_of_ytdlp("served-list", &args(&[&served]), None), "");
    // And a film on a server plays from a list, with a page typed beside it.
    std::fs::copy(clip(30), dir.join("film.mkv")).unwrap();
    std::fs::write(local, format!("{base}/film.mkv\n")).unwrap();
    let mut t = Term::spawn("listed-film", true, &args(&[local, &page]), Stdio::null(), &[]);
    assert!(t.playing(Duration::from_secs(8)), "{}", t.output());
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
}

/// A pipe that holds a line; whoever opens and reads it takes the line away.
struct Marked(std::fs::File);

impl Marked {
    fn at(path: &Path) -> Self {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::OpenOptionsExt;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let open = std::fs::File::options()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path);
        let mut pipe = open.unwrap();
        pipe.write_all(b"not to be read").unwrap();
        Marked(pipe)
    }

    fn fill(&mut self) {
        self.0.write_all(b"not to be read").unwrap();
    }

    fn waiting(&self) -> i32 {
        let mut bytes = 0;
        // SAFETY: FIONREAD writes one int.
        assert_eq!(
            unsafe { libc::ioctl(self.0.as_raw_fd(), libc::FIONREAD, &mut bytes) },
            0
        );
        bytes
    }

    fn untouched(&mut self) -> bool {
        let mut left = [0; 64];
        self.0.read(&mut left).is_ok_and(|n| n == 14)
    }
}

#[test]
fn nothing_opens_a_pipe_that_lies_beside_a_film() {
    let dir = scratch("beside");
    std::fs::copy(clip(30), dir.join("film.mkv")).unwrap();
    // Found by its name, as captions; and named by a stream list.
    let mut captions = Marked::at(&dir.join("film.srt"));
    let mut part = Marked::at(&dir.join("part.ts"));
    let stream = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\npart.ts\n#EXT-X-ENDLIST\n";
    std::fs::write(dir.join("stream.m3u8"), stream).unwrap();
    std::fs::write(
        dir.join("sheet.cue"),
        "FILE \"part.ts\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n",
    )
    .unwrap();
    std::fs::write(dir.join("list.m3u"), "stream.m3u8\nsheet.cue\nfilm.mkv\n").unwrap();
    let list = dir.join("list.m3u");
    let wait = Duration::from_secs(5);
    let mut t = Term::spawn("beside-tty", true, &args(&[list.to_str().unwrap()]), Stdio::null(), &[]);
    assert!(t.playing(wait), "{}", std::fs::read_to_string(&t.trace).unwrap());
    t.send(b" ");
    t.sees("PAUSE");
    t.send(b"\x1b[<35;42;39M");
    wait_for_trace(&t.trace, "thumbnail ", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert!(captions.untouched(), "the captions were opened");
    assert!(part.untouched(), "the list reached the pipe");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_pipe_somebody_typed_plays_under_any_name() {
    let dir = scratch("typed-pipe");
    for (i, typed) in ["in.mkv", "./in.mkv", "$PWD/in.mkv", "file://$PWD/in.mkv"]
        .iter()
        .enumerate()
    {
        let script = format!(
            "cd '{}' && rm -f in.mkv && mkfifo in.mkv && {{ cat '{}' > in.mkv & }}; exec \"$0\" \"$@\" \"{typed}\"",
            dir.display(),
            clip(6)
        );
        let mut t = Term::spawn(
            &format!("typed-pipe-{i}"),
            true,
            &QUIET,
            Stdio::null(),
            &[(SHELL_JOB, &script)],
        );
        assert!(t.playing(Duration::from_secs(5)), "{typed}: {}", t.output());
        t.send(b"q");
        assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0), "{typed}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_file_that_never_answers_does_not_hold_the_player() {
    // Only a list somebody typed gets this far.
    let dir = scratch("never");
    let _pipe = Marked::at(&dir.join("part.ts"));
    let list = dir.join("stream.m3u8");
    std::fs::write(&list, stream_of("part.ts")).unwrap();
    let mut t = Term::spawn("never-tty", true, &args(&[list.to_str().unwrap()]), Stdio::null(), &[]);
    assert!(t.wait_for(TAKEN, Duration::from_secs(5)));
    let before = termios(&t.slave);
    std::thread::sleep(Duration::from_millis(700));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
    assert_eq!(termios(&t.slave), t.found);
    assert_ne!(before, t.found);
    assert!(
        t.output().trim_end().ends_with("\x1b[?1049l"),
        "the shell's screen is not back"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_read_that_holds_the_c_library_does_not_hold_the_exit() {
    // The keys an address names are read through a buffered file, which
    // `exit` waits for.
    let dir = scratch("buffered");
    let pipe = dir.join("keys");
    let keys = Marked::at(&pipe);
    let (base, _) = serve(dir.clone());
    let address = format!("tls://{}?cafile={}", base.trim_start_matches("http://"), pipe.display());
    let mut t = Term::spawn("buffered-tty", true, &args(&[&address]), Stdio::null(), &[]);
    let start = Instant::now();
    while keys.waiting() > 0 {
        assert!(start.elapsed() < Duration::from_secs(8), "the keys were never read");
        std::thread::sleep(Duration::from_millis(20));
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(9)), Some(0));
    assert_eq!(termios(&t.slave), t.found);
    std::fs::remove_dir_all(dir).unwrap();
}

fn stream_of(part: &str) -> String {
    format!("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\n{part}\n#EXT-X-ENDLIST\n")
}

/// Files that name a pipe in every way a reader follows, called `name.*`.
fn reaching(dir: &Path, name: &str, pipe: &Path) -> Vec<String> {
    let pipe = pipe.to_str().unwrap();
    let sheet = format!("FILE \"{pipe}\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n");
    let files = [
        ("edl", format!("# mpv EDL v0\n{pipe},0,10\n")),
        ("cue", format!("\u{feff}{sheet}")),
        (
            "late.cue",
            format!("TITLE \"x\"\n{}{sheet}", "REM nothing\n".repeat(6000)),
        ),
        ("ffconcat", format!("ffconcat version 1.0\nfile '{pipe}'\n")),
        ("m3u8", stream_of(pipe)),
    ];
    let write = |(end, text): (&str, String)| {
        let path = dir.join(format!("{name}.{end}"));
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_owned()
    };
    files.into_iter().map(write).collect()
}

#[test]
fn a_list_reaches_only_what_it_names_itself() {
    let (dir, other) = (scratch("reach"), scratch("reach-other"));
    let mut pipe = Marked::at(&other.join("part.ts"));
    let part = other.join("part.ts");
    let film = dir.join("film.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    // Beside the film, under the name of its captions and its sound.
    for (file, end) in reaching(&dir, "x", &part)
        .iter()
        .zip(["srt", "en.srt", "de.ass", "fr.srt", "mka"])
    {
        std::fs::copy(file, dir.join(format!("film.{end}"))).unwrap();
    }
    let named = reaching(&dir, "named", &part);
    let list = dir.join("list.m3u");
    std::fs::write(&list, format!("{}\n{}\n", named.join("\n"), film.display())).unwrap();
    let wait = Duration::from_secs(8);
    let state = dir.join("state");
    let env = [("XDG_STATE_HOME", state.to_str().unwrap())];
    let sound = ["--set", "engine.options.audio-file-auto=fuzzy"];
    let mut runs = [
        vec![list.to_str().unwrap()],
        vec!["--resume"],
        vec![film.to_str().unwrap()],
    ];
    for (i, run) in runs.iter_mut().enumerate() {
        run.extend(sound);
        let mut t = Term::spawn(&format!("reach-{i}"), true, &args(run), Stdio::null(), &env);
        assert!(
            t.playing(wait),
            "{run:?}: {}",
            std::fs::read_to_string(&t.trace).unwrap()
        );
        // The previews open the film once more.
        t.send(b" ");
        t.sees("PAUSE");
        t.send(b"\x1b[<35;42;39M");
        wait_for_trace(&t.trace, "thumbnail ", 1);
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
        assert!(pipe.untouched(), "{run:?} read the pipe");
        pipe.fill();
    }
    // Under a film's name nobody expects more than a film.
    for (file, end) in named[..2].iter().zip(["mkv", "VOB"]) {
        let film = dir.join(format!("disguised.{end}"));
        std::fs::copy(file, &film).unwrap();
        let mut t = Term::spawn(
            "reach-disguised",
            true,
            &args(&[film.to_str().unwrap()]),
            Stdio::null(),
            &[],
        );
        assert_eq!(t.wait_exit(wait), Some(1), "{file}");
        assert!(pipe.untouched(), "{file} read the pipe under a film's name");
        pipe.fill();
    }
    // Typed by name each of them may do what it says.
    let mut t = Term::spawn("reach-typed", true, &args(&[&named[0]]), Stdio::null(), &[]);
    let start = Instant::now();
    while pipe.waiting() > 0 {
        assert!(start.elapsed() < wait, "the pipe is out of reach for everybody");
        std::thread::sleep(Duration::from_millis(20));
    }
    t.send(b"q");
    t.wait_exit(wait);
    for dir in [dir, other] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_caller_reaches_nothing_through_a_file_or_a_server() {
    let (dir, other) = (scratch("caller"), scratch("caller-other"));
    let part = other.join("part.ts");
    let mut pipe = Marked::at(&part);
    let files = reaching(&dir, "x", &part);
    let (base, hits) = serve(dir.clone());
    std::fs::write(dir.join("far.m3u8"), stream_of(&format!("file://{}", part.display()))).unwrap();
    let mut sources = files.clone();
    sources.push(format!("{base}/far.m3u8"));
    sources.push(format!("tls://127.0.0.1:9?cafile={}", part.display()));
    let tracks = |files: &[String]| {
        let subs: Vec<_> = files.iter().map(|f| serde_json::json!({"path": f})).collect();
        format!(
            r#","sub_files":{},"audio_files":{}"#,
            serde_json::json!(subs),
            serde_json::json!(files)
        )
    };
    let wait = Duration::from_secs(8);
    for (i, source) in sources.iter().enumerate() {
        let (session, result) = manifest(&dir, source, "", None);
        let session = ["--session", session.to_str().unwrap()];
        let mut t = Term::spawn(&format!("caller-{i}"), true, &session, Stdio::null(), &[]);
        assert_eq!(t.wait_exit(wait), Some(1), "{source}");
        assert!(pipe.untouched(), "{source} read the pipe");
        pipe.fill();
        let ended = std::fs::read_to_string(result).unwrap();
        assert!(ended.contains(r#""reason":"error""#), "{ended}");
    }
    assert!(
        hits.load(std::sync::atomic::Ordering::SeqCst) > 0,
        "the server was never asked"
    );
    let film = clip(30);
    std::fs::copy(&film, dir.join("film.mkv")).unwrap();
    for (i, source) in [film, format!("{base}/film.mkv")].iter().enumerate() {
        let (session, _) = manifest(&dir, source, &tracks(&files), None);
        let session = ["--session", session.to_str().unwrap()];
        let mut t = Term::spawn(&format!("caller-tracks-{i}"), true, &session, Stdio::null(), &[]);
        assert!(t.playing(wait), "{source}");
        wait_for_trace(&t.trace, "say Tracks not opened: x.edl", 1);
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
        assert!(pipe.untouched(), "a track beside {source} read the pipe");
        pipe.fill();
    }
    for dir in [dir, other] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// The names under which mpv looks for a disc in a folder.
const DISCS: [&str; 3] = ["VIDEO_TS.IFO", "VIDEO_TS/VIDEO_TS.IFO", "BDMV/MovieObject.bdmv"];

#[test]
fn a_folder_opens_nothing_under_the_names_of_a_disc() {
    let (dir, other) = (scratch("folders"), scratch("folders-other"));
    let part = other.join("part.ts");
    let mut pipe = Marked::at(&part);
    let wait = Duration::from_secs(8);
    let mut count = 0;
    let mut plays = |args: &[&str], what: &str| {
        count += 1;
        let mut t = Term::spawn(&format!("folders-{count}"), true, args, Stdio::null(), &[]);
        let trace = || std::fs::read_to_string(&t.trace).unwrap();
        assert!(t.playing(wait), "{what}: {}", trace());
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0), "{what}");
        assert!(pipe.untouched(), "{what} read the pipe");
        pipe.fill();
    };
    let linked = |folder: &Path, name: &str| {
        let place = folder.join(name);
        std::fs::create_dir_all(place.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&part, place).unwrap();
    };
    // Folders with the names of captions and of sound beside a film.
    for (i, (beside, disc)) in ["film.srt", "film.en.idx", "film.mka"]
        .into_iter()
        .zip(DISCS)
        .enumerate()
    {
        let home = dir.join(format!("beside-{i}"));
        linked(&home.join(beside), disc);
        let film = home.join("film.mkv");
        std::fs::copy(clip(30), &film).unwrap();
        let film = film.to_str().unwrap();
        let sound = ["--set", "engine.options.audio-file-auto=exact"];
        plays(&args(&[&[film][..], &sound].concat()), beside);
        let list = home.join("list.m3u");
        std::fs::write(&list, film).unwrap();
        plays(&args(&[&[list.to_str().unwrap()][..], &sound].concat()), beside);
        let (session, _) = manifest(&dir, film, "", None);
        plays(&["--session", session.to_str().unwrap()], beside);
    }
    // The folder itself, typed or named by a caller. With files alone under
    // these names it plays what lies in it.
    for (i, disc) in DISCS.into_iter().enumerate() {
        let home = dir.join(format!("disc-{i}"));
        linked(&home, disc);
        std::fs::copy(clip(30), home.join("film.mkv")).unwrap();
        let folder = home.to_str().unwrap();
        let (session, result) = manifest(&dir, folder, "", None);
        let session = ["--session", session.to_str().unwrap()];
        for args in [args(&[folder]), session.to_vec()] {
            let mut t = Term::spawn(&format!("disc-refused-{i}"), true, &args, Stdio::null(), &[]);
            assert_eq!(t.wait_exit(wait), Some(1), "{disc}");
        }
        let ended = std::fs::read_to_string(&result).unwrap();
        assert!(ended.contains("is not a media file"), "{ended}");
        std::fs::remove_file(home.join(disc)).unwrap();
        std::fs::write(home.join(disc), "nothing of a disc").unwrap();
        plays(&args(&[folder]), disc);
        plays(&session, disc);
    }
    // Behind mpv the name of an image leads to the same names in any case.
    let image = dir.join("disc.iso");
    linked(&image, "video_ts/video_ts.ifo");
    let mut t = Term::spawn(
        "disc-image",
        true,
        &args(&[image.to_str().unwrap()]),
        Stdio::null(),
        &[],
    );
    assert_eq!(t.wait_exit(wait), Some(1));
    assert!(pipe.untouched(), "the image read the pipe");
    for dir in [dir, other] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn standard_input_plays_only_for_who_typed_it() {
    let dir = scratch("dash");
    let film = clip(30);
    let refused = |name: &str, script: String| {
        let mut t = Term::spawn(name, true, &QUIET, Stdio::null(), &[(SHELL_JOB, &script)]);
        assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(1), "{name}");
        assert!(!t.output().contains("\x1b_Ga=T"), "{name}: standard input played");
    };
    for (i, entry) in ["-", "file://-", "FILE://%2D", "file://file://-"].iter().enumerate() {
        std::fs::write(dir.join("list.m3u"), format!("{entry}\n")).unwrap();
        // The name of the list has no folder that would become part of the entry.
        let script = format!("cd '{}' && exec \"$0\" \"$@\" list.m3u < '{film}'", dir.display());
        refused(&format!("dash-{i}"), script);
    }
    let (session, _) = manifest(&dir, "file://-", "", None);
    let script = format!("exec \"$0\" --session '{}' < '{film}'", session.display());
    refused("dash-session", script);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_picture_beside_sound_is_read_as_nothing_else() {
    let (dir, other) = (scratch("cover"), scratch("cover-other"));
    let mut pipe = Marked::at(&other.join("part.ts"));
    let sound = dir.join("song.flac");
    ffmpeg(&["-f", "lavfi", "-i", "sine=duration=20"], &sound);
    let cover = dir.join("cover.png");
    let edits = format!("# mpv EDL v0\n{},0,10\n", other.join("part.ts").display());
    std::fs::write(&cover, edits).unwrap();
    let list = dir.join("list.m3u");
    std::fs::write(&list, "song.flac\n").unwrap();
    let wait = Duration::from_secs(8);
    for (i, source) in [&sound, &list].into_iter().enumerate() {
        let args = args(&[source.to_str().unwrap()]);
        let mut t = Term::spawn(&format!("cover-{i}"), true, &args, Stdio::null(), &[]);
        wait_for_trace(&t.trace, "file loaded", 1);
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
        assert!(pipe.untouched(), "{} read the pipe", source.display());
        pipe.fill();
    }
    ffmpeg(
        &["-f", "lavfi", "-i", "testsrc=size=320x180:duration=1", "-frames:v", "1"],
        &cover,
    );
    for (i, source) in [&sound, &list].into_iter().enumerate() {
        let args = args(&[source.to_str().unwrap()]);
        let mut t = Term::spawn(&format!("cover-real-{i}"), true, &args, Stdio::null(), &[]);
        assert!(t.playing(wait), "no picture beside {}", source.display());
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
    }
    for dir in [dir, other] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// The index of captions that are pictures; those lie in the `.sub` beside it.
const INDEX: &str = "# VobSub index file, v7 (do not modify this line!)\nsize: 320x240\nid: it, index: 0\ntimestamp: 00:00:01:000, filepos: 000000000\n";

#[test]
fn an_index_of_pictures_does_not_lead_to_a_pipe() {
    let dir = scratch("index");
    std::fs::write(dir.join("x.idx"), INDEX).unwrap();
    std::fs::write(dir.join("list.m3u"), "x.idx\n").unwrap();
    let mut pipe = Marked::at(&dir.join("x.sub"));
    let wait = Duration::from_secs(8);
    let list = dir.join("list.m3u");
    let mut t = Term::spawn("index-list", true, &args(&[list.to_str().unwrap()]), Stdio::null(), &[]);
    assert_eq!(t.wait_exit(wait), Some(1));
    assert!(pipe.untouched(), "the list read the pipe");
    // The name says nothing about what it is.
    std::fs::write(dir.join("c"), INDEX).unwrap();
    let mut pipe = Marked::at(&dir.join("c.sub"));
    let film = scratch("index-film").join("film.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    let subs = format!(r#","sub_files":[{{"path":"{}"}}]"#, dir.join("c").display());
    let (session, _) = manifest(&dir, film.to_str().unwrap(), &subs, None);
    let session = ["--session", session.to_str().unwrap()];
    let mut t = Term::spawn("index-caller", true, &session, Stdio::null(), &[]);
    assert!(t.playing(wait));
    wait_for_trace(&t.trace, "say Tracks not opened: c", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert!(pipe.untouched(), "the caller's captions read the pipe");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_index_does_not_lead_out_of_its_folder() {
    // mpv takes the dot in the folder's name for the one before an ending.
    let dir = scratch("dotted");
    std::fs::create_dir(dir.join("v.1")).unwrap();
    let index = dir.join("v.1/a");
    std::fs::write(&index, INDEX).unwrap();
    let mut pipe = Marked::at(&dir.join("v.sub"));
    let film = dir.join("film.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    let list = dir.join("list.m3u");
    std::fs::write(&list, "v.1/a\nfilm.mkv\n").unwrap();
    let wait = Duration::from_secs(8);
    let track = |kind: &str, file: serde_json::Value| format!(r#","{kind}":[{file}]"#);
    let path = index.to_str().unwrap();
    let (captions, sound) = (
        track("sub_files", serde_json::json!({"path": path})),
        track("audio_files", serde_json::json!(path)),
    );
    // Nothing beside this one gives the pipe away.
    let far = scratch("dotted-film").join("film.mkv");
    std::fs::copy(clip(30), &far).unwrap();
    let film = far.to_str().unwrap();
    for (name, source, extra, plays) in [
        ("dotted-list", None, "", true),
        ("dotted-source", Some(path), "", false),
        ("dotted-captions", Some(film), &*captions, true),
        ("dotted-sound", Some(film), &*sound, true),
    ] {
        let session = source.map(|source| manifest(&dir, source, extra, None).0);
        let all = match &session {
            Some(session) => vec!["--session", session.to_str().unwrap()],
            None => args(&[list.to_str().unwrap()]),
        };
        let mut t = Term::spawn(name, true, &all, Stdio::null(), &[]);
        if plays {
            assert!(t.playing(wait), "{name}");
            t.send(b"q");
        }
        assert_eq!(t.wait_exit(wait), Some(i32::from(!plays)), "{name}");
        assert!(pipe.untouched(), "{name} read the pipe");
        pipe.fill();
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_caption_file_that_never_answers_does_not_hold_the_player() {
    let dir = scratch("late-captions");
    let captions = dir.join("late.srt");
    std::fs::write(&captions, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
    let mut silent = Marked::at(&dir.join("silent"));
    assert!(silent.untouched());
    let subs = format!(r#","sub_files":[{{"path":"{}"}}]"#, captions.display());
    let (session, result) = manifest(&dir, &clip(30), &subs, None);
    let session = ["--session", session.to_str().unwrap()];
    let slow = [(LINK, "100 800")];
    let mut t = Term::spawn("late-captions-tty", true, &session, Stdio::null(), &slow);
    // The file was checked. While the terminal takes its time to answer, a
    // pipe that stays silent moves in, as a disk that hangs would.
    assert!(t.wait_for("\x1b[c", PATIENCE));
    std::fs::rename(dir.join("silent"), &captions).unwrap();
    wait_for_trace(&t.trace, "sub-add", 1);
    std::thread::sleep(Duration::from_millis(300));
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    assert_eq!(termios(&t.slave), t.found);
    let log = std::fs::read_to_string(&t.trace).unwrap();
    assert!(!log.contains("file loaded"), "the captions opened: {log}");
    let ended = std::fs::read_to_string(result).unwrap();
    assert!(ended.contains(r#""reason":"quit""#), "{ended}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_viewers_own_format_options_stay_and_undo_no_limit() {
    let dir = scratch("own-options");
    std::fs::create_dir(dir.join("parts")).unwrap();
    let mut pipe = Marked::at(&dir.join("parts/part.ts"));
    // The concat reader looks after its parts itself, whatever mpv allows.
    std::fs::write(dir.join("film.mkv"), "ffconcat version 1.0\nfile parts/part.ts\n").unwrap();
    std::fs::copy(clip(30), dir.join("good.mkv")).unwrap();
    std::fs::write(dir.join("list.m3u"), "film.mkv\ngood.mkv\n").unwrap();
    let config = dir.join("config.toml");
    std::fs::write(
        &config,
        "[engine.options]\ndemuxer-lavf-o = 'protocol_whitelist=[file,http,crypto,data]'\n",
    )
    .unwrap();
    let list = dir.join("list.m3u");
    let extra = [list.to_str().unwrap(), "--config", config.to_str().unwrap()];
    let mut t = Term::spawn("own-options-tty", true, &args(&extra), Stdio::null(), &[]);
    assert!(
        t.playing(Duration::from_secs(8)),
        "the options keep a film from opening"
    );
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
    assert!(pipe.untouched(), "the list read the pipe");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn captions_keep_their_limits_beside_a_film_of_any_name() {
    let dir = scratch("odd");
    std::fs::create_dir(dir.join("parts")).unwrap();
    let mut pipe = Marked::at(&dir.join("parts/part.ts"));
    let wait = Duration::from_secs(8);
    // mpv does not count this ending among those of films.
    let film = dir.join("film.vob");
    std::fs::copy(clip(30), &film).unwrap();
    let cue = "1\n00:00:00,000 --> 00:00:05,000\nHello\n";
    std::fs::write(dir.join("film.srt"), cue).unwrap();
    std::fs::write(dir.join("film.en.srt"), "ffconcat version 1.0\nfile parts/part.ts\n").unwrap();
    // A folder of captions may hold a pipe as well.
    std::fs::create_dir(dir.join("subs")).unwrap();
    let mut beside = Marked::at(&dir.join("subs/film.srt"));
    let film = film.to_str().unwrap();
    let mut t = Term::spawn("odd-tty", true, &args(&[film]), Stdio::null(), &[]);
    assert!(t.playing(wait));
    t.send(b" t");
    let screen = t.sees("* film.srt");
    let captions = |screen: &[String]| {
        screen
            .iter()
            .filter(|r| r.rsplit_once('│').is_some_and(|(_, panel)| panel.contains(".srt")))
            .count()
    };
    assert_eq!(captions(&screen), 1, "{screen:?}");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert!(pipe.untouched(), "the captions read the pipe");
    let folder = [film, "--set", "engine.options.sub-file-paths=subs"];
    let mut t = Term::spawn("odd-folder", true, &args(&folder), Stdio::null(), &[]);
    assert!(t.playing(wait), "{}", std::fs::read_to_string(&t.trace).unwrap());
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert!(beside.untouched(), "the pipe among the captions was opened");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_callers_tracks_do_not_share_the_limits_of_the_film() {
    let dir = scratch("mixed");
    let film = dir.join("film.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    std::fs::write(dir.join("side.idx"), INDEX).unwrap();
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "color=size=64x64:rate=5:duration=2",
            "-c:v",
            "mpeg2video",
            "-f",
            "vob",
        ],
        &dir.join("side.sub"),
    );
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=duration=8",
            "-c:a",
            "mp2",
            "-hls_time",
            "2",
            "-hls_list_size",
            "0",
        ],
        &dir.join("sound.m3u8"),
    );
    let (base, _) = serve(dir.clone());
    let pictures = format!(r#","sub_files":[{{"path":"{}"}}]"#, dir.join("side.idx").display());
    let sound = format!(r#","audio_files":["{base}/sound.m3u8"]"#);
    let address = base.trim_start_matches("http://");
    for (i, (source, extra, shows)) in [
        (format!("{base}/film.mkv"), pictures, "pictures"),
        (film.to_str().unwrap().into(), sound, address),
    ]
    .iter()
    .enumerate()
    {
        let (session, _) = manifest(&dir, source, extra, None);
        let session = ["--session", session.to_str().unwrap()];
        let mut t = Term::spawn(&format!("mixed-{i}"), true, &session, Stdio::null(), &[]);
        assert!(t.playing(Duration::from_secs(8)), "{source}");
        t.send(b" t");
        t.sees(shows);
        t.send(b"q");
        assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_callers_track_does_not_lend_its_reach_to_another() {
    let dir = scratch("lent");
    let (film, web) = (dir.join("film.mkv"), scratch("lent-web"));
    std::fs::copy(clip(30), &film).unwrap();
    std::fs::copy(clip(30), web.join("film.mkv")).unwrap();
    ffmpeg(
        &["-f", "lavfi", "-i", "sine=duration=30", "-c:a", "flac"],
        &dir.join("own.mka"),
    );
    let (base, _) = serve(web.clone());
    // Asked by a list on this machine, nobody should come here.
    let elsewhere = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    elsewhere.set_nonblocking(true).unwrap();
    let list = format!(
        r#"<?xml version="1.0"?><MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static"
        mediaPresentationDuration="PT4S" minBufferTime="PT1S" profiles="urn:mpeg:dash:profile:isoff-on-demand:2011">
        <Period><AdaptationSet mimeType="video/mp2t"><Representation id="1" bandwidth="1" codecs="avc1.42c00d"
        width="320" height="180"><BaseURL>http://{}/part.ts</BaseURL></Representation></AdaptationSet></Period></MPD>"#,
        elsewhere.local_addr().unwrap()
    );
    let disguised = dir.join("disguised.ts");
    std::fs::write(&disguised, list).unwrap();
    let (film, disguised, own) = (film.to_str().unwrap(), disguised.to_str().unwrap(), dir.join("own.mka"));
    let far = format!("{base}/film.mkv");
    let wait = Duration::from_secs(8);
    for (i, (source, sound, says)) in [
        (&*far, disguised, Some("say Tracks not opened: disguised.ts")),
        (disguised, &*far, None),
        (film, disguised, None),
        (&*far, own.to_str().unwrap(), Some("audio-add")),
    ]
    .into_iter()
    .enumerate()
    {
        let extra = format!(r#","audio_files":["{sound}"]"#);
        let (session, _) = manifest(&dir, source, &extra, None);
        let session = ["--session", session.to_str().unwrap()];
        let mut t = Term::spawn(&format!("lent-tty-{i}"), true, &session, Stdio::null(), &[]);
        let plays = source != disguised;
        if plays {
            assert!(t.playing(wait), "{source} with {sound}");
        }
        if let Some(says) = says {
            wait_for_trace(&t.trace, says, 1);
        }
        if sound.ends_with("own.mka") {
            t.send(b" t");
            // The caller's sound is the one that plays, not the film's own.
            t.see("the caller's sound", |s| s.iter().any(|r| r.contains("* own.mka")));
        }
        if plays {
            std::thread::sleep(Duration::from_millis(300));
            t.send(b"q");
        }
        assert_eq!(t.wait_exit(wait), Some(i32::from(!plays)), "{source} with {sound}");
        let came = elsewhere.accept();
        assert!(came.is_err(), "{source} with {sound} went to another server");
    }
    for dir in [dir, web] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// A zip archive of files stored as they are.
fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let (mut out, mut index) = (Vec::new(), Vec::new());
    for (name, body) in files {
        let mut entry = vec![20, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        entry.extend(crc32fast::hash(body).to_le_bytes());
        entry.extend([(body.len() as u32).to_le_bytes(); 2].concat());
        entry.extend((name.len() as u16).to_le_bytes());
        entry.extend([0, 0]);
        index.extend(b"PK\x01\x02\x14\0");
        index.extend(&entry);
        index.extend([0; 10]);
        index.extend((out.len() as u32).to_le_bytes());
        index.extend(name.as_bytes());
        out.extend(b"PK\x03\x04");
        out.extend(&entry);
        out.extend(name.as_bytes());
        out.extend(*body);
    }
    let at = out.len() as u32;
    let count = (files.len() as u16).to_le_bytes();
    out.extend(&index);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend([count, count].concat());
    out.extend([(index.len() as u32).to_le_bytes(), at.to_le_bytes()].concat());
    out.extend([0, 0]);
    out
}

#[test]
fn an_archive_plays_for_who_typed_it() {
    let (dir, other) = (scratch("archive"), scratch("archive-other"));
    let mut pipe = Marked::at(&other.join("part.ts"));
    let edits = format!("# mpv EDL v0\n{},0,10\n", other.join("part.ts").display());
    let film = std::fs::read(clip(30)).unwrap();
    // One entry reaches out of the archive, as a file in a list might.
    let files = [("a.edl", edits.as_bytes()), ("b | c.mkv", &film)];
    let zip = dir.join("films 100%.zip");
    std::fs::write(&zip, archive(&files)).unwrap();
    let wait = Duration::from_secs(8);
    let mut t = Term::spawn(
        "archive-typed",
        true,
        &args(&[zip.to_str().unwrap()]),
        Stdio::null(),
        &[],
    );
    assert!(t.playing(wait), "{}", std::fs::read_to_string(&t.trace).unwrap());
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert!(pipe.untouched(), "the archive read the pipe");
    let list = dir.join("list.m3u");
    std::fs::write(&list, "films 100%.zip\n").unwrap();
    let mut t = Term::spawn(
        "archive-listed",
        true,
        &args(&[list.to_str().unwrap()]),
        Stdio::null(),
        &[],
    );
    assert_eq!(t.wait_exit(wait), Some(1));
    for dir in [dir, other] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_queue_keeps_no_file_a_server_named() {
    let (dir, private) = (scratch("served"), scratch("served-private"));
    let (named, typed) = (private.join("named.mkv"), dir.join("typed.mkv"));
    for film in [&named, &typed] {
        std::fs::copy(clip(30), film).unwrap();
    }
    std::fs::write(dir.join("far.m3u"), format!("{}\n", named.display())).unwrap();
    let (base, _) = serve(dir.clone());
    let list = dir.join("list.m3u");
    std::fs::write(&list, format!("{base}/far.m3u\n")).unwrap();
    let list = list.to_str().unwrap();
    let state = dir.join("state");
    let env = [("XDG_STATE_HOME", state.to_str().unwrap())];
    let args = args(&[list, typed.to_str().unwrap()]);
    let watched = std::ffi::CString::new(private.to_str().unwrap()).unwrap();
    // SAFETY: a new descriptor and a NUL-terminated path.
    let mut opened = unsafe {
        let watch = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        assert!(libc::inotify_add_watch(watch, watched.as_ptr(), libc::IN_OPEN) >= 0);
        std::fs::File::from_raw_fd(watch)
    };
    let mut t = Term::spawn("served-tty", true, &args, Stdio::null(), &env);
    wait_for_trace(&t.trace, "file loaded", 1);
    // Not even the player has a look at it.
    wait_for_trace(&t.trace, "refused named.mkv", 1);
    assert!(t.playing(Duration::from_secs(8)));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
    let queue = std::fs::read_to_string(state.join("kinetty/queue.json")).unwrap();
    assert!(queue.contains("typed.mkv") && !queue.contains("named.mkv"), "{queue}");
    // Nor at what lies beside it.
    let looks = opened.read(&mut [0; 512]).map_err(|e| e.kind());
    assert_eq!(
        looks,
        Err(std::io::ErrorKind::WouldBlock),
        "somebody looked through the folder"
    );
    for dir in [dir, private] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn plays_hls_from_a_local_server() {
    let dir = scratch("hls-fixture");
    let ok = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=12",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=12",
        ])
        .args([
            "-c:v",
            "mpeg2video",
            "-g",
            "25",
            "-c:a",
            "mp2",
            "-f",
            "hls",
            "-hls_time",
            "2",
            "-hls_playlist_type",
            "vod",
        ])
        .arg(dir.join("index.m3u8"))
        .status();
    if !ok.is_ok_and(|s| s.success()) {
        eprintln!("ffmpeg cannot write HLS here; skipping");
        return;
    }
    let (base, hits) = serve(dir.clone());
    let url = format!("{base}/index.m3u8");
    let mut t = Term::spawn("hls", true, &args(&[&url]), Stdio::null(), &[]);
    assert!(t.playing(Duration::from_secs(10)), "no frame from HLS");
    t.send(b"l");
    std::thread::sleep(Duration::from_millis(800));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    assert!(
        hits.load(std::sync::atomic::Ordering::SeqCst) >= 2,
        "playlist and a segment were fetched"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_list_on_a_server_opens_no_port_here() {
    let dir = scratch("ports");
    let (base, _) = serve(dir.clone());
    let port = |i: u16| 47600 + (std::process::id() % 100) as u16 * 10 + i;
    let waiting = [
        format!("srt://127.0.0.1:{}?mode=listener", port(0)),
        format!("udp://127.0.0.1:{}", port(1)),
        format!("rist://@127.0.0.1:{}", port(2)),
    ];
    std::fs::write(dir.join("list.m3u"), format!("#EXTM3U\n{}\n", waiting.join("\n"))).unwrap();
    let list = format!("{base}/list.m3u");
    let mut t = Term::spawn("ports-tty", true, &args(&[&list]), Stdio::null(), &[]);
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(1), "{}", t.output());
    wait_for_trace(&t.trace, "refused ", 3);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Ports of UDP a process holds.
fn udp_ports(pid: u32) -> Vec<String> {
    let links = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .into_iter()
        .flatten()
        .flatten();
    let links = links.filter_map(|e| std::fs::read_link(e.path()).ok()?.to_str().map(str::to_owned));
    let own: Vec<String> = links
        .filter_map(|l| l.strip_prefix("socket:[")?.strip_suffix(']').map(str::to_owned))
        .collect();
    let tables = ["udp", "udp6"].map(|t| std::fs::read_to_string(format!("/proc/{pid}/net/{t}")).unwrap_or_default());
    let rows = tables.iter().flat_map(|t| t.lines().skip(1));
    rows.map(|row| row.split_whitespace().collect::<Vec<_>>())
        .filter(|row| own.iter().any(|inode| inode == row[9]))
        .map(|row| row[1].to_owned())
        .collect()
}

/// Where the player waits for packets, or nothing when it ends without that.
fn waits_at(args: &[&str]) -> Option<Vec<String>> {
    let mut t = Term::spawn("inner-ports-tty", true, args, Stdio::null(), &[]);
    let start = Instant::now();
    while start.elapsed() < PATIENCE {
        let ports = udp_ports(t.child.id());
        if !ports.is_empty() {
            return Some(ports);
        }
        if t.child.try_wait().unwrap().is_some() {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("{args:?} neither opened nor ended: {}", t.output());
}

/// An RTSP server that refuses all but a transmission to a group, and names
/// this machine as the group. Returns its address and what it was asked for.
fn serve_to_a_group(port: u16) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::BufRead;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("rtsp://{}/film", listener.local_addr().unwrap());
    let (own, asked) = (base.clone(), Arc::<std::sync::Mutex<Vec<String>>>::default());
    let log = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = std::io::BufReader::new(stream.try_clone().unwrap())
                .lines()
                .map_while(Result::ok);
            while let Some(request) = lines.next() {
                let head: Vec<String> = lines.by_ref().take_while(|line| !line.is_empty()).collect();
                let field = |name: &str| head.iter().find_map(|l| l.strip_prefix(name)).unwrap_or_default();
                let (mut status, mut more, mut body) = ("200 OK", "Session: 1\r\n".to_owned(), "");
                if request.starts_with("DESCRIBE") {
                    body = "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=x\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\n\
                            m=video 0 RTP/AVP 33\r\na=control:track\r\n";
                    let size = body.len();
                    more =
                        format!("Content-Type: application/sdp\r\nContent-Base: {own}/\r\nContent-Length: {size}\r\n");
                } else if request.starts_with("SETUP") {
                    let transport = field("Transport: ").to_owned();
                    if transport.contains("multicast") {
                        let to = format!("destination=127.0.0.1;port={port}-{}", port + 1);
                        more += &format!("Transport: RTP/AVP;multicast;{to};ttl=0\r\n");
                    } else {
                        status = "461 Unsupported Transport";
                    }
                    log.lock().unwrap().push(transport);
                }
                let answer = format!("RTSP/1.0 {status}\r\nCSeq: {}\r\n{more}\r\n{body}", field("CSeq: "));
                if stream.write_all(answer.as_bytes()).is_err() {
                    break;
                }
            }
        }
    });
    (base, asked)
}

#[test]
fn a_server_never_says_where_to_listen() {
    let dir = scratch("inner-late");
    let (base, _) = serve(dir.clone());
    let port = |i: u16| 49600 + (std::process::id() % 100) as u16 * 10 + i;
    // The parts of such a film open while it plays, when the sound that waits
    // beside it has its permission.
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg.args(["-v", "error", "-i", &clip(6), "-an", "-c", "copy", "-f", "dash"]);
    assert!(ffmpeg.arg(dir.join("film.mpd")).status().unwrap().success());
    let quoted = |address: String| format!("%{}%{address}", address.len());
    let edl = format!(
        "# mpv EDL v0\n!mp4_dash,init={}\n{},0,2\n{},2,20\n",
        quoted(format!("{base}/init-stream0.m4s")),
        quoted(format!("{base}/chunk-stream0-00001.m4s")),
        quoted(format!("rist://@127.0.0.1:{}", port(0))),
    );
    std::fs::write(dir.join("late.mkv"), edl).unwrap();
    let sound = format!(r#","audio_files":["srt://127.0.0.1:{}"]"#, port(2));
    let (session, _) = manifest(&dir, &format!("{base}/late.mkv"), &sound, None);
    let ports = waits_at(&["--session", session.to_str().unwrap()]);
    assert_eq!(ports, None, "the late part, or the sound with its permission");

    let (camera, asked) = serve_to_a_group(port(4));
    let list = dir.join("list.m3u");
    std::fs::write(&list, format!("#EXTM3U\n{camera}\n")).unwrap();
    for by in ["lavf", "udp_multicast", "udp"] {
        let option = format!("engine.options.rtsp-transport=\"{by}\"");
        let ports = waits_at(&args(&["--set", &option, list.to_str().unwrap()]));
        // FFmpeg takes a pair for as long as it asks with it.
        let named = format!("{:04X}", port(4));
        assert!(!ports.unwrap_or_default().iter().any(|p| p.ends_with(&named)), "{by}");
        let asked = std::mem::take(&mut *asked.lock().unwrap());
        assert!(!asked.iter().any(|t| t.contains("multicast")), "{by}: {asked:?}");
    }
    // Nor does one that sends the sound for a caller's film. It is asked for
    // packets, as the setting says.
    let sound = format!(r#","audio_files":["{camera}"]"#);
    let (session, _) = manifest(&dir, &clip(30), &sound, None);
    let option = "engine.options.rtsp-transport=\"lavf\"";
    let own = ["--session", session.to_str().unwrap(), "--set", option];
    let mut t = Term::spawn("inner-sound-tty", true, &own, Stdio::null(), &[]);
    let start = Instant::now();
    while asked.lock().unwrap().len() < 2 {
        assert!(start.elapsed() < PATIENCE, "{:?}", asked.lock().unwrap());
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(300));
    t.send(b"q");
    t.wait_exit(PATIENCE);
    let asked = asked.lock().unwrap();
    assert!(
        asked[0].contains("client_port") && asked[1].contains("TCP") && asked.len() == 2,
        "{asked:?}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn what_a_server_sends_opens_no_port_here() {
    let dir = scratch("inner-ports");
    let (base, _) = serve(dir.clone());
    let port = |i: u16| 48600 + (std::process::id() % 100) as u16 * 10 + i;
    let sdp = |name: &str, port: u16| {
        let text =
            format!("v=0\no=- 0 0 IN IP4 127.0.0.1\ns=x\nc=IN IP4 127.0.0.1\nt=0 0\nm=video {port} RTP/AVP 33\n");
        std::fs::write(dir.join(name), text).unwrap();
    };
    sdp("film.mkv", port(0));
    sdp("typed.sdp", port(2));
    let part = |name: &str, address: String| {
        let text = format!("# mpv EDL v0\n%{}%{address}\n", address.len());
        std::fs::write(dir.join(name), text).unwrap();
        format!("{base}/{name}")
    };
    let parts = [
        format!("{base}/film.mkv"),
        part("rtp.mkv", format!("rtp://127.0.0.1:{}", port(4))),
        part("srt.mkv", format!("srt://127.0.0.1:{}?mode=listener", port(6))),
        part("rist.mkv", format!("rist://@127.0.0.1:{}", port(7))),
        part("sdp.mkv", format!("{base}/typed.sdp")),
        part("list.sdp", format!("rtp://127.0.0.1:{}", port(8))),
    ];
    std::fs::write(dir.join("list.m3u"), format!("#EXTM3U\n{}\n", parts.join("\n"))).unwrap();
    let list = format!("{base}/list.m3u");
    // mpv drops what follows a separator too many in an option.
    let comma = "engine.options.stream-lavf-o='probesize=1000000,'";
    let colon = r#"engine.options.stream-lavf-o='user_agent="x":'"#;
    let opens = |source: &str| waits_at(&args(&["--set", comma, source]));
    for source in parts.iter().chain([&list]) {
        assert_eq!(opens(source), None, "{source}");
    }
    assert_eq!(waits_at(&args(&["--set", colon, &parts[3]])), None);
    // Somebody typed these, and they say where to wait.
    for typed in [
        format!("{base}/typed.sdp"),
        format!("rtp://127.0.0.1:{}", port(4)),
        format!("srt://127.0.0.1:{}?mode=listener", port(6)),
        format!("rist://@127.0.0.1:{}", port(7)),
        format!("udp://127.0.0.1:{}", port(8)),
    ] {
        assert!(opens(&typed).is_some(), "{typed}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}
