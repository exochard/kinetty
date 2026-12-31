//! Subtitles, the dialogue panel and hearing a line again.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::harness::{
    BIN, SHELL_JOB, STATION, Term, args, captioned, clip, ffmpeg, manifest, paused, scratch, wait_for_trace,
};

#[test]
fn dialogue_says_when_there_is_none() {
    let mut t = Term::spawn("no-dialogue", true, &args(&[&clip(30)]), Stdio::null(), &[]);
    assert!(t.playing());
    t.send(b"D");
    wait_for_trace(&t.trace, "say No subtitles", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn a_choice_of_captions_goes_on_to_the_next_episode() {
    let dir = scratch("season");
    for episode in ["one", "two"] {
        std::fs::copy(clip(30), dir.join(format!("{episode}.mkv"))).unwrap();
        for lang in ["de", "en", "it"] {
            let cue = format!("1\n00:00:00,000 --> 00:00:29,000\n{lang}\n");
            std::fs::write(dir.join(format!("{episode}.{lang}.srt")), cue).unwrap();
        }
    }
    let mut t = Term::spawn("season-tty", true, &args(&[dir.to_str().unwrap()]), Stdio::null(), &[]);
    assert!(t.playing());
    t.send(b":sub it\r");
    let chosen = |rows: &[String]| rows.iter().any(|r| r.contains("subs ita") || r.contains("subs it"));
    t.see("the Italian captions", chosen);
    t.send(b":n\r");
    wait_for_trace(&t.trace, "file loaded", 2);
    t.send(b" ");
    let two = |rows: &[String]| rows.iter().any(|r| r.contains("two")) && chosen(rows);
    t.see("the same choice", two);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn two_tracks_of_subtitles_show_at_once() {
    let dir = scratch("two-subs");
    let film = dir.join("film.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    for lang in ["de", "en"] {
        let cue = format!("1\n00:00:00,000 --> 00:00:29,000\n{lang}\n");
        std::fs::write(dir.join(format!("film.{lang}.srt")), cue).unwrap();
    }
    let mut t = paused("two-subs-tty", &[film.to_str().unwrap()], 160, 45);
    let status = |t: &Term, want: &str| {
        let shown = |r: &String| Some(r.split_once("subs ")?.1.split(' ').next()? == want);
        t.see(want, |rows| rows.iter().any(|r| shown(r) == Some(true)));
    };
    t.send(b":sub en\r");
    status(&t, "en");
    t.send(b":sub2 de\r");
    status(&t, "en+de");
    // The track that shows at the top moves down, and the top is free.
    t.send(b":sub de\r");
    status(&t, "de");
    // The key offers only what is not on the screen, and then nothing.
    t.send(b"S");
    status(&t, "de+en");
    t.send(b"S");
    status(&t, "de");
    t.send(b":sub2 1\r");
    assert!(t.wait_for("already shown"));
    // The same choice in the panel, on the row after the tracks.
    t.send(b"tjjjjl");
    status(&t, "de+en");
    t.escape();
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

/// The lines of a wide film leave black bars above and below the picture. The
/// second subtitles belong in the upper one.
#[test]
fn a_second_line_stands_in_the_bar_above_a_wide_film() {
    let dir = scratch("second-line");
    let film = dir.join("film.mkv");
    ffmpeg(
        &["-f", "lavfi", "-i", "color=black:size=1280x720:rate=10:duration=5"],
        &film,
    );
    let cue = "1\n00:00:00,000 --> 00:00:05,000\nHIGH\n";
    std::fs::write(dir.join("film.en.srt"), cue).unwrap();
    let mut t = paused("second-line-tty", &[film.to_str().unwrap()], 160, 45);
    let still = dir.join("still.png");
    t.send(format!(":sub off\r:sub2 en\r:w {}\r", still.display()).as_bytes());
    wait_for_trace(&t.trace, "say Saved", 1);
    let gray = dir.join("still.gray");
    ffmpeg(
        &["-i", still.to_str().unwrap(), "-f", "rawvideo", "-pix_fmt", "gray"],
        &gray,
    );
    let gray = std::fs::read(gray).unwrap();
    let lit: Vec<usize> = (0..720)
        .filter(|y| gray[y * 1280..][..1280].iter().any(|p| *p > 128))
        .collect();
    // A film of 2.35 to 1 has bars of 87 rows.
    assert!(lit.len() > 10 && lit[0] > 20 && *lit.last().unwrap() < 87, "{lit:?}");
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn the_spoken_line_is_heard_again() {
    let (dir, film) = captioned("replay", STATION.as_bytes());
    let pause = ["--set", "engine.options.pause=yes", "--start"];
    let replay = |name: &str, at: &str, extra: &[&str], keys: &str| {
        let args = args(&[&pause[..], &[at, film.as_str()], extra].concat());
        let mut t = Term::spawn(name, true, &args, Stdio::null(), &[]);
        assert!(t.playing(), "{name}: {}", std::fs::read_to_string(&t.trace).unwrap());
        t.sees("PAUSE");
        t.send(keys.as_bytes());
        t
    };
    let quit = |mut t: Term| {
        t.send(b"q");
        assert_eq!(t.wait_exit(), Some(0));
    };
    // Where from, with what, which keys, and the time it goes on from. The
    // lines start at 3, 8.25 and 15; two rows make the first one.
    let later = ["--set", "engine.options.sub-delay=\"2\""];
    let sooner = ["--set", "engine.options.sub-delay=\"-2\""];
    let cases: [(&str, &[&str], &str, &str); 9] = [
        ("7", &[], "r", "3.000"),
        // The third line has only begun: the one before is meant.
        ("8.4", &[], "r", "3.000"),
        ("9.5", &[], "r", "8.250"),
        // In the silence after a line that line is the last one.
        ("12", &[], "r", "8.250"),
        ("12", &[], "2r", "3.000"),
        ("20", &[], "3r", "3.000"),
        // There is nothing before the first.
        ("3.2", &[], "r", "3.000"),
        // The delay moves the lines, not the film.
        ("11", &later, "r", "10.250"),
        ("7.5", &sooner, "r", "6.250"),
    ];
    for (i, (at, extra, keys, to)) in cases.into_iter().enumerate() {
        let t = replay(&format!("replay-{i}"), at, extra, keys);
        wait_for_trace(&t.trace, &format!("seek {to} absolute"), 1);
        wait_for_trace(&t.trace, "set pause no", 1);
        quit(t);
    }
    let t = replay("replay-none", "7", &["--set", "engine.options.sid=no"], "r");
    wait_for_trace(&t.trace, "say No subtitles selected", 1);
    quit(t);
    let t = replay("replay-early", "1", &[], "r");
    wait_for_trace(&t.trace, "say No line before this one", 1);
    quit(t);
    // Only the track at the top: the delay is its own as well.
    let top = [
        "--set",
        "engine.options.sid=no",
        "--set",
        "engine.options.secondary-sid=\"1\"",
    ];
    let mut t = replay("replay-top", "9.5", &top, ":sd +0.5\r");
    wait_for_trace(&t.trace, "set secondary-sub-delay 0.500", 1);
    t.send(b"r");
    wait_for_trace(&t.trace, "seek 8.750 absolute", 1);
    assert!(!std::fs::read_to_string(&t.trace).unwrap().contains("seek 3.000"));
    quit(t);
    // The one it starts with, too.
    let t = replay("replay-top-later", "11", &[&top[..], &later[..]].concat(), "r");
    wait_for_trace(&t.trace, "set secondary-sub-delay 2.000", 1);
    wait_for_trace(&t.trace, "seek 10.250 absolute", 1);
    quit(t);
    // Inside the film mpv knows a line once it has come by. Opened behind it,
    // the player reads the track, the one at the top as well.
    put_inside(&dir, "talk.srt", &film);
    for (name, extra) in [("replay-inside", &[][..]), ("replay-inside-top", &top[..])] {
        let t = replay(name, "12", extra, "r");
        wait_for_trace(&t.trace, "say Reading dialogue", 1);
        wait_for_trace(&t.trace, "seek 8.250 absolute", 1);
        quit(t);
    }
    // A jump leaves lines out, so the last one mpv has read is not the one
    // before.
    let mut t = replay("replay-jump", "4", &[], ":14\r");
    t.sees("0:14");
    t.send(b"r");
    wait_for_trace(&t.trace, "say Reading dialogue", 1);
    wait_for_trace(&t.trace, "seek 8.250 absolute", 1);
    quit(t);
    // Captions can be early by more than the film has run.
    let early = ["--set", "engine.options.sub-delay=\"-5\""];
    let t = replay("replay-early", "2", &early, "r");
    wait_for_trace(&t.trace, "say Again from 0:00", 1);
    quit(t);
}

#[test]
fn a_sign_inside_a_film_is_not_heard_again() {
    let (dir, film) = captioned("replay-sign", b"");
    let _ = std::fs::remove_file(dir.join("talk.srt"));
    let head = "[Script Info]\nScriptType: v4.00+\n[V4+ Styles]\n\
                Format: Name, Fontname, Fontsize\nStyle: D,Sans,20\n[Events]\n\
                Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
    let row = |start: u32, text: &str| {
        format!(
            "Dialogue: 0,0:00:{start:02}.00,0:00:{:02}.00,D,,0,0,0,,{text}\n",
            start + 1
        )
    };
    let rows = [row(3, "One"), row(6, "Two"), row(9, "{\\pos(20,20)}SHOP")].concat();
    std::fs::write(dir.join("talk.ass"), head.to_owned() + &rows).unwrap();
    put_inside(&dir, "talk.ass", &film);
    let mut t = paused("replay-sign-tty", &["--start", "12", &film], 120, 40);
    t.send(b"r");
    wait_for_trace(&t.trace, "say Reading dialogue", 1);
    wait_for_trace(&t.trace, "seek 6.000 absolute", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

/// Move the captions beside a film into it.
fn put_inside(dir: &Path, captions: &str, film: &str) {
    let inside = dir.join("inside.mkv");
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-copyts", "-i", film, "-i"])
        .arg(dir.join(captions))
        .args(["-map", "0", "-map", "1", "-c", "copy"])
        .arg(&inside)
        .status()
        .unwrap();
    assert!(made.success());
    std::fs::remove_file(dir.join(captions)).unwrap();
    std::fs::rename(&inside, film).unwrap();
}

#[test]
fn a_line_that_takes_long_to_find_counts_from_the_key() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, film) = captioned("replay-slow", STATION.as_bytes());
    put_inside(&dir, "talk.srt", &film);
    let path = std::env::var("PATH").unwrap();
    let real = std::env::split_paths(&path)
        .map(|p| p.join("ffmpeg"))
        .find(|p| p.is_file());
    let (bin, log) = (dir.join("bin"), dir.join("runs"));
    std::fs::create_dir(&bin).unwrap();
    let slow = format!(
        "#!/bin/sh\necho >> '{}'\nsleep 2\nexec '{}' \"$@\"\n",
        log.display(),
        real.unwrap().display()
    );
    std::fs::write(bin.join("ffmpeg"), slow).unwrap();
    std::fs::set_permissions(bin.join("ffmpeg"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{path}", bin.display());
    let film = args(&["--start", "14", &film]);
    let mut t = Term::spawn("replay-slow-tty", true, &film, Stdio::null(), &[("PATH", &path)]);
    assert!(t.playing());
    // The next line comes while the track is read. Somebody asks again.
    t.send(b"r");
    std::thread::sleep(Duration::from_millis(700));
    t.send(b"r");
    t.sees("Reading dialogue");
    wait_for_trace(&t.trace, "seek ", 1);
    let trace = std::fs::read_to_string(&t.trace).unwrap();
    assert!(trace.contains("seek 8.250 absolute"), "{trace}");
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    // A click means something else, as another key does.
    let mut t = Term::spawn("replay-click-tty", true, &film, Stdio::null(), &[("PATH", &path)]);
    assert!(t.playing());
    t.send(b"r");
    t.sees("Reading dialogue");
    t.send(b"\x1b[<0;60;10M\x1b[<0;60;10m");
    wait_for_trace(&t.trace, "cycle pause", 1);
    std::thread::sleep(Duration::from_millis(2500));
    let trace = std::fs::read_to_string(&t.trace).unwrap();
    assert!(!trace.contains("seek ") && !trace.contains("set pause no"), "{trace}");
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn a_delay_does_not_change_which_lines_are_known() {
    let cues = "1\n00:00:03,000 --> 00:00:04,000\nOne\n\n2\n00:00:07,000 --> 00:00:08,000\nTwo\n\n\
                3\n00:00:28,000 --> 00:00:29,000\nThree\n";
    let (dir, film) = captioned("replay-known", cues.as_bytes());
    put_inside(&dir, "talk.srt", &film);
    let options = ["--start", "4", "--set", "engine.options.sub-delay=\"8\"", &film];
    let mut t = paused("replay-known-tty", &options, 120, 40);
    // Over the second line. The first one is known from before.
    t.send(b":10.1\r");
    t.sees("0:10");
    t.send(b":8x\r ");
    t.see("the film goes on", |s| {
        (16..25).any(|at| s[37].contains(&format!("0:{at}")))
    });
    t.send(b"r");
    // mpv read where the film was, so it may have missed a line before that.
    wait_for_trace(&t.trace, "say Reading dialogue", 1);
    wait_for_trace(&t.trace, "seek 15.000 absolute", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

/// Subtitles that are pictures, as a Blu-ray has them: a white square for each
/// line.
fn picture_captions(lines: &[(f64, f64)]) -> Vec<u8> {
    let mut stream = Vec::new();
    let mut segment = |at: f64, kind: u8, body: &[u8]| {
        stream.extend(b"PG");
        stream.extend(((at * 90000.0) as u32).to_be_bytes());
        stream.extend([0; 4]);
        stream.push(kind);
        stream.extend((body.len() as u16).to_be_bytes());
        stream.extend(body);
    };
    let window = [1, 0, 0, 100, 0, 100, 0, 8, 0, 8];
    for (i, (start, end)) in lines.iter().enumerate() {
        let screen = |step: u8, state: u8, objects: &[u8]| {
            let size = [1, 64, 0, 180, 16];
            [&size[..], &[0, i as u8 * 2 + step, state, 0, 0], objects].concat()
        };
        segment(*start, 0x16, &screen(0, 0x80, &[1, 0, 0, 0, 0, 0, 100, 0, 100]));
        segment(*start, 0x17, &window);
        segment(*start, 0x14, &[0, 0, 1, 235, 128, 128, 255]);
        let rows = [0, 0x88, 1, 0, 0].repeat(8);
        let object = [&[0, 0, 0, 0xc0, 0, 0, rows.len() as u8 + 4, 0, 8, 0, 8][..], &rows].concat();
        segment(*start, 0x15, &object);
        segment(*start, 0x80, &[]);
        segment(*end, 0x16, &screen(1, 0, &[0]));
        segment(*end, 0x17, &window);
        segment(*end, 0x80, &[]);
    }
    stream
}

#[test]
fn a_line_that_is_a_picture_is_heard_again() {
    let dir = scratch("replay-pictures");
    let film = dir.join("film.mkv").to_str().unwrap().to_owned();
    std::fs::copy(clip(30), &film).unwrap();
    std::fs::write(dir.join("lines.sup"), picture_captions(&[(2.0, 4.0), (6.0, 9.0)])).unwrap();
    put_inside(&dir, "lines.sup", &film);
    let open = |name: &str, more: &[&str]| {
        let film = [more, &[&film]].concat();
        let mut t = Term::spawn(name, true, &args(&film), Stdio::null(), &[]);
        assert!(t.playing());
        t
    };
    // Slow enough to meet the second line while it has only begun.
    let slow = ["--start", "5.9", "--set", "engine.options.speed=\"0.1\""];
    let cases = [
        ("0:06", &slow[..], "sub-seek -1 primary"),
        ("0:07", &["--start", "5.5"][..], "sub-seek 0 primary"),
    ];
    for (at, start, asked) in cases {
        let mut t = open(&format!("replay-pictures-{}", &at[2..]), start);
        t.send(b"y");
        t.sees(at);
        t.send(b"r");
        wait_for_trace(&t.trace, asked, 1);
        t.send(b"q");
        assert_eq!(t.wait_exit(), Some(0));
    }
    // Nothing comes before the first, and the seek after it is one of its own.
    let paused = ["--start", "1.5", "--set", "engine.options.pause=yes"];
    let mut t = open("replay-pictures-none", &paused);
    t.send(b"r");
    wait_for_trace(&t.trace, "sub-seek 0 primary", 1);
    t.send(b"h");
    wait_for_trace(&t.trace, "seek 0.000 absolute", 1);
    std::thread::sleep(Duration::from_millis(1500));
    let trace = std::fs::read_to_string(&t.trace).unwrap();
    assert!(!trace.contains("set pause no"), "{trace}");
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn small_captions_leave_less_room_below_themselves() {
    let options = ["--set", "subtitles.scale=0.5", &clip(30)];
    let mut t = paused("half-captions", &options, 100, 30);
    wait_for_trace(&t.trace, "set sub-pos 91", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn captions_stay_readable_in_a_small_window() {
    // 38 units high in a picture of 720: 17 pixels here, and a cell has 20.
    let mut t = paused("small-captions", &[&clip(30)], 57, 16);
    wait_for_trace(&t.trace, "set sub-scale 1.48", 1);
    // Above the three rows of the controls, less what they leave free themselves.
    wait_for_trace(&t.trace, "set sub-pos 85", 1);
    // Three times is the most, for the picture above a panel. What the settings
    // say counts from there, both ways.
    t.send(b"o");
    wait_for_trace(&t.trace, "set sub-scale 3", 1);
    t.send(b"l");
    wait_for_trace(&t.trace, "set sub-scale 3.3", 1);
    t.send(b"hhhhhh");
    t.send(b"\x1b");
    wait_for_trace(&t.trace, "set sub-scale 0.74", 1);
    // In a large window that space is enough, and they stay where they were.
    t.resize(200, 60);
    wait_for_trace(&t.trace, "set sub-scale 0.5", 1);
    wait_for_trace(&t.trace, "set sub-pos 100", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));

    // A size given to mpv stays until somebody changes it here.
    let given = ["--set", "engine.options.sub-scale=\"2\"", &clip(30)];
    let mut t = paused("given-captions", &given, 57, 16);
    t.send(b"o");
    t.sees("Size");
    let trace = t.trace.clone();
    let set = || {
        std::fs::read_to_string(&trace)
            .unwrap()
            .matches("set sub-scale")
            .count()
    };
    assert_eq!(set(), 0);
    t.send(b"l");
    wait_for_trace(&t.trace, "set sub-scale 1.1", 1);
    assert_eq!(set(), 1);
    t.send(b"\x1b");
    t.see("the panel closed", |s| !s.iter().any(|r| r.contains("Size")));
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn sync_starts_on_the_spoken_line_previews_and_undoes() {
    let (dir, video) = captioned("sync", STATION.as_bytes());
    let trace = dir.join("trace.txt");
    let mut t = Term::spawn(
        "sync-tty",
        true,
        &args(&["--start", "4", &video]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    let log = || std::fs::read_to_string(&trace).unwrap();
    assert!(t.playing());
    wait_for_trace(&trace, "file loaded", 1);
    t.send(b" D");
    // Rows that share a time both show, and a comparison is not a tag.
    for line in [
        "Meet me at the station",
        "PLATFORM 3",
        "If 2 < 3 then take the train",
        "Last station",
    ] {
        assert!(t.wait_for(line), "missing {line}");
    }
    t.send(b"=");
    t.sees("= apply");
    assert!(!log().contains("set sub-delay"), "{}", log());
    // Esc takes the offer back and leaves the list. So does moving the cursor.
    t.send(b"\x1b");
    t.see("the list without the offer", |s| {
        let shown = |text: &str| s.iter().any(|row| row.contains(text));
        shown("= sync subtitles") && shown("PLATFORM 3")
    });
    t.send(b"=jk=");
    wait_for_trace(&trace, "raw Char('=')", 3);
    std::thread::sleep(Duration::from_millis(200));
    assert!(!log().contains("set sub-delay"), "{}", log());
    t.send(b"=");
    wait_for_trace(&trace, "set sub-delay ", 1);
    let shift: f64 = log()
        .lines()
        .find_map(|l| l.strip_prefix("set sub-delay ")?.parse().ok())
        .unwrap();
    assert!((1.0..3.0).contains(&shift), "aligned to another line: {shift}");
    t.send(b"u");
    wait_for_trace(&trace, "set sub-delay 0.000", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn a_filter_narrows_as_it_is_typed_and_an_empty_result_keeps_the_panel() {
    let (dir, video) = captioned("filter", STATION.as_bytes());
    let trace = dir.join("trace.txt");
    let mut t = Term::spawn(
        "filter-tty",
        true,
        &args(&["--start", "1", &video]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    assert!(t.playing());
    wait_for_trace(&trace, "file loaded", 1);
    t.send(b" D");
    assert!(t.wait_for("PLATFORM 3"));
    t.send(b"/station");
    // The screen only receives changed cells, so follow the list in the trace.
    wait_for_trace(&trace, "filter kept 2", 1);
    t.send(b"x\r");
    wait_for_trace(&trace, "filter kept 0", 1);
    t.send(b"\x7f\rj\r");
    wait_for_trace(&trace, "seek 15.000", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn captions_in_a_legacy_encoding_read_as_mpv_shows_them() {
    let (dir, video) = captioned("latin", b"1\n00:00:01,000 --> 00:00:09,000\nCaf\xe9 au lait\n");
    let trace = dir.join("trace.txt");
    let mut t = Term::spawn(
        "latin-tty",
        true,
        &args(&["--set", "engine.options.sub-codepage=cp1252", &video]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    assert!(t.playing());
    wait_for_trace(&trace, "file loaded", 1);
    t.send(b" D");
    // Before API 2.6, of mpv 0.42, mpv keeps to itself what it read.
    let report = Command::new(BIN).arg("--report").output().unwrap();
    let report = String::from_utf8(report.stdout).unwrap();
    let minor = report
        .split("client API 2.")
        .nth(1)
        .and_then(|r| r.lines().next()?.parse::<u32>().ok());
    let told = if minor.unwrap() >= 6 {
        "Caf\u{e9} au lait"
    } else {
        "These subtitles are not UTF-8"
    };
    assert!(
        t.wait_for(told),
        "{}",
        t.output().rsplit("Reading").next().unwrap_or("")
    );
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn a_line_in_a_legacy_encoding_is_heard_again() {
    let (_dir, video) = captioned("latin-again", b"1\n00:00:01,000 --> 00:00:02,000\nCaf\xe9 au lait\n");
    let given = ["--set", "engine.options.sub-codepage=cp1252", "--start", "1.5", &video];
    let mut t = Term::spawn("latin-again-tty", true, &args(&given), Stdio::null(), &[]);
    assert!(t.playing());
    std::thread::sleep(Duration::from_millis(1500));
    t.send(b"r");
    wait_for_trace(&t.trace, "say Again from 0:01", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn rapid_subtitle_corrections_survive_immediate_quit() {
    let dir = scratch("delay");
    let (path, result) = manifest(&dir, &clip(30), r#","sub_delay":-1.7"#, None);
    let mut t = Term::spawn(
        "delay-tty",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        &[],
    );
    assert!(t.wait_for("0:30"));
    t.send(b" xxxzq");
    assert_eq!(t.wait_exit(), Some(0));
    let out: serde_json::Value = serde_json::from_slice(&std::fs::read(result).unwrap()).unwrap();
    assert_eq!(out["sub_delay"], -1.5);
}

#[test]
fn a_picture_right_after_the_subtitles_went_has_none() {
    let dir = scratch("hide-and-save");
    let film = dir.join("film.mkv");
    let black = "color=black:size=320x180:rate=25:duration=30";
    ffmpeg(&["-f", "lavfi", "-i", black, "-c:v", "ffv1"], &film);
    std::fs::write(
        dir.join("film.en.srt"),
        "1\n00:00:00,000 --> 00:00:29,000\nMMMMMMMMMMMM\n",
    )
    .unwrap();
    let here = dir.join("here");
    std::fs::create_dir(&here).unwrap();
    let shell = format!("cd '{}' && exec \"$0\" \"$@\"", here.display());
    let all = args(&["--start", "5", film.to_str().unwrap()]);
    let mut t = Term::spawn("hide-and-save-tty", true, &all, Stdio::null(), &[(SHELL_JOB, &shell)]);
    assert!(t.playing());
    t.send(b" ");
    t.sees("PAUSE");
    t.sees("subs en");
    let raw = dir.join("raw");
    for i in 0..12 {
        t.send(b"Vw");
        wait_for_trace(&t.trace, "say Saved", i + 1);
        let file = std::fs::read_dir(&here).unwrap().next().unwrap().unwrap().path();
        ffmpeg(
            &["-i", file.to_str().unwrap(), "-vf", "format=gray", "-f", "rawvideo"],
            &raw,
        );
        std::fs::remove_file(&file).unwrap();
        let white = std::fs::read(&raw).unwrap().iter().filter(|p| **p > 120).count();
        assert_eq!(white > 20, i % 2 == 1, "picture {i} has {white} white points");
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn hidden_subtitles_stay_chosen() {
    let dir = scratch("hidden-subs");
    let film = dir.join("film.mkv");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:size=320x180:rate=25:duration=30",
            "-c:v",
            "ffv1",
        ],
        &film,
    );
    for (lang, said) in [("de", "IIIIIIIIIIII"), ("en", "MMMMMMMMMMMM")] {
        let cue = format!("1\n00:00:00,000 --> 00:00:29,000\n{said}\n");
        std::fs::write(dir.join(format!("film.{lang}.srt")), cue).unwrap();
    }
    let mut t = paused("hidden-subs-tty", &["--start", "5", film.to_str().unwrap()], 160, 45);
    // How much of a saved picture is white.
    let white = |t: &mut Term, name: &str| {
        let file = dir.join(name);
        let saved = std::fs::read_to_string(&t.trace).unwrap().matches("say Saved").count();
        t.send(format!(":w {}\r", file.display()).as_bytes());
        wait_for_trace(&t.trace, "say Saved", saved + 1);
        let raw = dir.join("raw");
        ffmpeg(
            &["-i", file.to_str().unwrap(), "-vf", "format=gray", "-f", "rawvideo"],
            &raw,
        );
        std::fs::read(raw).unwrap().iter().filter(|p| **p > 120).count()
    };
    let shows = |t: &Term, what: &str, there: bool| {
        t.see(what, |s| s.iter().any(|r| r.contains(what)) == there);
    };
    t.send(b":sub off\rV");
    wait_for_trace(&t.trace, "say No subtitles selected", 1);
    t.send(b":sub en\r:sub2 de\r");
    shows(&t, "subs en+de", true);
    let both = white(&mut t, "both.png");
    assert!(both > 50, "{both}");
    t.send(b"V");
    wait_for_trace(&t.trace, "say Subtitles hidden", 1);
    shows(&t, "subs hidden", true);
    // One word on them at a time.
    shows(&t, "subs en", false);
    assert_eq!(white(&mut t, "none.png"), 0);
    // What is said there is still known, and a clip starts without it.
    t.send(b"c");
    t.see("the clip without them", |s| {
        s.iter().any(|r| r.contains("Esc back") && r.contains("subs off"))
    });
    t.escape();
    t.sees("PAUSE");
    // Twice at once is as before.
    t.send(b"VV");
    assert_eq!(white(&mut t, "twice.png"), 0);
    t.send(b"V");
    shows(&t, "subs hidden", false);
    let again = white(&mut t, "again.png");
    assert!(again.abs_diff(both) < both / 5, "{again} {both}");
    // Whoever picks subtitles wants to see them.
    t.send(b"V");
    shows(&t, "subs hidden", true);
    t.send(b":sub de\r");
    shows(&t, "subs hidden", false);
    // mpv may still be on its way to the track.
    let there = (0..20).any(|i| white(&mut t, &format!("picked-{i}.png")) > 20);
    assert!(there, "nothing of the track that was picked");
    // The panel picks one as well.
    t.send(b"V");
    shows(&t, "subs hidden", true);
    t.send(b"tjl");
    shows(&t, "subs hidden", false);
    t.escape();
    // A clip that plays with captions leaves them as they were, at once.
    t.send(b"V");
    shows(&t, "subs hidden", true);
    t.send(b"cs ");
    t.sees("Space stop");
    let shown = std::fs::read_to_string(&t.trace)
        .unwrap()
        .matches("say Subtitles shown")
        .count();
    t.escape();
    t.send(b"V");
    wait_for_trace(&t.trace, "say Subtitles shown", shown + 1);
    shows(&t, "subs hidden", false);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}
