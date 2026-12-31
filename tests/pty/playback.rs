//! Seeking, the command line, marks, loops and the playlist.

use std::io::Write;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::harness::{
    Arrives, SOURCE, TAKEN, Term, args, clip, ffmpeg, manifest, paused, private, scratch, serve_film, wait_for_trace,
};

#[test]
fn the_prompt_keeps_q_and_enter_sends_one_seek() {
    let dir = scratch("prompt-trace");
    let trace = dir.join("trace.txt");
    let trace_s = trace.to_str().unwrap().to_string();
    let media = clip(30);
    let mut t = Term::spawn(
        "prompt",
        true,
        &args(&["--set", "aliases.jump='seek +5'", &media]),
        Stdio::null(),
        &[("KINETTY_TRACE", &trace_s)],
    );
    assert!(t.playing());
    t.send(b" ");
    wait_for_trace(&trace, "cycle pause", 1);
    t.send(b":bogus\r");
    assert!(t.wait_for("command not found"));
    t.send(b":speed 99\r");
    assert!(t.wait_for("speed must be"));
    t.send(b":seek +5q");
    t.sees(":seek +5q");
    assert!(t.child.try_wait().unwrap().is_none(), "q in the prompt quit playback");
    t.escape();
    t.send(b":jum\t\r");
    wait_for_trace(&trace, "seek ", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    let log = std::fs::read_to_string(&trace).unwrap();
    let seeks: Vec<&str> = log.lines().filter(|l| l.starts_with("seek ")).collect();
    assert_eq!(seeks.len(), 1, "{log}");
    assert!(seeks[0].ends_with(" absolute"), "{log}");
    assert_eq!(log.lines().filter(|l| *l == "cycle pause").count(), 1, "{log}");
}

#[test]
fn a_loop_ends_with_its_file() {
    let dir = scratch("loop-next");
    let trace = dir.join("trace.txt");
    let (first, second) = (clip(6), clip(30));
    let mut t = Term::spawn(
        "loop-next-tty",
        true,
        &args(&["--no-history", &first, &second]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    assert!(t.playing());
    wait_for_trace(&trace, "file loaded", 1);
    assert!(t.wait_for("0:06"));
    t.send(b" :1\rv:2\rv");
    wait_for_trace(&trace, "say Loop 0:01", 1);
    t.send(b">");
    wait_for_trace(&trace, "file loaded", 2);
    t.send(b":4x\r ");
    // Two seconds of media at this speed would have wrapped several times.
    std::thread::sleep(Duration::from_millis(1500));
    t.send(b" y");
    wait_for_trace(&trace, "say Copy requested", 1);
    let log = std::fs::read_to_string(&trace).unwrap();
    let at = log
        .lines()
        .find_map(|l| l.strip_prefix("say Copy requested · 0:"))
        .unwrap();
    assert!(at.parse::<f64>().unwrap() > 2.2, "still looping at {at}\n{log}");
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn navigation_keeps_marks_and_requests_an_episode() {
    let dir = scratch("nav");
    let path = dir.join("session.json");
    let result = dir.join("result.json");
    let sub = dir.join("main.vtt");
    std::fs::write(
        &sub,
        "WEBVTT\n\n00:04.000 --> 00:06.000\nHello\n\n00:09.000 --> 00:12.000\nHello\n",
    )
    .unwrap();
    let body = serde_json::json!({
        "contract":1,"source":clip(30),"result":result,
        "options":{"ao":"null","hwdec":"no"},"sub_files":[{"path":sub,"lang":"eng"}],
        "episodes":[["1","First"],["2","Second"]],"episode":"1","marks":{"a":2.0}
    });
    private(&path, &body.to_string());
    let trace = dir.join("trace.txt");
    let mut t = Term::spawn(
        "nav-tty",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    assert!(!t.sees("subs en").is_empty());
    t.send(b" /hello\r");
    assert!(
        t.wait_for("1/2"),
        "{}",
        t.output().chars().rev().take(180).collect::<String>()
    );
    t.send(b"Mb");
    assert!(t.wait_for("Mark b"));
    t.send(b"vnvv'a:b 99\r");
    assert!(t.wait_for("no such episode"));
    t.send(b":ls\r");
    assert!(t.wait_for("Second"));
    t.send(b":b 2\r");
    assert_eq!(t.wait_exit(), Some(0));
    let r: serde_json::Value = serde_json::from_slice(&std::fs::read(result).unwrap()).unwrap();
    assert_eq!(r["reason"], "episode");
    assert_eq!(r["episode"], "2");
    assert_eq!(r["marks"]["b"], 4.0);
    assert!(!t.dir.join("state/kinetty").exists());
    let log = std::fs::read_to_string(trace).unwrap();
    for event in [
        "set ab-loop-a 4",
        "set ab-loop-b 9",
        "set ab-loop-b no",
        "set ab-loop-a no",
        "seek 2.000 absolute",
    ] {
        assert!(log.lines().any(|line| line == event), "{event} missing from {log}");
    }
}

#[test]
fn a_seek_to_what_has_not_arrived_says_that_it_waits() {
    let film = serve_film(&clip(30), Arrives::WithGap);
    let hide = ["--set", "ui.hide_after=1"];
    let mut t = Term::spawn(
        "gap",
        true,
        &args(&[&[film.as_str()][..], &hide].concat()),
        Stdio::null(),
        &[],
    );
    assert!(t.playing(), "{}", t.output());
    let state = |screen: &[String]| {
        let waits = |row: &String| row.contains("WAIT  0:21  seeking") && row.ends_with("0:30");
        screen.iter().any(waits)
    };
    t.see("the end of the opening", |screen| !state(screen));
    t.send(b"70%");
    t.see("WAIT", state);
    // It stays for as long as nothing comes, whatever the controls do.
    std::thread::sleep(Duration::from_secs(3));
    assert!(state(&t.screen()), "{}", t.screen().join("\n"));
    // Back where the film is there, the controls go as they always do.
    t.send(b"gg");
    t.see("no controls", |screen| screen.iter().all(|row| !row.contains("0:30")));
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn counted_motions_repeat_history_and_custom_keys() {
    let dir = scratch("motions-trace");
    let trace = dir.join("trace.txt");
    let media = clip(30);
    let mut t = Term::spawn(
        "motions",
        true,
        &args(&["--set", "keys.playback.7='mute'", &media]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    assert!(t.playing());
    t.send(b" ");
    wait_for_trace(&trace, "cycle pause", 1);
    t.send(b"gg2l50%3h7G101%");
    assert!(t.wait_for("percentage from 0 to 100"));
    t.send(b":20%\r:bogus\r@:");
    wait_for_trace(&trace, "seek ", 7);
    t.send(b":+2\r");
    wait_for_trace(&trace, "seek ", 8);
    t.send(b"@:");
    wait_for_trace(&trace, "seek ", 9);
    t.send(b":20\x12\rq");
    assert_eq!(t.wait_exit(), Some(0));
    let log = std::fs::read_to_string(&trace).unwrap();
    let seeks: Vec<_> = log.lines().filter_map(|line| line.strip_prefix("seek ")).collect();
    assert_eq!(
        seeks,
        [
            "0.000 absolute",
            "10.000 absolute",
            "15.000 absolute",
            "0.000 absolute",
            "29.500 absolute",
            "6.000 absolute",
            "6.000 absolute",
            "8.000 absolute",
            "10.000 absolute",
            "6.000 absolute"
        ],
        "{log}"
    );
    assert!(log.lines().any(|line| line == "cycle mute"));
}

#[test]
fn standalone_directory_playlist_can_be_edited_and_navigated() {
    let dir = scratch("queue");
    let trace = dir.join("trace.txt");
    let media = dir.join("media");
    std::fs::create_dir(&media).unwrap();
    for (name, seconds) in [("alpha.mkv", 30), ("bravo.mkv", 10), ("charlie.mkv", 6)] {
        std::os::unix::fs::symlink(clip(seconds), media.join(name)).unwrap();
    }
    let mut t = Term::spawn(
        "playlist",
        true,
        &args(&[media.to_str().unwrap()]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    assert!(t.playing(), "{}", t.output());
    t.send(b" :ls\r");
    assert!(t.wait_for("charlie.mkv"), "{}", t.output());
    t.send(b"d");
    assert!(t.wait_for("Keep the playing item"), "{}", t.output());
    // Move bravo below charlie, remove it and play the new second entry.
    t.send(b"jJdh:b 3\r");
    wait_for_trace(&trace, "say no such playlist item", 1);
    t.send(b":b 2\r");
    wait_for_trace(&trace, "file loaded", 2);
    t.send(b"50%");
    wait_for_trace(&trace, "seek ", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    let log = std::fs::read_to_string(trace).unwrap();
    assert!(log.lines().any(|line| line == "seek 3.000 absolute"), "{log}");
    assert_eq!(std::fs::read_dir(media).unwrap().count(), 3);
}

#[test]
fn paused_prompt_draws_the_last_key_without_another_event() {
    let mut t = Term::spawn("prompt-latency", true, &args(&[SOURCE]), Stdio::null(), &[]);
    assert!(t.playing());
    t.send(b" /");
    t.sees("/█");
    // A key right behind another falls between two draws. Without its own
    // wake-up it waits for the 250 ms idle tick, every time. A busy machine
    // can delay a pair, so most of them count.
    let pairs = [("Ω", "Ж"), ("ß", "λ"), ("Ю", "Ψ"), ("Д", "Σ"), ("Ф", "Θ")];
    let prompt = pairs.iter().filter(|(first, second)| {
        std::thread::sleep(Duration::from_millis(300));
        t.send(first.as_bytes());
        std::thread::sleep(Duration::from_millis(8));
        t.send(second.as_bytes());
        t.wait_for_within(second, Duration::from_millis(200))
    });
    assert!(prompt.count() >= 3);
    t.escape();
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn jumps_follow_commands_and_percentage_keys() {
    let dir = scratch("jumps");
    let trace = dir.join("trace");
    let mut t = Term::spawn(
        "jump-keys",
        true,
        &args(&[&clip(30)]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    assert!(t.playing());
    t.send(b" 20%:15\r");
    wait_for_trace(&trace, "seek 15.000", 1);
    t.send(b"\x1bh");
    wait_for_trace(&trace, "seek 6.000", 2);
    t.send(b"\x1bl");
    wait_for_trace(&trace, "seek 15.000", 2);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn quick_steps_add_up_before_mpv_confirms_them() {
    let dir = scratch("steps");
    for name in ["one.srt", "two.srt", "three.srt"] {
        std::fs::write(dir.join(name), "1\n00:00:00,000 --> 00:00:05,000\nHello\n").unwrap();
    }
    let list = |name| dir.join(name).to_str().unwrap().to_owned();
    let subs = format!(
        "engine.options.sub-files={}:{}:{}",
        list("one.srt"),
        list("two.srt"),
        list("three.srt")
    );
    let mut t = Term::spawn(
        "steps-tty",
        true,
        &args(&["--set", &subs, &clip(30)]),
        Stdio::null(),
        &[],
    );
    assert!(t.playing());
    t.send(b" ");
    wait_for_trace(&t.trace, "cycle pause", 1);
    for (keys, last) in [
        (b"kkkjk".as_slice(), "set volume 115"),
        (b"}}}{", "set speed 1.2"),
        (b":volume +5\r:volume +5\r", "set volume 125"),
        (b":speed +0.5\r:speed +0.5\r", "set speed 2.2"),
        (b":sub 1\rss", "set sid 3"),
        (b"s", "set sid no"),
    ] {
        t.send(keys);
        wait_for_trace(&t.trace, last, 1);
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn times_reach_the_last_frame_and_forward_never_goes_back() {
    let mut t = paused("last-frame", &[&clip(10)], 120, 40);
    t.send(b":9.9\r");
    wait_for_trace(&t.trace, "seek 9.900 absolute", 1);
    t.send(b"l");
    std::thread::sleep(Duration::from_millis(150));
    t.send(b"Ma");
    wait_for_trace(&t.trace, "say Mark a", 1);
    let log = std::fs::read_to_string(&t.trace).unwrap();
    assert!(!log.contains("seek 9.5"), "{log}");
    t.send(b":99\r");
    wait_for_trace(&t.trace, "seek 9.96", 1);
    // Jumping to the end leaves room to see it.
    t.send(b"G");
    wait_for_trace(&t.trace, "seek 9.500 absolute", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn a_drag_lands_where_the_button_is_released() {
    let mut t = paused("release", &[&clip(30)], 42, 12);
    t.see("the timeline", |s| s[10].starts_with("  ╋"));
    // Column 32 of 42, 1-based, is cell 29 of 37.
    t.send(b"\x1b[<0;12;11M\x1b[<32;22;11M\x1b[<0;32;11m");
    wait_for_trace(&t.trace, "seek 23.514 absolute", 1);
    // A release beside the row keeps following the column.
    t.send(b"\x1b[<0;12;11M\x1b[<32;22;11M\x1b[<0;12;4m");
    wait_for_trace(&t.trace, "seek 7.297 absolute", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

/// Without an index a seek begins where it was asked to, and here no whole
/// picture follows. mpv takes that for the end of the film.
#[test]
fn a_seek_behind_the_last_whole_picture_does_not_end_a_recording() {
    let dir = scratch("behind");
    for (name, seeks) in [("air.ts", "default"), ("air.mpg", "no")] {
        let film = dir.join(name);
        let picture = "testsrc2=size=320x180:rate=25:duration=10";
        let coded = ["-c:v", "libx264", "-g", "500", "-sc_threshold", "0"];
        ffmpeg(&[&["-f", "lavfi", "-i", picture][..], &coded].concat(), &film);
        let seeks = format!("engine.options.hr-seek=\"{seeks}\"");
        let mut t = paused(name, &["--set", &seeks, film.to_str().unwrap()], 42, 12);
        let mut stays = |keys: &[u8], time: &str| {
            t.send(keys);
            // An ended film takes the player with it in far less.
            std::thread::sleep(Duration::from_secs(1));
            assert!(t.child.try_wait().unwrap().is_none(), "{name} ended for {time}");
            t.see(time, |s| s.iter().any(|row| row.contains(&format!("PAUSE  {time}"))));
        };
        stays(b":6\r", "0:06");
        stays(b"l", "0:09");
        // Held on the timeline, and then released.
        stays(b"\x1b[<0;12;11M\x1b[<32;32;11M", "0:07");
        stays(b"\x1b[<0;32;11m", "0:07");
        t.send(b"q");
        assert_eq!(t.wait_exit(), Some(0));
    }
}

#[test]
fn a_film_without_a_picture_shows_its_controls_at_once() {
    let dir = scratch("sound");
    let sound = dir.join("sound.flac");
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-f", "lavfi", "-i", "sine=duration=20"])
        .arg(&sound)
        .status()
        .unwrap();
    assert!(made.success());
    let mut t = Term::spawn("sound-tty", true, &args(&[sound.to_str().unwrap()]), Stdio::null(), &[]);
    t.sees("0:20");
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn a_key_before_the_media_opens_says_so() {
    // The pipe stays empty, so the player waits like on a slow connection.
    let mut t = Term::spawn("early", true, &args(&["-"]), Stdio::piped(), &[]);
    assert!(t.wait_for(TAKEN));
    t.send(b"l");
    wait_for_trace(&t.trace, "say Waiting for media", 1);
    t.send(b":15\r");
    wait_for_trace(&t.trace, "say Waiting for media", 2);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn a_film_without_an_end_plays_like_one_of_unknown_length() {
    let dir = scratch("endless");
    let film = dir.join("film.mkv");
    let mut bytes = std::fs::read(clip(30)).unwrap();
    // The Duration element of a Matroska file and its eight bytes.
    let at = bytes.windows(3).position(|w| w == [0x44, 0x89, 0x88]).unwrap() + 3;
    bytes[at..at + 8].copy_from_slice(&f64::INFINITY.to_be_bytes());
    std::fs::write(&film, bytes).unwrap();
    let mut t = Term::spawn(
        "endless-tty",
        true,
        &args(&[film.to_str().unwrap()]),
        Stdio::null(),
        &[],
    );
    assert!(t.playing());
    // Each is drawn before the next one comes.
    t.send(b" p");
    wait_for_trace(&t.trace, "say Preview needs a seekable timeline", 1);
    t.send(b"50%");
    wait_for_trace(&t.trace, "say ", 2);
    t.send(b"i");
    t.sees("Playback inspector");
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0), "{}", t.output());
}

#[test]
fn a_stream_that_breaks_off_did_not_end() {
    use std::io::BufRead;
    let film = std::fs::read(clip(30)).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let source = format!("http://{}/film.mkv", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let lines = std::io::BufReader::new(stream.try_clone().unwrap()).lines();
            let head: Vec<String> = lines.map_while(Result::ok).take_while(|l| !l.is_empty()).collect();
            let later = |l: &String| l.to_lowercase().starts_with("range:") && !l.contains("bytes=0-");
            let _ = if head.iter().any(later) {
                stream.write_all(b"HTTP/1.1 500 Gone\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            } else {
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", film.len());
                stream.write_all(&[head.as_bytes(), &film[..film.len() / 10]].concat())
            };
        }
    });
    let dir = scratch("torn");
    let (session, result) = manifest(&dir, &source, "", None);
    let session = ["--session", session.to_str().unwrap()];
    let mut t = Term::spawn("torn-tty", true, &session, Stdio::null(), &[]);
    assert_eq!(t.wait_exit(), Some(1));
    let ended: serde_json::Value = serde_json::from_slice(&std::fs::read(result).unwrap()).unwrap();
    assert_eq!(ended["reason"], "error", "{ended}");
    assert!(ended["position"].as_f64().unwrap() > 1.0, "{ended}");
}

#[test]
fn preview_and_dialogue_only_seek_on_commit() {
    let dir = scratch("embedded");
    let trace = dir.join("trace.txt");
    let sub = dir.join("talk.srt");
    let mkv = dir.join("talk.mkv");
    std::fs::write(
        &sub,
        "1\n00:00:04,000 --> 00:00:06,000\nHello world\n\n2\n00:00:09,000 --> 00:00:12,000\nHello again\n",
    )
    .unwrap();
    assert!(
        std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-i", &clip(30), "-i"])
            .arg(sub)
            .args([
                "-map",
                "0:v",
                "-map",
                "1:s",
                "-c",
                "copy",
                "-disposition:s:0",
                "default"
            ])
            .arg(&mkv)
            .status()
            .unwrap()
            .success()
    );
    let mut t = Term::spawn(
        "embedded-tty",
        true,
        &args(&[mkv.to_str().unwrap()]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    assert!(t.playing());
    wait_for_trace(&trace, "file loaded", 1);
    t.send(b" D");
    assert!(t.wait_for("Hello again"));
    t.send(b"/hello\rj");
    wait_for_trace(&trace, "filter kept ", 1);
    t.send(b"\r");
    wait_for_trace(&trace, "seek 9.000", 1);
    t.send(b"pk.");
    wait_for_trace(&trace, "thumbnail ", 1);
    t.send(b"y");
    assert!(t.wait_for("\x1b]52;c;"));
    t.send(b"\x1b");
    wait_for_trace(&trace, "raw Esc", 1);
    let log = std::fs::read_to_string(&trace).unwrap();
    assert_eq!(log.lines().filter(|l| l.starts_with("seek ")).count(), 1, "{log}");
    t.send(b"Dk==");
    wait_for_trace(&trace, "set sub-delay 5.000", 1);
    t.send(b"p.ll\r");
    wait_for_trace(&trace, "seek ", 2);
    assert!(
        std::fs::read_to_string(&trace)
            .unwrap()
            .lines()
            .any(|l| l.starts_with("seek ") && l.ends_with(" absolute+exact"))
    );
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn a_paste_that_is_too_long_is_left_out_and_said_so() {
    let mut t = paused("paste", &[&clip(6)], 120, 40);
    t.send(b":vol 5");
    t.send(b"\x1b[200~");
    t.send(&vec![b'q'; (1 << 20) + 5]);
    t.send(b"\x1b[201~");
    t.see("what was typed, and why nothing came after it", |s| {
        s.iter().any(|r| r.contains(":vol 5") && r.contains("over 1 MiB"))
    });
    // Only the long one goes, also right behind another.
    t.send(b"\x1b[200~5\x1b[201~");
    t.send(b"\x1b[200~");
    t.send(&vec![b'q'; (1 << 20) + 5]);
    t.send(b"\x1b[201~");
    t.see("both that were short enough", |s| {
        s.iter().any(|r| r.contains(":vol 55") && r.contains("over 1 MiB"))
    });
    t.send(b"\r");
    t.sees("vol 55");
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn tab_completes_what_a_command_takes() {
    let dir = scratch("tab-arguments");
    let film = dir.join("film.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    for lang in ["de", "en"] {
        let cue = format!("1\n00:00:00,000 --> 00:00:29,000\n{lang}\n");
        std::fs::write(dir.join(format!("film.{lang}.srt")), cue).unwrap();
    }
    let config = dir.join("own.toml");
    std::fs::write(
        &config,
        "[profiles.cinema.ui]\nhide_after = 9\n[profiles.night.ui]\nhide_after = 8\n",
    )
    .unwrap();
    for name in ["My Films/deep", "My Fonts", ".hidden", "other"] {
        std::fs::create_dir_all(dir.join("place").join(name)).unwrap();
    }
    for name in [
        "My Films/old.PNG",
        "My Films/old.mp4",
        "My Films/old.txt",
        "My Films/new\x1b.png",
    ] {
        std::fs::write(dir.join("place").join(name), "").unwrap();
    }
    let place = dir.join("place");
    let place = place.to_str().unwrap();
    let mut t = paused(
        "tab-tty",
        &["--config", config.to_str().unwrap(), film.to_str().unwrap()],
        230,
        45,
    );
    // The last row, where the command line is, up to what is said behind it.
    let mut tab = |typed: &str, line: &str, hint: &str| {
        t.send(b"\x15");
        t.send(typed.as_bytes());
        t.see(&format!("{line:?} and {hint:?}"), |s| {
            s.iter().any(|r| {
                r.split_once('█')
                    .is_some_and(|(l, h)| l.trim() == line && h.contains(hint))
            })
        });
    };
    // Ctrl-U needs a line to clear.
    let none = "";
    tab(":sub \t", ":sub", "de  en  next  off");
    tab("sub e\t", ":sub en", "en");
    tab("sub 1\t", ":sub 1", "de");
    tab("sub2 \t", ":sub2", "next  off");
    tab("au x\t", ":au x", "no match");
    tab("ch \t", ":ch", "next  prev  1 Opening  2 Part A");
    tab("ch 2\t", ":ch 2", "Part A");
    tab("pro \t", ":pro", "cinema  night");
    tab("pro c\t", ":pro cinema", "profile cinema");
    tab(
        &format!("w {place}/m\t"),
        &format!(":w {place}/My F"),
        "My Films/  My Fonts/",
    );
    tab(
        &format!("w! {place}/My Fi\t\t"),
        &format!(":w! {place}/My Films/"),
        "deep/  old.PNG",
    );
    tab(
        &format!("cl {place}/My Films/o\t"),
        &format!(":cl {place}/My Films/old.mp4"),
        none,
    );
    tab(&format!("w {place}/.\t"), &format!(":w {place}/.hidden/"), none);
    tab(&format!("w {place}/none/\t"), &format!(":w {place}/none/"), "no match");
    // The code a file has is as good as the short one.
    tab("sub en\t", ":sub en", "en");
    // What was found is gone with the line.
    t.escape();
    t.send(b":sub ");
    t.see("a new line", |s| {
        s.iter().any(|r| r.contains(":sub █") && r.contains("Tab complete"))
    });
    let mut tab = |typed: &str, line: &str, hint: &str| {
        t.send(b"\x15");
        t.send(typed.as_bytes());
        t.see(line, |s| {
            s.iter().any(|r| {
                r.split_once('█')
                    .is_some_and(|(l, h)| l.trim() == line && h.contains(hint))
            })
        });
    };
    // Typing on takes the list away.
    tab("sub \toff", ":sub off", "off");
    t.escape();
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}
