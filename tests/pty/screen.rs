//! What the interface shows at each size of the window.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::harness::{
    LIGHT, PATIENCE, STATION, Term, args, captioned, clip, last_set, manifest, paused, picture, scratch, wait_for_trace,
};

#[test]
fn help_shows_jump_keys_over_video() {
    let source = clip(30);
    let mut t = Term::spawn("help", true, &args(&[&source]), Stdio::null(), &[]);
    assert!(t.wait_for("skip opening"));
    t.send(b" ?");
    assert!(t.wait_for("Keys and commands"));
    // The panel stands beside the picture, which keeps its own columns.
    let screen = t.sees("Previous position");
    let line = |r: &String| r.chars().nth(73) == Some('│');
    assert!(screen[1..39].iter().all(line), "{screen:?}");
    assert!(t.wait_for("Alt-h"));
    assert!(t.wait_for("Alt-l"));
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn paused_controls_show_only_contextual_actions() {
    let source = clip(30);
    let mut t = Term::spawn("controls", true, &args(&[&source]), Stdio::null(), &[]);
    assert!(t.wait_for("skip opening"));
    t.send(b" ");
    t.sees("PAUSE");
    let output = t.output();
    assert!(!output.contains("quit"));
    assert!(output.contains("38;2;"), "expected coloured text");
    // The name stands above the picture and the rest below it: the state and
    // the time on the play head, the timeline and the offer.
    let screen = t.see("the offer", |s| s[39].contains("Tab skip opening"));
    assert!(screen[0].ends_with("fixture-30s.mkv"), "{screen:?}");
    assert!(screen[1..37].iter().all(String::is_empty), "{screen:?}");
    assert!(
        screen[37].contains("  PAUSE  0:0") && screen[37].ends_with("0:30") && screen[38].contains('╋'),
        "{screen:?}"
    );
    // The test terminal is 1200x800. A 16:9 clip fits in 1200x675.
    assert!(t.wait_for("s=1200,v=675,"));
    t.send(b"f");
    assert!(t.wait_for("s=1200,v=800,"));
    t.sees("Fill · crop to terminal");
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

/// The interface stays with the terminal's own colours, greys and one violet;
/// amber means attention and red an error.
#[test]
fn the_default_look_keeps_to_its_few_colours() {
    let source = clip(30);
    for (name, env) in [("dark-look", &[][..]), ("light-look", &[(LIGHT, "1")][..])] {
        let mut t = Term::spawn(name, true, &args(&[&source]), Stdio::null(), env);
        assert!(t.playing());
        t.see("the clock", |s| s.iter().any(|r| r.contains("PLAY")));
        let from = t.output().len();
        for keys in [
            &b" "[..],
            b"o",
            b"\x1bt",
            b"\x1b?",
            b"\x1bi",
            b"\x1b:vol 80",
            b"\x1bMav",
        ] {
            t.send(keys);
            std::thread::sleep(Duration::from_millis(250));
        }
        let output = t.output();
        t.send(b"q");
        assert_eq!(t.wait_exit(), Some(0));
        let mut seen = std::collections::BTreeSet::new();
        for part in output[from..].split("8;2;").skip(1) {
            let mut n = part.split([';', 'm']).map_while(|v| v.parse::<i32>().ok());
            seen.insert([n.next().unwrap(), n.next().unwrap(), n.next().unwrap()]);
        }
        assert!(seen.len() > 5, "{seen:?}");
        for c @ [r, g, b] in seen {
            let grey = c.iter().max().unwrap() - c.iter().min().unwrap() <= 14;
            assert!(grey || (b > r && r > g), "{name}: {c:?} is neither grey nor violet");
        }
    }
}

#[test]
fn the_inspector_distinguishes_the_stream_rate_and_video_clock() {
    let dir = scratch("inspector");
    let (path, _) = manifest(&dir, &clip(30), r#","stream_bps":2160000"#, None);
    let mut t = Term::spawn(
        "inspector-term",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        &[],
    );
    assert!(t.playing());
    t.send(b"i");
    for expected in [
        "Playback inspector",
        "320×180",
        "25.000 fps",
        "Measured video",
        "Declared stream",
        "2.16 Mb/s",
        "Written",
        "Encode + flush",
    ] {
        assert!(t.wait_for(expected), "missing {expected}");
    }
    t.send(b"l");
    t.sees("Player RSS");
    t.send(b"h");
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

/// The rows of the controls: over the timeline, the timeline and under it.
fn controls(screen: &[String]) -> Option<[&str; 3]> {
    let row = screen.iter().position(|r| r.contains('╋'))?;
    Some([&screen[row - 1], &screen[row], &screen[row + 1]])
}

#[test]
fn the_play_head_carries_the_state_the_time_and_the_chapter() {
    for no_color in [false, true] {
        let env = [("NO_COLOR", "1")];
        let (film, env) = (clip(30), if no_color { &env[..] } else { &[] });
        let mut t = Term::spawn(&format!("head-{no_color}"), true, &args(&[&film]), Stdio::null(), env);
        assert!(t.playing());
        t.send(b" :15\r");
        // The words begin where the cross is, and a gap stands where the second
        // chapter begins.
        t.see("the head in the middle", |s| {
            controls(s).is_some_and(|[over, line, under]| {
                let at = |row: &str, word: &str| row.find(word).map(|i| row[..i].chars().count());
                let head = at(line, "╋");
                at(over, "PAUSE  0:15") == head && at(under, "Part A") == head && line.contains("━ ━")
            })
        });
        // Where the space after it ends, they end there.
        t.send(b":29\r");
        t.see("the head at the end", |s| {
            controls(s).is_some_and(|[over, line, under]| {
                let end = |row: &str, word: &str| row.find(word).map(|i| row[..i + word.len()].chars().count());
                let head = end(line, "╋");
                end(over, "PAUSE  0:29") == head && end(under, "Part A") == head
            })
        });
        // A mark keeps its letter.
        t.send(b":20\rMm:15\r");
        t.see("the mark", |s| {
            controls(s).is_some_and(|[_, line, _]| line.contains("─m─"))
        });
        // A precise seek says which part of the film it shows.
        t.send(b"pkkkk");
        t.see("the ends", |s| {
            controls(s).is_some_and(|[over, _, under]| {
                under.contains("zoom 16×")
                    && under.contains("Enter seek")
                    && over.contains("0:14")
                    && over.contains("0:15")
            })
        });
        t.send(b"\x1b");
        t.sees("PAUSE");
        t.send(b"q");
        assert_eq!(t.wait_exit(), Some(0));
    }
}

/// Where the middle of the swell on the timeline is: its row and its column,
/// both from 1. None when it was taken away since.
fn swell(t: &Term) -> Option<(u32, u32)> {
    let out = t.output();
    let at = out.rfind(",i=7,p=1,")?;
    if out[at..].contains("a=d,d=I,i=7,") {
        return None;
    }
    let from = out[..at].rfind("\x1b7\x1b[")?;
    let (place, picture) = out[from + 4..at].split_once('H')?;
    let (row, column) = place.split_once(';')?;
    let width = picture.split_once(",s=")?.1.split(',').next()?;
    let cells = width.parse::<u32>().ok()? / 10;
    Some((row.parse().ok()?, column.parse::<u32>().ok()? + cells / 2))
}

#[test]
fn a_wave_follows_the_pointer_and_sinks_when_it_leaves() {
    let film = clip(30);
    let mut t = paused("wave", &["--set", "ui.hide_after=60", &film], 120, 40);
    assert_eq!(swell(&t), None);
    let line = t.screen()[38].clone();
    for col in [60, 90] {
        t.send(format!("\x1b[<35;{col};39M").as_bytes());
        t.see("a swell at the pointer", |_| {
            swell(&t).is_some_and(|(row, column)| row == 39 && column.abs_diff(col) <= 1)
        });
        // The line under it stays what it is, and so does the time over it.
        assert_eq!(t.screen()[38], line);
        assert!(t.screen()[37].contains("PAUSE  0:0"), "{}", t.screen()[37]);
        t.send(format!("\x1b[<35;{col};38M").as_bytes());
    }
    // On the picture it is not.
    t.send(b"\x1b[<35;60;20M");
    t.see("a line again", |_| swell(&t).is_none());
    // A precise seek has one too.
    t.send(b"p");
    t.see("the swell of a precise seek", |_| swell(&t).is_some());
    t.send(b"\x1b");
    t.see("a line after it", |_| swell(&t).is_none());
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));

    // Without colours a mark on the line is enough.
    let mut t = Term::spawn("no-wave", true, &args(&[&film]), Stdio::null(), &[("NO_COLOR", "1")]);
    assert!(t.playing());
    t.send(b" \x1b[<35;60;39M");
    t.sees(" 0:14 ");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(swell(&t), None);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn a_precise_seek_shows_the_picture_it_looks_at() {
    let (_dir, film) = captioned("precise", STATION.as_bytes());
    let mut t = paused("precise-tty", &["--set", "ui.hide_after=60", &film], 160, 45);
    let from = t.output().len();
    t.send(b"p");
    wait_for_trace(&t.trace, "thumbnail ", 1);
    let preview = |t: &Term| t.output()[from..].contains("i=3,");
    let start = Instant::now();
    while !preview(&t) {
        assert!(start.elapsed() < PATIENCE, "no picture\n{}", t.screen().join("\n"));
        std::thread::sleep(Duration::from_millis(20));
    }
    let raised = |t: &Term| {
        let log = std::fs::read_to_string(&t.trace).unwrap();
        last_set(&log, "sub-pos").and_then(|v| v.parse::<u32>().ok())
    };
    let stand = |t: &Term, done: fn(u32) -> bool| {
        let start = Instant::now();
        while !raised(t).is_some_and(done) {
            assert!(start.elapsed() < PATIENCE, "the captions stand at {:?}", raised(t));
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    // The second time nothing but the key draws, so they move with the preview or
    // not at all.
    for again in [true, false] {
        stand(&t, |at| at < 80);
        t.send(b"\x1b");
        t.sees("PAUSE");
        stand(&t, |at| at > 90);
        if again {
            t.send(b"p");
        }
    }
    t.resize(30, 20);
    t.send(b"pkkkk");
    t.sees("16×");
    t.send(b"\x1b");
    t.sees("PAUSE");
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

/// The key that skips an opening shows for a while where one begins, on the
/// controls and never by itself.
#[test]
fn the_key_to_skip_comes_with_the_status_line() {
    let film = clip(30);
    let row = |t: &Term| t.screen()[39].clone();
    let options = ["--start", "5", "--set", "ui.hide_after=1", &film];
    let mut t = Term::spawn("skip-line", true, &args(&options), Stdio::null(), &[]);
    assert!(t.playing());
    t.see("nothing", |s| s[39].is_empty());
    t.send(b":0\r");
    t.see("the offer", |s| {
        s[39].contains("Tab skip opening") && s[37].contains("0:0")
    });
    t.see("nothing again", |s| s[39].is_empty());
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    // Without room for all its words the offer is shorter, and the others stay.
    let mut t = paused("skip-narrow", &[&film], 20, 12);
    t.send(b":0\rm");
    t.see("the sound", |s| {
        let has = |text: &str| s.concat().contains(text);
        has("Tab skip") && has("muted") && !has("opening")
    });
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    // Where the controls never show, a message has the same words.
    let options = ["--start", "5", "--set", "ui.controls=hidden", &film];
    let mut t = Term::spawn("skip-words", true, &args(&options), Stdio::null(), &[]);
    assert!(t.playing());
    t.send(b":0\r");
    t.see("the offer", |s| s[39].trim() == "Tab skip opening");
    t.see("nothing again", |s| s[39].is_empty());
    assert_eq!(row(&t), "");
    // It waits for the message there is.
    t.send(b":15\r ");
    wait_for_trace(&t.trace, "cycle pause", 1);
    t.send(b":0\r:frobnicate\r");
    t.sees("frobnicate");
    std::thread::sleep(Duration::from_millis(700));
    assert!(row(&t).contains("frobnicate"), "{}", row(&t));
    t.sees("Tab skip opening");
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn the_status_line_keeps_the_title_as_long_as_it_can() {
    let dir = scratch("title");
    let film = dir.join("the-long-way-home.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    let mut t = paused("title-tty", &[film.to_str().unwrap()], 100, 30);
    t.send(b":0\r");
    let has = |s: &[String], words: &[&str]| words.iter().all(|w| s.last().unwrap().contains(w));
    t.see("all of it", |s| {
        has(s, &["Tab skip opening"]) && s[0].contains("the-long-way-home.mkv")
    });
    // A low window has one row for both. The words of the offer go before a
    // letter of the title does.
    t.resize(36, 9);
    t.see("a short offer", |s| {
        has(s, &["the-long-way-home.mkv", "Tab skip"]) && !has(s, &["opening"])
    });
    t.send(b"s");
    t.see("the message", |s| {
        has(s, &["No subtitles"]) && !has(s, &["the-long-way-home"])
    });
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));

    // Of a failure the reason goes first; the playlist has it.
    let notes = dir.join("notes.mp4");
    std::fs::write(&notes, "not a film").unwrap();
    let names = [notes.to_str().unwrap(), film.to_str().unwrap()];
    let quick = ["--set", "ui.controls=always"];
    let mut t = Term::spawn(
        "title-failed",
        true,
        &args(&[&quick[..], &names].concat()),
        Stdio::null(),
        &[],
    );
    t.sees("notes.mp4 did not play: unrecognized file format");
    t.resize(70, 12);
    t.see("both", |s| {
        has(s, &["notes.mp4 did not play: unrecognized file format"]) && s[0].contains("the-long-way-home")
    });
    t.resize(40, 12);
    t.see("less of it", |s| {
        has(s, &["notes.mp4 did not play"]) && !has(s, &["play:"])
    });
    // What a panel shows is not taken for its cause.
    t.send(b"e");
    let list = t.see("the list", |s| s.iter().any(|r| r.contains("did not play: ")));
    assert!(!has(&list, &["notes.mp4"]), "{}", list.join("\n"));
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn names_in_any_script_fit_the_timeline() {
    let dir = scratch("scripts");
    let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
    let names = ["لا".repeat(12), "👍🏽".repeat(3), family.repeat(3), String::new()];
    for (i, name) in names.iter().enumerate() {
        let (film, about) = (dir.join(format!("{i}.mkv")), dir.join(format!("{i}.txt")));
        let part = |start: u32, end: u32, name: &str| {
            format!("[CHAPTER]\nTIMEBASE=1/1\nSTART={start}\nEND={end}\ntitle={name}\n")
        };
        let parts = [part(0, 5, name), part(5, 27, "One"), part(27, 30, name)].concat();
        std::fs::write(&about, format!(";FFMETADATA1\n{parts}")).unwrap();
        let mut ffmpeg = Command::new("ffmpeg");
        ffmpeg.args(["-v", "error", "-i", &clip(30), "-i"]).arg(&about);
        ffmpeg.args(["-map_chapters", "1", "-c", "copy"]).arg(&film);
        assert!(ffmpeg.status().unwrap().success());
        for no_color in ["", "1"] {
            let env = [("NO_COLOR", no_color)];
            // Under the play head, whatever the name before it is made of.
            let film = args(&[film.to_str().unwrap()]);
            let mut t = Term::spawn(&format!("scripts-{i}-{no_color}"), true, &film, Stdio::null(), &env);
            assert!(t.playing(), "{}", t.stderr());
            t.send(b" ");
            for cols in [60, 100, 101] {
                t.resize(cols, 30);
                for (at, name) in [("0:15", "One"), ("0:28", name.as_str())] {
                    t.send(format!(":{at}\r").as_bytes());
                    t.see("the play head", |s| {
                        let row = s.iter().position(|r| r.contains('╋'));
                        // The replay keeps one character of each cell.
                        let first: String = name.chars().take(1).collect();
                        row.is_some_and(|i| s[i - 1].contains(&format!("PAUSE  {at}")) && s[i + 1].contains(&first))
                    });
                }
            }
            t.send(b"q");
            assert_eq!(t.wait_exit(), Some(0), "{}", t.stderr());
        }
    }
}

#[test]
fn a_title_in_a_list_keeps_its_secrets() {
    let dir = scratch("list-title");
    let list = dir.join("list.m3u");
    let secret = "http://u:hidden@h.io/film?key=hidden";
    let body = format!(
        "{}\n#EXTINF:-1,{secret}\n{}\n#EXTINF:-1,{secret}\n{secret}\n",
        clip(6),
        clip(30)
    );
    std::fs::write(&list, format!("#EXTM3U\n{body}")).unwrap();
    let mut t = paused("list-title-tty", &[list.to_str().unwrap()], 120, 40);
    t.send(b"e");
    let screen = t.see("the list", |s| s.iter().filter(|r| r.contains("h.io")).count() > 1);
    assert!(!screen.concat().contains("hidden"), "{}", screen.join("\n"));
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn the_wheel_reaches_both_ends_of_a_panel() {
    let mut t = paused("wheel", &[&clip(30)], 40, 12);
    t.send(b"o");
    let top = t.sees("Subtitles");
    let row = top.iter().position(|r| r.contains("Size")).unwrap() + 1;
    let wheel = |code: u8| format!("\x1b[<{code};20;{row}M");
    // One notch at a time, as a hand turns it.
    for _ in 0..30 {
        t.send(wheel(65).as_bytes());
        std::thread::sleep(Duration::from_millis(15));
    }
    t.sees("Fill the terminal");
    // The focus came along, so the keyboard goes on from what is visible.
    t.send(b"j");
    std::thread::sleep(Duration::from_millis(100));
    t.sees("Fill the terminal");
    t.send(wheel(64).repeat(30).as_bytes());
    let back = t.see("the first heading", |s| s.iter().any(|r| r.contains("Subtitles")));
    assert!(
        back.iter().any(|r| r.contains("› Size") || r.contains("Size")),
        "{back:?}"
    );
    t.send(b"\x1b[<0;20;1Mq");
    let _ = t.wait_exit();
}

#[test]
fn narrow_terminals_keep_the_time_and_a_usable_panel() {
    let mut t = paused("narrow", &["--set", "ui.controls=always", &clip(30)], 18, 7);
    let shown = t.see("the time", |s| s.iter().any(|r| r.contains(" 0:0")));
    assert!(shown.iter().all(|r| r.chars().count() <= 18));
    t.send(b"o");
    t.sees("Size");
    t.send(b"jj");
    t.sees("Delay");
    t.resize(14, 5);
    t.sees("Too small");
    t.resize(120, 40);
    t.sees("Style from the file");
    t.escape();
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn ascii_mode_draws_no_other_interface_characters() {
    let mut t = paused("ascii", &["--set", "ui.glyphs=ascii", &clip(30)], 100, 40);
    let mut plain = |keys: &[u8], text: &str| {
        t.send(keys);
        let screen = t.sees(text);
        let odd: String = screen.concat().chars().filter(|c| !c.is_ascii()).collect();
        assert!(odd.is_empty(), "{odd:?} after {text}\n{}", screen.join("\n").trim_end());
    };
    plain(b"?", "Keys and commands");
    plain(b"lh", "0:0");
    plain(b"o", "Speed");
    plain(b"\x1b[<0;2;2M", "0:0");
    plain(b"Ma", "Mark a");
    plain(b"M", "Set mark");
    plain(b"bv", "Loop start");
    plain(b":speed 2\r", "2.00x");
    plain(b"p", "Enter seek");
    t.escape();
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn words_beside_the_timeline_are_not_part_of_it() {
    let film = clip(30);
    let options = ["--set", "ui.hide_after=60", "--set", "ui.controls=\"always\"", &film];
    let mut t = paused("beside", &options, 120, 40);
    let seeks = |t: &Term| {
        let log = std::fs::read_to_string(&t.trace).unwrap();
        log.lines().filter(|l| l.starts_with("seek ")).count()
    };
    t.send(b":10\r:vol 90\rMm");
    // The letter of a mark shows where the play head is.
    t.see("the volume and the mark", |s| {
        s[39].contains("vol 90") && s[38].contains("\u{2501}m\u{2500}")
    });
    let (before, pauses) = (seeks(&t), || {
        std::fs::read_to_string(&t.trace)
            .unwrap()
            .matches("cycle pause")
            .count()
    });
    let screen = t.screen();
    let at = |row: usize, text: &str| screen[row].split(text).next().unwrap().chars().count() + 2;
    let places = [(at(39, "vol 90"), 40), (at(37, "0:30"), 38), (at(37, "PAUSE"), 38)];
    let count = pauses();
    for (i, (col, row)) in places.into_iter().enumerate() {
        t.send(format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m").as_bytes());
        wait_for_trace(&t.trace, "cycle pause", count + i + 1);
        // Two clicks at one place would be a double one.
        t.send(b"\x1b[<35;5;5M");
    }
    assert_eq!(seeks(&t), before, "a click beside the line moved the film");
    // A near miss is meant for the line.
    t.send(b"\x1b[<0;70;40M\x1b[<0;70;40m");
    t.see("the film moves", |_| seeks(&t) > before);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));

    // Without a wave the time under the pointer shares the row of the state.
    let options = ["--set", "ui.glyphs=\"ascii\"", "--set", "ui.hide_after=60", &film];
    let mut t = paused("tip", &options, 120, 40);
    t.send(b":14\r");
    t.see("the state", |s| s[37].contains("PAUSE  0:14"));
    t.send(b"\x1b[<35;62;39M");
    t.see("the time alone", |s| {
        s[37].contains(" 0:15 ") && !s[37].contains("PAUSE  0:14")
    });
    assert!(t.screen()[37].contains("Part A"), "{}", t.screen()[37]);
    // A mark shows the place on the line, which stays flat.
    assert_eq!(t.screen()[38].chars().nth(61), Some('o'), "{}", t.screen()[38]);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn a_wave_leaves_the_state_and_the_time_in_sight() {
    let film = clip(30);
    let options = ["--set", "ui.hide_after=60", &film];
    let mut t = paused("aside", &options, 120, 40);
    t.send(b":14\r");
    t.see("the state over the line", |s| s[37].contains("PAUSE  0:14"));
    // Right at the play head the time under the pointer has a row of its own.
    t.send(b"\x1b[<35;58;39M");
    t.see("both times, and the chapter under the line", |s| {
        s[36].contains(" 0:14 ") && s[37].contains("PAUSE  0:14") && s[39].contains("Part A")
    });
    t.send(b"\x1b[<35;5;5M");
    t.see("the state alone", |s| {
        !s[36].contains("0:14") && s[37].contains("PAUSE  0:14")
    });
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn without_colours_a_low_window_keeps_the_controls_beside_the_picture() {
    let mut t = Term::spawn(
        "low-plain",
        true,
        &args(&[&clip(30)]),
        Stdio::null(),
        &[("NO_COLOR", "1")],
    );
    assert!(t.playing());
    t.send(b" ");
    t.sees("PAUSE");
    for (rows, free) in [(8, 3), (11, 3), (5, 1)] {
        let count = t.output().matches("a=T,").count();
        t.resize(80, rows);
        t.see("a picture above the controls", |_| {
            let out = t.output();
            let (_, height) = picture(&t);
            out.matches("a=T,").count() > count && height <= u32::from(rows - free) * 20
        });
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn without_colours_the_row_in_focus_still_stands_out() {
    let mut t = Term::spawn(
        "plain-panel",
        true,
        &args(&[&clip(30)]),
        Stdio::null(),
        &[("NO_COLOR", "1")],
    );
    assert!(t.playing());
    t.send(b" o");
    t.sees("Style from the file");
    let focus = |t: &Term| {
        let cells = t.cells();
        let coloured = cells
            .iter()
            .flatten()
            .find(|c| c.look.text.is_some() || c.look.ground.is_some());
        assert!(coloured.is_none(), "{coloured:?}");
        let rows = cells.iter().enumerate();
        let stand_out = rows.filter(|(_, r)| r.iter().filter(|c| c.look.reversed).count() > 10);
        stand_out.map(|(at, _)| at).collect::<Vec<_>>()
    };
    let first = focus(&t);
    assert_eq!(first.len(), 1, "{first:?}\n{}", t.screen().join("\n"));
    t.send(b"j");
    t.see("the focus one row on", |_| focus(&t).len() == 1 && focus(&t) > first);
    t.escape();
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}
