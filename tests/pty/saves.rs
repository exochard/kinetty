//! Pictures and clips on their way to the disk.

use std::process::Stdio;
use std::time::{Duration, Instant};

use super::harness::{
    Cell, Dead, PATIENCE, SHELL_JOB, Term, args, brightness, clip, ffmpeg, mp4s, paused, scratch, termios,
    wait_for_trace,
};

#[test]
fn the_picture_on_the_screen_is_saved_and_replaced_only_when_asked() {
    let dir = scratch("save");
    let film = dir.join("film.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    let mut t = paused("save-tty", &["--start", "10", film.to_str().unwrap()], 160, 45);
    let save = |t: &mut Term, command: &str, says: &str| {
        t.send(format!("{command}\r").as_bytes());
        let start = Instant::now();
        let trace = || std::fs::read_to_string(&t.trace).unwrap();
        while !trace().lines().any(|l| l.starts_with("say ") && l.contains(says)) {
            assert!(start.elapsed() < PATIENCE, "{command}: {}", trace());
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let shot = dir.join("shot.png");
    save(&mut t, &format!(":w {}/shot", dir.display()), "Saved");
    let first = std::fs::read(&shot).unwrap();
    // The film's own size, whatever the terminal's.
    let size = |at: usize| u32::from_be_bytes(first[at..at + 4].try_into().unwrap());
    assert_eq!((&first[1..4], size(16), size(20)), (&b"PNG"[..], 320, 180));
    // A folder gets a file named after the film and the time.
    save(&mut t, &format!(":w {}/", dir.display()), "film-00.00.1");
    wait_for_trace(&t.trace, "say Saved", 2);
    std::fs::write(&shot, "mine").unwrap();
    save(&mut t, &format!(":w {}", shot.display()), "say Not saved: ");
    assert_eq!(std::fs::read(&shot).unwrap(), b"mine");
    // One way to name the file, before, in the refusal and after.
    let short = format!("{}/shot.png", dir.file_name().unwrap().display());
    t.sees(&format!("{short} exists (:w! replaces it)"));
    t.send(format!(":w! {}/config/../shot", dir.display()).as_bytes());
    t.see("the file", |s| {
        s[44].contains(&short) && !s[44].contains("/../shot.png")
    });
    t.send(b"\r");
    wait_for_trace(&t.trace, "say Saved", 3);
    // Not the same bytes: smoothing out bands leaves other grain each time.
    assert_eq!(std::fs::read(&shot).unwrap()[..24], first[..24]);
    save(&mut t, &format!(":w {}/loud.PNG", dir.display()), "loud.PNG  ");
    assert_eq!(std::fs::read(dir.join("loud.PNG")).unwrap()[..24], first[..24]);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn a_picture_on_its_way_is_there_when_the_player_ends() {
    let dir = scratch("saving");
    let shot = dir.join("shot.png");
    let source = "av://lavfi:testsrc2=size=3840x2160:rate=5:duration=60";
    let write = format!(":w! {}\r", shot.display());
    let begun = || {
        let names = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name());
        names.filter(|n| n.to_string_lossy().ends_with(".part")).count()
    };
    for (keys, name) in [
        ("q", "saving-waits"),
        ("qq", "saving-leaves"),
        ("\x03", "saving-ctrl-c"),
    ] {
        std::fs::write(&shot, "mine").unwrap();
        let mut t = paused(name, &[source], 160, 45);
        t.send(write.as_bytes());
        wait_for_trace(&t.trace, "say Saving", 1);
        t.send(keys.as_bytes());
        assert_eq!(t.wait_exit(), Some(0), "{keys:?}");
        let (file, told) = (std::fs::read(&shot).unwrap(), t.stderr());
        if keys == "q" {
            let size = [3840u32.to_be_bytes(), 2160u32.to_be_bytes()].concat();
            assert_eq!((&file[1..4], &file[16..24]), (&b"PNG"[..], &size[..]));
            assert!(file.ends_with(b"IEND\xaeB`\x82") && told.is_empty(), "{told}");
        } else {
            assert_eq!(file, b"mine", "{keys:?}");
            // On a busy machine the player gives up closing, and says it may be.
            let said = ["not saved: ", "may not be saved: "].iter().any(|s| told.contains(s));
            assert!(said && told.contains("shot.png"), "{told}");
        }
        assert_eq!(begun(), 0, "{keys:?} left a file behind");
    }
}

#[test]
fn what_closing_left_unsaved_is_said_on_the_terminal() {
    let dir = scratch("slow-disk");
    let config = dir.join("config.toml");
    std::fs::write(&config, "").unwrap();
    let film = clip(30);
    let args = args(&["--config", config.to_str().unwrap(), &film]);
    let none = Stdio::null;
    let mut t = Term::spawn_with_output("slow-disk-tty", true, &args, none(), none(), true, &[]);
    assert!(t.playing());
    // A pipe nobody writes to answers as a disk that is gone: never. The first
    // look at the file is the player's, the next one the saver's.
    std::fs::remove_file(&config).unwrap();
    let name = std::ffi::CString::new(config.to_str().unwrap()).unwrap();
    // SAFETY: a NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    t.send(b"o");
    t.sees("Subtitles");
    t.send(b"l");
    use std::os::unix::fs::OpenOptionsExt;
    let mut writer = std::fs::OpenOptions::new();
    writer.write(true).custom_flags(libc::O_NONBLOCK);
    let start = Instant::now();
    while writer.open(&config).is_err() {
        assert!(start.elapsed() < PATIENCE, "nobody looked at the file");
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::sleep(Duration::from_millis(300));
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    let told = t.wait_for("may not be saved: the last change of a setting");
    assert!(told, "{}", std::fs::read_to_string(&t.trace).unwrap());
    assert_eq!(termios(&t.slave), t.found);
}

#[test]
fn leaving_waits_for_a_clip_and_leaves_nothing_of_one_given_up() {
    let dir = scratch("clip-quit");
    // Long enough to be caught in the middle.
    let film = dir.join("long.mkv");
    let part = dir.join("part.mkv");
    let noise = "testsrc2=size=1280x720:rate=25:duration=40";
    ffmpeg(&["-f", "lavfi", "-i", noise, "-c:v", "mpeg4", "-q:v", "3"], &part);
    // Long enough to be on its way for as long as the other one is announced.
    ffmpeg(
        &["-stream_loop", "7", "-i", part.to_str().unwrap(), "-c", "copy"],
        &film,
    );
    for (name, leave) in [("whole", &b"q"[..]), ("none", b"q"), ("cut", b"\x03"), ("stay", b"q")] {
        let trace = dir.join(format!("trace-{name}"));
        let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
        let mut t = Term::spawn(
            name,
            true,
            &args(&["--set", "ui.full_terminal=true", film.to_str().unwrap()]),
            Stdio::null(),
            &env,
        );
        assert!(t.playing());
        t.send(b" :0\rv:59\rv");
        t.send(format!(":clip {}/{name}\r\r", dir.display()).as_bytes());
        wait_for_trace(&trace, "say Saving", 1);
        t.see("how far it is", |s| s.iter().any(|r| r.contains('%')));
        t.send(leave);
        if name == "none" {
            t.sees("q leaves without it");
            let painted = |c: &Cell| c.look.ground.is_some();
            assert!(!t.cells().iter().flatten().any(painted), "the question has a bar");
            t.send(b"q");
        }
        if name == "stay" {
            t.sees("Esc stays");
            // The film stands still, and no key but those two does anything.
            t.send(b" l:0\rq");
            assert!(t.wait_exit().is_some());
            let told = std::fs::read_to_string(&trace).unwrap();
            assert_eq!(told.matches("cycle pause").count(), 1, "{told}");
        }
        assert!(t.wait_exit().is_some());
        let whole = dir.join(format!("{name}.mp4"));
        assert_eq!(whole.exists(), name == "whole", "{name}");
        if name == "whole" {
            assert_eq!(brightness(&whole).len(), 59 * 25);
        }
    }
    assert_eq!(mp4s(&dir), ["whole.mp4"]);
}

#[test]
fn whoever_stays_after_all_goes_on_with_the_film() {
    let dir = scratch("clip-stay");
    let film = dir.join("long.mkv");
    let noise = "testsrc2=size=1920x1080:rate=25:duration=120";
    ffmpeg(&["-f", "lavfi", "-i", noise, "-c:v", "mpeg4", "-q:v", "3"], &film);
    let trace = dir.join("trace");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let mut t = Term::spawn(
        "clip-stay-term",
        true,
        &args(&[film.to_str().unwrap()]),
        Stdio::null(),
        &env,
    );
    assert!(t.playing());
    t.send(format!(":0\rv:1:58\rv:clip {}/one\r\r", dir.display()).as_bytes());
    wait_for_trace(&trace, "say Saving", 1);
    // Both at once: the player had no time to ask.
    t.send(b"q\x1b[27u:vol 88\r");
    t.sees("vol 88");
    t.send(b"q");
    t.see("the way out and the way back", |s| {
        s.iter()
            .any(|r| r.contains("q leaves without it  Esc stays") && !r.contains("loop "))
            && s.iter().any(|r| r.contains("PAUSE"))
    });
    t.send(b"\x1b");
    t.see("the film again", |s| {
        s.iter().any(|r| r.contains("PLAY")) && !s.iter().any(|r| r.contains("q leaves"))
    });
    // The keys count again.
    t.send(b":vol 77\r");
    t.sees("vol 77");
    t.send(b"\x03");
    assert!(t.wait_exit().is_some());
    assert!(mp4s(&dir).is_empty());
}

#[test]
fn a_picture_is_saved_once_its_folder_is_there() {
    let dir = scratch("later");
    let mut t = paused("later-term", &[&clip(6)], 120, 40);
    let save = format!(":w {}/later/one.png\r", dir.display());
    t.send(save.as_bytes());
    t.sees("no folder");
    std::fs::create_dir(dir.join("later")).unwrap();
    t.send(save.as_bytes());
    wait_for_trace(&t.trace, "say Saved", 1);
    assert!(dir.join("later/one.png").exists());
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

/// A film that takes long to cut, played with a folder to save in.
fn long_film(dir: &std::path::Path) -> std::path::PathBuf {
    let (film, part) = (dir.join("long.mkv"), dir.join("part.mkv"));
    let noise = "testsrc2=size=1280x720:rate=25:duration=40";
    ffmpeg(&["-f", "lavfi", "-i", noise, "-c:v", "mpeg4", "-q:v", "20"], &part);
    let whole = ["-stream_loop", "23", "-i", part.to_str().unwrap(), "-c", "copy"];
    ffmpeg(&whole, &film);
    std::fs::remove_file(part).unwrap();
    film
}

#[test]
fn a_clip_on_its_way_stays_in_sight_until_it_is_cancelled() {
    let dir = scratch("clip-cancel");
    let film = long_film(&dir);
    let trace = dir.join("trace");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let mut t = Term::spawn("cancel", true, &args(&[film.to_str().unwrap()]), Stdio::null(), &env);
    assert!(t.playing());
    t.send(b":cancel\r");
    wait_for_trace(&trace, "say nothing is being saved", 1);
    t.send(b" :0\rv:959\rv");
    for name in ["one", "two"] {
        t.send(format!(":clip {}/{name}\r\r", dir.display()).as_bytes());
    }
    let foot = |t: &Term, what: &str, wants: &dyn Fn(&str) -> bool| {
        t.see(what, |s| s.iter().any(|r| wants(r)));
    };
    foot(&t, "how to stop it", &|r| {
        r.contains("one.mp4") && r.contains("two.mp4") && r.contains(":cancel stops it")
    });
    // Another message takes its place, and it comes back after that.
    t.send(b"y");
    foot(&t, "both", &|r| r.contains("Copy requested") && r.contains("saving "));
    foot(&t, "the message again", &|r| {
        r.contains("Saving ") && r.contains("one.mp4")
    });
    // The view of the next clip keeps its keys, with the badge beside them.
    t.send(b"c");
    foot(&t, "the keys and the badge", &|r| {
        r.contains("Esc back") && r.contains("saving ")
    });
    // Also where the keys have to make room for it.
    for (cols, rows) in [(80, 24), (50, 24), (40, 12), (120, 40)] {
        t.resize(cols, rows);
        t.see("the badge at this size", |s| {
            s.len() == usize::from(rows) && s.iter().any(|r| r.contains("Enter save") && r.contains("saving "))
        });
    }
    t.send(b"y");
    foot(&t, "a message in the clip view", &|r| {
        r.contains("Copy requested") && r.contains("saving ")
    });
    // Who stays after all has the keys of the view again.
    t.send(b"q");
    foot(&t, "the question", &|r| r.contains("Esc stays"));
    t.send(b"\x1b[27u");
    foot(&t, "the keys again", &|r| {
        r.contains("Esc back") && r.contains("saving ")
    });
    t.escape();
    // And beside a precise seek, and a message in a narrow window.
    t.send(b"p");
    foot(&t, "a precise seek", &|r| {
        r.contains("h l move") && r.contains("saving ")
    });
    t.escape();
    t.resize(50, 24);
    t.sees("%  :cancel stops it");
    t.send(b"y");
    foot(&t, "a narrow row", &|r| r.contains("Copy req") && r.contains("saving "));
    t.resize(120, 40);
    // One done while its name stands on the command line takes no other along.
    t.send(b":0\rv:9\rv");
    t.send(format!(":clip {}/three\r\r:cancel", dir.display()).as_bytes());
    let three = dir.join("three.mp4");
    let start = std::time::Instant::now();
    while !three.exists() {
        assert!(start.elapsed().as_secs() < 60, "three.mp4 is not there");
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    wait_for_trace(&trace, "say Saved", 1);
    t.send(b"\r");
    wait_for_trace(&trace, "say nothing is being saved", 2);
    std::fs::remove_file(three).unwrap();
    // The one begun last goes first, and says so beforehand.
    t.send(b":cancel");
    foot(&t, "which one", &|r| {
        r.contains("stop saving two.mp4") && r.contains("  saving ") && r.contains('%')
    });
    t.send(b"\r");
    wait_for_trace(&trace, "say Stopped saving", 1);
    foot(&t, "the other one", &|r| {
        r.contains("Saving ") && r.contains("one.mp4") && !r.contains("two.mp4")
    });
    t.send(b":cancel\r");
    wait_for_trace(&trace, "say Stopped saving", 2);
    let left = || {
        std::fs::read_dir(&*dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
    };
    assert!(
        !left().any(|n| n.ends_with(".mp4") || n.ends_with(".part")),
        "{:?}",
        left().collect::<Vec<_>>()
    );
    // Nothing is left to wait for, or to complain of.
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    assert_eq!(t.stderr(), "");
}

#[test]
fn leaving_right_after_a_cancel_waits_for_nothing() {
    let dir = scratch("cancel-leave");
    let film = long_film(&dir);
    let trace = dir.join("trace");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let mut t = Term::spawn("cancel-q", true, &args(&[film.to_str().unwrap()]), Stdio::null(), &env);
    assert!(t.playing());
    t.send(format!(" :0\rv:959\rv:clip {}/one\r\r", dir.display()).as_bytes());
    wait_for_trace(&trace, "say Saving", 1);
    t.send(b":cancel\rq");
    assert_eq!(t.wait_exit(), Some(0));
    assert_eq!(t.stderr(), "");
    assert!(mp4s(&dir).is_empty());
}

#[test]
fn a_key_saves_the_picture() {
    let dir = scratch("key-save");
    let config = dir.join("keys.toml");
    std::fs::write(&config, "[keys.playback]\nf5 = \"screenshot\"\n").unwrap();
    let here = dir.join("here");
    std::fs::create_dir(&here).unwrap();
    // It goes where the player was started.
    let shell = format!("cd '{}' && exec \"$0\" \"$@\"", here.display());
    let all = args(&["--config", config.to_str().unwrap(), "--start", "10"]);
    let all = [all, vec![Box::leak(clip(30).into_boxed_str())]].concat();
    let mut t = Term::spawn("key-save-tty", true, &all, Stdio::null(), &[(SHELL_JOB, &shell)]);
    assert!(t.playing());
    t.send(b" ");
    t.sees("PAUSE");
    t.send(b"w");
    wait_for_trace(&t.trace, "say Saved", 1);
    t.send(b"w");
    wait_for_trace(&t.trace, "say Not saved: ", 1);
    t.send(b"l");
    t.sees("PAUSE  0:15");
    t.send(b"\x1b[15~");
    wait_for_trace(&t.trace, "say Saved", 2);
    let names = std::fs::read_dir(&here).unwrap().map(|e| e.unwrap().path());
    let names: Vec<_> = names.collect();
    assert_eq!(names.len(), 2, "{names:?}");
    for name in names {
        assert_eq!(&std::fs::read(&name).unwrap()[1..4], b"PNG", "{name:?}");
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn a_disk_that_never_answers_does_not_hold_the_keys() {
    let dir = scratch("dead-disk");
    // Alone it fills the line, where the words are to stand all the same.
    let folder = dir.join("a-way-as-long-as-the-line-".repeat(6)).join("gone");
    // The disk goes first when this fails: a player that waits for it cannot end.
    let mut t = paused("dead-disk-tty", &["--start", "10", &clip(30)], 160, 45);
    let Some(disk) = Dead::disk(&folder) else {
        eprintln!("no disk to test with: fusermount3 is missing or refused");
        return;
    };
    // Typing the way to it, asking what is there, and saving to it.
    let start = Instant::now();
    t.send(format!(":w {}/pic", folder.display()).as_bytes());
    t.sees("does not answer");
    t.send(b"\t");
    t.sees("does not answer");
    // In a small window what is typed goes first.
    t.resize(30, 20);
    t.sees("/gone/pic");
    t.resize(160, 45);
    t.sees("does not answer");
    // A disk that only takes long to start is waited for.
    let wanted = Instant::now();
    t.send(b"\r");
    wait_for_trace(&t.trace, "say Not saved: ", 1);
    assert!(wanted.elapsed() > Duration::from_secs(3), "{:?}", wanted.elapsed());
    t.send(format!(":clip {}/\t", folder.display()).as_bytes());
    t.sees("does not answer");
    t.escape();
    t.send(b":20\r");
    t.sees("0:20");
    assert!(start.elapsed() < Duration::from_secs(20), "{:?}", start.elapsed());
    // Another disk still takes a picture.
    t.send(format!(":w {}/here\r", dir.display()).as_bytes());
    wait_for_trace(&t.trace, "say Saved", 1);
    drop(disk);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}
