//! Pictures on their way to the terminal, previews among them.

use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::harness::{
    LINK, NO_HINTS, NOISE, PATIENCE, SHARED, SHELL_JOB, Term, args, clip, ffmpeg, manifest, more_pictures, paused,
    picture, scratch, wait_for_trace,
};

#[test]
fn over_a_slow_link_the_picture_shrinks_until_it_keeps_up() {
    let env = [(LINK, "6 40"), ("SSH_CONNECTION", "1")];
    let mut t = Term::spawn("slow-link", true, &args(&[NOISE]), Stdio::null(), &env);
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    // Whole and uncompressed, each would take half a second.
    more_pictures(&t, 60);
    let output = t.output();
    let last = output.rsplit("\x1b_Ga=T,").next().unwrap();
    // Stretched over whole cells, and in its place by its margins.
    assert!(
        last.starts_with("f=100,") && last.contains(",X=0,Y=0,"),
        "{}",
        &last[..90]
    );
    assert!(last.contains(",c=120,r=34,"), "{}", &last[..90]);
    let moving = picture(&t);
    assert!(moving.0 < 700, "{moving:?}");
    // Nothing follows a paused picture, so it may take its time.
    t.send(b" ");
    t.sees("PAUSE");
    let start = Instant::now();
    while picture(&t).0 <= moving.0 {
        assert!(start.elapsed() < wait, "still {:?}", picture(&t));
        std::thread::sleep(Duration::from_millis(20));
    }
    let count = t.output().matches("a=T,").count();
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(t.output().matches("a=T,").count(), count, "it is sent once");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
}

/// The size of the preview a line of the trace tells of.
fn preview_size(line: &str) -> Option<(u32, u32)> {
    let (w, h) = line.strip_prefix("thumbnail ")?.split_once(' ')?.1.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

#[test]
fn a_preview_on_the_screen_follows_a_film_that_changes_its_shape() {
    let dir = scratch("reshaped-film");
    let film = dir.join("film.ts");
    let mut parts = Vec::new();
    for (size, offset) in [("320x180", "0"), ("180x320", "1.6")] {
        let source = format!("testsrc2=size={size}:rate=25:duration=1.6");
        let made = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &source,
                "-c:v",
                "mpeg2video",
                "-g",
                "5",
            ])
            .args(["-output_ts_offset", offset, "-f", "mpegts", "-"])
            .output()
            .unwrap();
        assert!(made.status.success());
        parts.extend(made.stdout);
    }
    std::fs::write(&film, parts).unwrap();
    let film = film.to_str().unwrap();
    let mut t = Term::spawn("reshaped", true, &args(&[film]), Stdio::null(), &[]);
    assert!(t.playing(Duration::from_secs(5)));
    // The pointer comes to rest and stays until the controls hide.
    t.send(b"\x1b[<35;42;39M");
    wait_for_trace(&t.trace, "thumbnail ", 1);
    let start = Instant::now();
    loop {
        let log = std::fs::read_to_string(&t.trace).unwrap();
        let sizes: Vec<_> = log.lines().filter_map(preview_size).collect();
        assert!(sizes[0].0 > sizes[0].1, "{sizes:?}");
        if sizes.iter().any(|(w, h)| w < h) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(8), "{sizes:?}\n{log}");
        std::thread::sleep(Duration::from_millis(20));
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
}

#[test]
fn a_film_shot_upright_stands_upright_in_every_renderer() {
    let dir = scratch("turned");
    let film = dir.join("turned.mp4");
    let made = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=30",
        ])
        // With sound the GPU's failure costs the track, not the item.
        .args(["-f", "lavfi", "-i", "sine=duration=30", "-c:a", "aac"])
        .args(["-c:v", "mpeg4", "-g", "25"])
        .arg(dir.join("flat.mp4"))
        .status()
        .unwrap();
    assert!(made.success());
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-display_rotation", "90", "-i"])
        .arg(dir.join("flat.mp4"))
        .args(["-c", "copy"])
        .arg(&film)
        .status()
        .unwrap();
    assert!(made.success());
    let film = film.to_str().unwrap();
    let wait = Duration::from_secs(10);
    let run = |name: &str, env: &[(&str, &str)], software: bool| {
        let mut t = Term::spawn(name, true, &args(&[film]), Stdio::null(), env);
        assert!(t.playing(wait));
        let trace = t.trace.clone();
        let log = || std::fs::read_to_string(&trace).unwrap();
        let start = Instant::now();
        // Drawn by the software renderer, the picture has been through the filter.
        let settled = || {
            let (w, h) = picture(&t);
            w * 16 / h == 9 && (!software || log().contains("turned by a filter"))
        };
        while !settled() {
            assert!(start.elapsed() < wait, "{name}: {:?}\n{}", picture(&t), log());
            std::thread::sleep(Duration::from_millis(20));
        }
        // A preview has the shape of the picture.
        t.send(b" ");
        t.sees("PAUSE");
        t.send(b"\x1b[<35;42;39M");
        let start = Instant::now();
        let upright = || log().lines().filter_map(preview_size).any(|(w, h)| w < h);
        while !upright() {
            assert!(start.elapsed() < wait, "{name}\n{}", log());
            std::thread::sleep(Duration::from_millis(20));
        }
        // So has a saved one, at the size of the film.
        let shot = dir.join("shot.png");
        t.send(format!(":w! {}\r", shot.display()).as_bytes());
        wait_for_trace(&t.trace, "say Saved", 1);
        let size = [180u32.to_be_bytes(), 320u32.to_be_bytes()].concat();
        assert_eq!(std::fs::read(&shot).unwrap()[16..24], size, "{name}");
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
    };
    run("turned-default", &[], false);
    run("turned-software", &[("KINETTY_RENDERER", "software")], true);
    run("turned-gpu-fails", &[("KINETTY_FAIL_GPU", "10")], true);
    // Of two pictures in a file, the one that was asked for decides.
    let both = dir.join("both.mp4");
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(dir.join("flat.mp4"))
        .args(["-i", film, "-map", "0:v", "-map", "1:v", "-c", "copy"])
        .arg(&both)
        .status();
    assert!(made.unwrap().success());
    let both = both.to_str().unwrap();
    let second = args(&["--set", "engine.options.vid=\"2\"", both]);
    let env = [("KINETTY_RENDERER", "software")];
    let mut t = Term::spawn("turned-second", true, &second, Stdio::null(), &env);
    assert!(t.playing(wait));
    wait_for_trace(&t.trace, "turned by a filter", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pictures_are_marked_short_lived_only_where_the_terminal_knows_the_hint() {
    let source = clip(2);
    for (name, env, marked) in [("hints", &[][..], true), ("no-hints", &[(NO_HINTS, "1")][..], false)] {
        let mut t = Term::spawn(name, true, &args(&[&source]), Stdio::null(), env);
        assert!(t.playing(Duration::from_secs(5)));
        assert!(t.wait_for("a=T,", Duration::from_secs(5)));
        t.send(b"q");
        assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
        let output = t.output();
        let heads: Vec<&str> = output.split("\x1b_G").filter(|h| h.starts_with("a=T,")).collect();
        assert!(!heads.is_empty());
        let marks = |h: &&&str| h.split(';').next().unwrap().ends_with(",N=1") || h.contains(",N=1,");
        assert_eq!(
            heads.iter().filter(marks).count(),
            if marked { heads.len() } else { 0 },
            "{}",
            heads[0]
        );
    }
}

#[test]
fn the_picture_goes_on_when_the_gpu_stops_drawing() {
    let mut t = Term::spawn(
        "gpu-fails",
        true,
        &args(&[&clip(30)]),
        Stdio::null(),
        &[("KINETTY_FAIL_GPU", "10")],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    let trace = || std::fs::read_to_string(&t.trace).unwrap_or_default();
    if trace().contains("GPU renderer unavailable") {
        eprintln!("no OpenGL here: nothing to fail");
        return;
    }
    let start = Instant::now();
    while !trace().contains("GPU rendering failed") {
        assert!(start.elapsed() < wait, "{}", trace());
        std::thread::sleep(Duration::from_millis(20));
    }
    more_pictures(&t, 10);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
}

/// Wait for the software renderer; false where there was no OpenGL to fail.
fn gpu_failed(t: &Term) -> bool {
    let trace = || std::fs::read_to_string(&t.trace).unwrap_or_default();
    let start = Instant::now();
    while !trace().contains("GPU rendering failed") {
        if trace().contains("GPU renderer unavailable") {
            eprintln!("no OpenGL here: nothing to fail");
            return false;
        }
        assert!(start.elapsed() < PATIENCE, "{}", trace());
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

#[test]
fn a_silent_film_goes_on_where_it_was_when_the_gpu_stops_drawing() {
    let dir = scratch("silent");
    let silent = |seconds: u32| {
        let film = dir.join(format!("silent-{seconds}.mkv"));
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-i", &clip(30), "-an", "-c", "copy"])
            .args(["-t", &seconds.to_string()])
            .arg(&film)
            .status();
        assert!(made.unwrap().success());
        film.to_str().unwrap().to_owned()
    };
    let (film, short, next) = (silent(30), silent(1), clip(6));
    let wait = Duration::from_secs(8);
    let state = dir.join("state");
    let state = state.to_str().unwrap();
    // Leave the place at the eighth second.
    let mut t = Term::spawn(
        "silent-before",
        true,
        &args(&["--start", "8", &film]),
        Stdio::null(),
        &[("XDG_STATE_HOME", state)],
    );
    assert!(t.playing(wait));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));

    // At the first picture, later, and between two films.
    for (name, media, after, loads) in [
        ("silent-first", [&film, &next], "0", 1),
        ("silent-later", [&film, &next], "40", 1),
        ("silent-between", [&short, &film], "24", 2),
    ] {
        let env = [("KINETTY_FAIL_GPU", after), ("XDG_STATE_HOME", state)];
        let mut t = Term::spawn(name, true, &args(&[media[0], media[1]]), Stdio::null(), &env);
        assert!(t.playing(wait), "{name}");
        if !gpu_failed(&t) {
            return;
        }
        wait_for_trace(&t.trace, "file loaded", loads);
        // Two at most were on their way before.
        more_pictures(&t, 4);
        t.send(b" ");
        t.sees("PAUSE");
        t.see("a place in the film, past where it was left", |rows| {
            let past = |r: &String| (8..30).any(|at| r.contains(&format!("0:{at:02}"))) && r.contains("0:30");
            rows.iter().any(past)
        });
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
        let log = std::fs::read_to_string(&t.trace).unwrap();
        assert_eq!(log.matches("file loaded").count(), loads, "{name}: {log}");
    }

    // A caller hears of a mark set before the renderer changed.
    let (path, result) = manifest(&dir, &film, "", None);
    let paused = dir.join("paused");
    std::fs::create_dir_all(paused.join("kinetty")).unwrap();
    std::fs::write(
        paused.join("kinetty/config.toml"),
        "[engine.options]\npause = \"yes\"\n",
    )
    .unwrap();
    let mut t = Term::spawn(
        "silent-session",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        // A paused film draws nothing, so the mark comes first.
        &[
            ("KINETTY_FAIL_GPU", "50"),
            ("XDG_CONFIG_HOME", paused.to_str().unwrap()),
        ],
    );
    assert!(t.playing(wait));
    t.send(b"Mb");
    wait_for_trace(&t.trace, "say Mark b", 1);
    t.send(b" ");
    assert!(gpu_failed(&t));
    let log = std::fs::read_to_string(&t.trace).unwrap();
    assert!(log.find("say Mark b") < log.find("GPU rendering failed"), "{log}");
    std::thread::sleep(Duration::from_millis(500));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    let result: serde_json::Value = serde_json::from_slice(&std::fs::read(result).unwrap()).unwrap();
    assert_eq!(result["reason"], "quit", "{result}");
    assert!(result["marks"]["b"].is_f64(), "{result}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_film_on_standard_input_outlives_the_gpu() {
    // It arrives slowly, so nothing is known of its tracks at first, and it
    // could not be opened a second time.
    let script = format!(
        "exec \"$0\" \"$@\" < <(head -c 4096 '{0}'; sleep 0.3; tail -c +4097 '{0}')",
        clip(30)
    );
    let env = [(SHELL_JOB, &*script), ("KINETTY_FAIL_GPU", "0")];
    let mut t = Term::spawn("stdin-gpu", true, &args(&["-"]), Stdio::null(), &env);
    let wait = Duration::from_secs(8);
    if !gpu_failed(&t) {
        return;
    }
    wait_for_trace(&t.trace, "file loaded", 1);
    more_pictures(&t, 10);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
}

#[test]
fn a_live_stream_keeps_its_sound_when_the_gpu_stops_drawing() {
    let dir = scratch("live");
    let made = |args: &[&str], to: &Path| {
        let made = Command::new("ffmpeg").args(["-v", "error"]).args(args).arg(to).status();
        assert!(made.unwrap().success());
    };
    // A key frame every two seconds, as on the air.
    let (film, turned, both) = (dir.join("live.mp4"), dir.join("turned.mp4"), dir.join("both.mkv"));
    let inputs = [
        "testsrc2=size=320x180:rate=25:duration=20",
        "sine=frequency=440:duration=20",
    ];
    let mut flat = vec!["-f", "lavfi", "-i", inputs[0], "-f", "lavfi", "-i", inputs[1]];
    flat.extend(["-c:v", "mpeg4", "-g", "50", "-c:a", "aac"]);
    made(&flat, &film);
    let film = film.to_str().unwrap();
    made(&["-display_rotation", "90", "-i", film, "-c", "copy"], &turned);
    let turned = turned.to_str().unwrap();
    made(
        &["-i", film, "-i", turned, "-map", "0", "-map", "1:v", "-c", "copy"],
        &both,
    );
    let wait = Duration::from_secs(8);
    // The second picture of the last one lies on its side.
    for (name, media, track) in [("live-flat", film, "1"), ("live-turned", both.to_str().unwrap(), "2")] {
        let log = dir.join(format!("{name}.log"));
        // It comes no faster than it plays, and has no end yet.
        let script = format!(
            "exec \"$0\" \"$@\" < <(exec ffmpeg -v error -re -i '{media}' -map 0 -c copy -f matroska -live 1 - 2>/dev/null)"
        );
        let env = [(SHELL_JOB, &*script), ("KINETTY_FAIL_GPU", "60")];
        let kept = format!("engine.options.log-file={:?}", log.to_str().unwrap());
        let chosen = format!("engine.options.vid={track:?}");
        // With this cache mpv goes back to what it still has, when it has it.
        let gone = "engine.options.demuxer-seekable-cache=\"no\"";
        let all = args(&["--set", &kept, "--set", &chosen, "--set", gone, "-"]);
        let mut t = Term::spawn(name, true, &all, Stdio::null(), &env);
        if !gpu_failed(&t) {
            return;
        }
        wait_for_trace(&t.trace, &format!("set file-local-options/vid {track}"), 1);
        more_pictures(&t, 10);
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
        let trace = std::fs::read_to_string(&t.trace).unwrap();
        assert_eq!(trace.contains("turned by a filter"), name == "live-turned", "{trace}");
        let said = std::fs::read_to_string(&log).unwrap();
        let since = &said[said
            .find("name=\"file-local-options/vid\", value=\"no\"")
            .expect("put aside")..];
        assert!(!since.contains("Enter buffering"), "{name}: the sound waited");
        // Another decoder in the middle of a seek takes it back.
        assert!(!since.contains("name=\"hwdec\""), "{name}: a new decoder");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pictures_in_shared_memory_are_all_read_and_none_is_left() {
    let mut t = Term::spawn("shared", true, &args(&[&clip(30)]), Stdio::null(), &[(SHARED, "1")]);
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    let start = Instant::now();
    while t.output().matches(",t=s,").count() < 30 {
        assert!(start.elapsed() < wait, "{}", t.output().matches(",t=s,").count());
        std::thread::sleep(Duration::from_millis(20));
    }
    let ours = format!("kinetty-{}-", t.child.id());
    let held = || {
        let files = std::fs::read_dir("/dev/shm").unwrap().flatten();
        files
            .filter(|f| f.file_name().to_string_lossy().starts_with(&ours))
            .count()
    };
    // One being drawn, one being read and one spare, however long it plays. A
    // busy machine reads late, and catches up.
    let start = Instant::now();
    while !(1..=5).contains(&held()) {
        assert!(start.elapsed() < wait, "{} files", held());
        std::thread::sleep(Duration::from_millis(5));
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert_eq!(held(), 0);
}

#[test]
fn separate_hovers_render_both_previews_with_one_decoder() {
    let dir = scratch("hover-trace");
    let trace = dir.join("trace.txt");
    let media = clip(30);
    let mut t = Term::spawn(
        "hover",
        true,
        &args(&[&media]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    assert!(t.playing(Duration::from_secs(10)));
    t.send(b" ");
    t.sees("PAUSE");
    for (count, col) in [(1, 42), (2, 87)] {
        t.send(format!("\x1b[<35;{col};39M").as_bytes());
        wait_for_trace(&trace, "thumbnail ", count);
        t.send(b"\x1b[<35;65;20M");
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    let log = std::fs::read_to_string(&trace).unwrap();
    assert_eq!(log.lines().filter(|l| *l == "thumbnails ready").count(), 1, "{log}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_film_that_claims_an_absurd_shape_ends_nothing() {
    let dir = scratch("absurd");
    let wait = Duration::from_secs(8);
    for (name, size, pixel) in [("wide", "480x2160", "32767/1"), ("tall", "16x4096", "1/32767")] {
        let film = dir.join(format!("{name}.mov"));
        let source = format!("testsrc2=size={size}:rate=10:duration=20,setsar={pixel}");
        ffmpeg(&["-f", "lavfi", "-i", &source, "-c:v", "mjpeg"], &film);
        let film = film.to_str().unwrap();
        let mut t = Term::spawn(&format!("absurd-{name}"), true, &args(&[film]), Stdio::null(), &[]);
        wait_for_trace(&t.trace, "file loaded", 1);
        t.send(b" ");
        let screen = t.sees("PAUSE");
        // The pointer comes to rest on the timeline.
        let row = screen.iter().position(|r| r.contains('╋')).unwrap() + 1;
        t.send(format!("\x1b[<35;42;{row}M").as_bytes());
        wait_for_trace(&t.trace, "thumbnail ", 1);
        let shot = dir.join(name);
        t.send(format!(":w {}\r", shot.display()).as_bytes());
        wait_for_trace(&t.trace, "say Saved", 1);
        let png = std::fs::read(shot.with_extension("png")).unwrap();
        let side = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
        assert!(
            (1..=16384).contains(&side(16)) && (1..=16384).contains(&side(20)),
            "{} {}",
            side(16),
            side(20)
        );
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0), "{name}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn resizing_a_paused_picture_preserves_graphics_until_replacement() {
    let source = clip(30);
    let mut t = Term::spawn("resize", true, &args(&[&source]), Stdio::null(), &[]);
    let wait = Duration::from_secs(5);
    assert!(t.wait_for("s=1200,v=675,", wait));
    t.send(b" ");
    t.sees("PAUSE");
    let before = t.out.lock().unwrap().len();
    for (cols, rows, width, height) in [
        (110, 66, 1100, 619),
        (204, 66, 2040, 1148),
        // Some terminals report no pixels while the window changes.
        (90, 30, 0, 0),
        (80, 24, 800, 450),
    ] {
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: width,
            ws_ypixel: if width == 0 { 0 } else { rows * 20 },
        };
        // SAFETY: the slave is open and ws points to a complete winsize.
        assert_eq!(unsafe { libc::ioctl(t.slave.as_raw_fd(), libc::TIOCSWINSZ, &ws) }, 0);
        if width == 0 {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        assert!(
            t.wait_for(&format!("s={width},v={height},"), wait),
            "missing {width}x{height}"
        );
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    let trace = t.out.lock().unwrap();
    let resized = String::from_utf8_lossy(&trace[before..]);
    // Only the alternate screen teardown may erase all graphics.
    assert_eq!(resized.matches("\x1b[2J").count(), 1);
    assert!(resized.contains("\x1b[2K"));
    assert_eq!(
        resized.matches("\x1b[?2026h").count(),
        resized.matches("\x1b[?2026l").count()
    );
}

#[test]
fn a_preview_goes_along_with_the_pointer() {
    let film = clip(30);
    let options = ["--set", "ui.hide_after=60", &film];
    let mut t = paused("along", &options, 120, 40);
    t.send(b"\x1b[<35;60;39M");
    assert!(t.wait_for("i=3,p=1", PATIENCE), "no preview at the first move");
    let (sent, moved) = (t.output().len(), |t: &Term| t.output().matches("a=p,i=3,p=1,").count());
    // One cell on it is the same moment, so nothing but the place changes.
    let before = moved(&t);
    t.send(b"\x1b[<35;61;39M");
    t.see("the picture moves", |_| moved(&t) > before);
    assert!(!t.output()[sent..].contains("a=d,d=I,i=3"));
    // Far from there it would show another scene.
    t.send(b"\x1b[<35;110;39M");
    t.see("the picture goes", |_| t.output()[sent..].contains("a=d,d=I,i=3"));
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
}
