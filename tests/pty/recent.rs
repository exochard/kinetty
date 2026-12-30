//! Films played before, and the completions of the shells.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use super::harness::{BIN, PATIENCE, SHELL_JOB, Term, args, clip, scratch, wait_for_trace};

#[test]
fn standalone_restores_queue_marks_and_clock() {
    let dir = scratch("remember");
    let state = dir.join("state");
    let trace = dir.join("trace");
    let env = [
        ("XDG_STATE_HOME", state.to_str().unwrap()),
        ("KINETTY_TRACE", trace.to_str().unwrap()),
    ];
    let first = clip(30);
    let second = clip(10);
    let third = clip(6);
    let mut t = Term::spawn("save", true, &args(&[&first, &second, &third]), Stdio::null(), &env);
    assert!(t.playing());
    t.send(b" :ls\r");
    assert!(t.wait_for("fixture-6s"));
    t.send(b"jJdh:b 2\r");
    wait_for_trace(&trace, "file loaded", 2);
    t.send(b"50%Ma");
    wait_for_trace(&trace, "say Mark a", 1);
    std::thread::sleep(Duration::from_millis(400));
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    let output = std::process::Command::new(BIN)
        .args(["--list-marks", &third])
        .env("XDG_STATE_HOME", &state)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        serde_json::json!({"contract":1,"marks":{"a":3.0}})
    );
    let mut r = Term::spawn("restore", true, &args(&["--resume"]), Stdio::null(), &env);
    assert!(r.playing(), "{}", r.output());
    assert!(r.wait_for("fixture-6s"), "{}", r.output());
    r.send(b" Mb");
    wait_for_trace(&trace, "say Mark b · 0:03", 1);
    r.send(b":ls\r");
    assert!(r.wait_for("fixture-30s"));
    assert!(!r.output().contains("fixture-10s"));
    r.send(b"hgg'a");
    r.send(b"Mc");
    wait_for_trace(&trace, "say Mark c · 0:03", 1);
    let log = std::fs::read_to_string(&trace).unwrap();
    // The file opens at the saved position; the jumps are the viewer's own.
    assert!(!log.contains("absolute+exact"), "{log}");
    assert_eq!(log.lines().filter(|l| *l == "seek 3.000 absolute").count(), 2);
    assert!(!log.contains("No mark"));
    r.send(b"q");
    assert_eq!(r.wait_exit(), Some(0));
    assert!(std::fs::read_to_string(&trace).unwrap().contains("resume at 3."));
    let queue = state.join("kinetty/queue.json");
    let saved = std::fs::read(&queue).unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&queue).unwrap().permissions().mode() & 0o777, 0o600);
    let mut private = Term::spawn("private", true, &args(&["--no-history", &third]), Stdio::null(), &env);
    assert!(private.playing());
    private.send(b"'a");
    assert!(private.wait_for("No mark"));
    private.send(b"q");
    assert_eq!(private.wait_exit(), Some(0));
    assert_eq!(std::fs::read(&queue).unwrap(), saved);
    let mut fresh = Term::spawn("fresh", true, &args(&["--start", "0", &third]), Stdio::null(), &env);
    assert!(fresh.playing());
    fresh.send(b"q");
    assert_eq!(fresh.wait_exit(), Some(0));
    let log = std::fs::read_to_string(&trace).unwrap();
    assert_eq!(log.matches("resume at ").count(), 1);
}

/// Run the player away from a terminal, with its history in `state`.
fn told(state: &Path, args: &[&str]) -> (String, String) {
    let mut cmd = Command::new(BIN);
    let out = cmd.env("XDG_STATE_HOME", state).args(args).output().unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    (text(out.stdout), text(out.stderr))
}

#[test]
fn the_films_played_before_are_listed_and_play_on() {
    let dir = scratch("recent");
    let (state, films) = (dir.join("state"), dir.join("films"));
    std::fs::create_dir(&films).unwrap();
    assert!(told(&state, &["-r"]).1.contains("no films played yet"));
    let env = [("XDG_STATE_HOME", state.to_str().unwrap())];
    let play = |name: &str, what: &[&str], keys: &[u8]| {
        let mut t = Term::spawn(name, true, &args(what), Stdio::null(), &env);
        assert!(t.playing(), "{what:?}: {}", t.output());
        t.send(keys);
        assert_eq!(t.wait_exit(), Some(0));
        std::fs::read_to_string(&t.trace).unwrap()
    };
    let titled = |file: &str, seconds: u32, title: &str| {
        let film = films.join(file);
        let mut ffmpeg = Command::new("ffmpeg");
        ffmpeg.args(["-v", "error", "-i", &clip(seconds), "-c", "copy", "-metadata"]);
        assert!(
            ffmpeg
                .arg(format!("title={title}"))
                .arg(&film)
                .status()
                .unwrap()
                .success()
        );
        film.to_str().unwrap().to_owned()
    };
    let short = titled("short.mkv", 6, "Short \x1b]0;owned\x07$(touch owned)");
    let long = titled("long.mkv", 30, "The Long One");
    // Seen to its end, and then one left in the middle of a folder.
    play("recent-end", &["--start", "5", &short], b"");
    let (list, _) = told(&state, &["-r"]);
    assert!(
        list.contains("]0;owned$(touch owned)  seen, 0:06") && !list.contains(['\x1b', '\x07']),
        "{list}"
    );
    std::fs::remove_file(&short).unwrap();
    std::fs::copy(clip(6), &short).unwrap();
    play("recent-end-2", &["--start", "5", &short], b"");
    std::thread::sleep(Duration::from_millis(20));
    play("recent-left", &["--start", "15", films.to_str().unwrap()], b" q");
    let (list, _) = told(&state, &["-r"]);
    let rows: Vec<&str> = list.lines().collect();
    assert_eq!(rows.len(), 2, "the replaced film is gone: {list}");
    assert!(rows[0].starts_with(" 1  The Long One  0:15 of 0:30  today"), "{list}");
    assert!(
        rows[1].starts_with(" 2  short.mkv  ") && rows[1].contains("  seen, 0:06  "),
        "{list}"
    );
    // By a part of its name it plays from where it was left, from anywhere.
    let log = play("recent-part", &["-r", "long", "one"], b" q");
    assert!(log.contains("resume at 15."), "{log}");
    assert!(play("recent-number", &["-r", "2"], b" q").contains("file loaded"));
    let (list, more) = told(&state, &["-r", "mkv"]);
    assert_eq!(list.lines().count(), 2);
    assert!(list.starts_with(" 1  short.mkv"), "the one played last leads: {list}");
    assert!(more.contains("2 films match \"mkv\""), "{more}");
    let mut asked = Command::new(BIN);
    let status = asked
        .env("XDG_STATE_HOME", &state)
        .args(["-r", "mkv"])
        .stdout(Stdio::null())
        .status();
    assert_eq!(status.unwrap().code(), Some(1), "nothing played");
    assert!(
        told(&state, &["-r", "nothing"])
            .1
            .contains("no film played before matches \"nothing\"")
    );
    assert!(told(&state, &["-r", "99"]).1.contains("no film 99, the list ends at 2"));
    // One that does not tell how long it is has not the length of the one before.
    let raw = films.join("raw.h264");
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg.args([
        "-v",
        "error",
        "-i",
        &clip(6),
        "-an",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
    ]);
    assert!(ffmpeg.arg(&raw).status().unwrap().success());
    let both = args(&[&short, raw.to_str().unwrap()]);
    let mut t = Term::spawn("recent-raw", true, &both, Stdio::null(), &env);
    wait_for_trace(&t.trace, "file loaded", 2);
    t.send(b" ");
    t.see("no length", |s| {
        s.iter().any(|r| r.contains("PAUSE  live")) && s.concat().contains("raw.h264")
    });
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0), "{}", t.stderr());
    let (list, _) = told(&state, &["-r"]);
    let first = list.lines().next().unwrap();
    assert!(first.contains(" raw.h264 ") && !first.contains(" of "), "{list}");
    std::fs::remove_file(&raw).unwrap();
    // A shell completes the names, one film a line.
    let (names, _) = told(&state, &["--complete-recent"]);
    assert_eq!(names.lines().nth(2), Some("The Long One\t0:15 of 0:30"), "{names}");
    // It looks at no film for that: a disk that is gone would hold the shell.
    assert!(names.starts_with("raw.h264\t"), "{names}");
    assert!(!told(&state, &["-r"]).0.contains("raw.h264"));
    std::fs::remove_file(&long).unwrap();
    assert_eq!(told(&state, &["-r"]).0.lines().count(), 1);
}

#[test]
fn a_film_out_of_a_folder_keeps_its_limits_in_the_list() {
    let dir = scratch("recent-reach");
    let (state, films) = (dir.join("state"), dir.join("films"));
    std::fs::create_dir(&films).unwrap();
    let film = films.join("film.mkv");
    std::fs::copy(clip(6), &film).unwrap();
    // What this names plays only when somebody typed it.
    let parts = dir.join("parts.txt");
    std::fs::write(&parts, "ffconcat version 1.0\nfile films/film.mkv\n").unwrap();
    let env = [("XDG_STATE_HOME", state.to_str().unwrap())];
    let run = |name: &str, what: &[&str]| {
        let mut t = Term::spawn(name, true, &args(what), Stdio::null(), &env);
        let played = t.playing();
        t.send(b" q");
        t.wait_exit();
        played
    };
    assert!(run("reach-folder", &[films.to_str().unwrap()]));
    assert!(run("reach-parts", &[parts.to_str().unwrap()]));
    assert!(run("reach-again", &["-r", "parts"]));
    let records: Vec<PathBuf> = std::fs::read_dir(state.join("kinetty"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    let record = |name: &str| {
        let holds = |p: &&PathBuf| !p.ends_with("queue.json") && std::fs::read_to_string(p).unwrap().contains(name);
        let path = records.iter().find(holds).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        (path, saved)
    };
    assert_eq!(record("film.mkv").1["film"]["typed"], false);
    let (path, mut saved) = record("parts.txt");
    assert_eq!(saved["film"]["typed"], true);
    saved["film"]["typed"] = false.into();
    std::fs::write(path, saved.to_string()).unwrap();
    assert!(!run("reach-listed", &["-r", "parts"]));
}

#[test]
fn the_list_of_films_fits_the_terminal_it_is_printed_to() {
    let dir = scratch("recent-fits");
    let records = dir.join("state/kinetty");
    std::fs::create_dir_all(&records).unwrap();
    for i in 0..60 {
        use std::os::unix::fs::MetadataExt;
        let film = dir.join(format!("{i}.mkv"));
        std::fs::write(&film, "x").unwrap();
        let m = std::fs::metadata(&film).unwrap();
        let name = format!("{}-{}-{}-{}.json", m.ino(), m.len(), m.mtime(), m.mtime_nsec());
        let title = match i {
            0 => "Film \x1b[31m\nred".to_owned(),
            1 => "--config=Film 1".to_owned(),
            _ => format!("Film {i}"),
        };
        let about = serde_json::json!({"path": film, "title": title, "duration": 100});
        let saved = serde_json::json!({"position": 50, "marks": {}, "film": about});
        std::fs::write(records.join(name), saved.to_string()).unwrap();
    }
    let state = dir.join("state");
    let print = |name: &str, more: &[(&str, &str)]| {
        let mut env = vec![
            ("XDG_STATE_HOME", state.to_str().unwrap()),
            (SHELL_JOB, "exec \"$0\" -r > /dev/tty"),
        ];
        env.extend(more);
        let mut t = Term::spawn(name, true, &[], Stdio::null(), &env);
        assert_eq!(t.wait_exit(), Some(0));
        assert!(t.wait_for("more"));
        t.output()
    };
    let out = print("recent-tty", &[]);
    assert_eq!(out.lines().filter(|l| l.contains("Film ")).count(), 37, "{out}");
    assert!(
        out.contains("     23 more: kinetty -r | less") && out.contains("\x1b[38;2;95;135;175m━"),
        "{out}"
    );
    let plain = print("recent-plain", &[("NO_COLOR", "1")]);
    assert!(!plain.contains('\x1b') && plain.contains("━━━━━━······"), "{plain}");
    // The rest of what matches is not what the whole list would show.
    let env = [
        ("XDG_STATE_HOME", state.to_str().unwrap()),
        (SHELL_JOB, "exec \"$0\" -r film > /dev/tty"),
    ];
    let mut t = Term::spawn("recent-part-tty", true, &[], Stdio::null(), &env);
    assert_eq!(t.wait_exit(), Some(1));
    assert!(t.wait_for("23 more"));
    assert!(!t.output().contains("less"), "{}", t.output());
    let (list, _) = told(&state, &["-r"]);
    assert_eq!(list.lines().count(), 60);
    assert!(list.contains("Film [31m red") && !list.contains('\x1b'), "{list}");
    // As an option of its own the title of a film would do something else.
    let (names, _) = told(&state, &["--complete-recent"]);
    assert_eq!(names.lines().count(), 60);
    assert!(names.lines().all(|name| !name.starts_with('-')), "{names}");
}

#[test]
fn a_cover_is_nothing_to_come_back_to_and_a_song_with_one_is() {
    let dir = scratch("cover");
    let state = dir.join("state");
    let (cover, song) = (dir.join("cover.png"), dir.join("song.mka"));
    let make = |source: &str, more: &[&str], to: &Path| {
        let mut ffmpeg = Command::new("ffmpeg");
        ffmpeg.args(["-v", "error", "-f", "lavfi", "-i", source]).args(more);
        assert!(ffmpeg.arg(to).status().unwrap().success());
    };
    make("color=red:s=64x64", &["-frames:v", "1"], &cover);
    let image = [
        "-attach",
        cover.to_str().unwrap(),
        "-metadata:s:t",
        "mimetype=image/png",
    ];
    make("sine=d=6", &image, &song);
    for file in [&song, &cover] {
        let name = file.file_name().unwrap().to_str().unwrap();
        let env = [("XDG_STATE_HOME", state.to_str().unwrap())];
        let mut t = Term::spawn(name, true, &args(&[file.to_str().unwrap()]), Stdio::null(), &env);
        wait_for_trace(&t.trace, "file loaded", 1);
        t.sees(name);
        t.send(b"q");
        assert_eq!(t.wait_exit(), Some(0), "{}", t.output());
    }
    let (list, _) = told(&state, &["-r"]);
    assert!(list.starts_with(" 1  song.mka") && list.lines().count() == 1, "{list}");
}

#[test]
fn every_option_can_be_completed() {
    let read = |file: &str| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("completions").join(file);
        std::fs::read_to_string(path).unwrap()
    };
    let help = Command::new(BIN).arg("--help").output().unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    let words = help.split(|c: char| c.is_whitespace() || c == ',');
    let options: Vec<&str> = words.filter_map(|w| w.strip_prefix("--")).collect();
    assert!(options.len() > 15, "{options:?}");
    for (file, before) in [("kinetty.bash", "--"), ("_kinetty", "--"), ("kinetty.fish", " -l ")] {
        let text = read(file);
        for option in &options {
            let named = |(at, _): (usize, &str)| {
                let rest = &text[at + before.len() + option.len()..];
                !rest.starts_with(|c: char| c.is_alphanumeric() || c == '-')
            };
            let found = text.match_indices(&format!("{before}{option}")).any(named);
            assert!(found, "{file} lacks --{option}");
        }
    }
    // Bash hands over a title as one word and runs nothing that is in it.
    let dir = scratch("complete");
    let names = [
        "Show 2: $(touch owned) `touch owned`;x",
        "Other",
        "Me@Home::Two \"x\"",
        "Ocean's 11",
        "What!",
        "WHAT ELSE",
        "L\u{2028}S",
        "İstanbul",
        "Istanbul Nights",
        "ΟΔΟΣ",
        "Οδοσήμανση",
    ];
    let fake = format!("cat <<'END'\n{}\tseen\nEND", names.join("\tseen\n"));
    std::fs::write(dir.join("kinetty"), format!("#!/bin/sh\n{fake}\n")).unwrap();
    let script = "set -u; compopt() { :; }; . \"$1\"; text=$2; COMP_LINE=$3; COMP_POINT=$4; shift 4; COMP_WORDS=(\"$@\"); COMP_CWORD=$(($# - 1))
        _kinetty \"$1\" \"$text\"; printf '%s\\n' \"${COMPREPLY[@]}\"";
    // The words as bash splits them, and the end of them that it replaces.
    let press = |words: &[&str], text: &str, after: usize| {
        let line = match words {
            ["-r", film @ ..] => format!("./complete -r {}", film.concat()),
            _ => format!("./complete {}", words.join(" ")),
        };
        let cursor = (line.chars().count() - after).to_string();
        let mut bash = Command::new("bash");
        bash.args(["--norc", "-c", script, "bash"]);
        bash.arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("completions/kinetty.bash"));
        bash.args([text, &line, &cursor, "./complete"]).args(words);
        bash.current_dir(&dir);
        let out = bash.output().unwrap();
        assert!(out.stderr.is_empty(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
    };
    use std::os::unix::fs::PermissionsExt;
    std::fs::rename(dir.join("kinetty"), dir.join("complete")).unwrap();
    std::fs::set_permissions(dir.join("complete"), PermissionsExt::from_mode(0o755)).unwrap();
    let complete = |words: &[&str], text: &str| press(words, text, 0);
    let rest = r"\ \$\(touch\ owned\)\ \`touch\ owned\`\;x";
    let two = r#"Two\ \"x\""#;
    for (words, text, want) in [
        (&["sho"][..], "sho", format!(r"Show\ 2:{rest}")),
        (&[r"Show\ 2", ":"], "", rest.into()),
        (&["zzz"], "zzz", String::new()),
        (&["me", "@", "ho"], "@ho", format!("@Home::{two}")),
        (&["Me", "@"], "@", format!("@Home::{two}")),
        (&["Me", "@", "Home", "::"], "", two.into()),
        (&["l"], "l", r"$'L\342\200\250S'".into()),
        // In quotes that somebody opened the name goes on in them.
        (&["\"oce"], "oce", "Ocean's 11".into()),
        (&["'ocean"], "ocean", r"Ocean'\''s 11".into()),
        (
            &["\"Show 2: "],
            "Show 2: ",
            r"Show 2: \$(touch owned) \`touch owned\`;x".into(),
        ),
        (&["\"me"], "me", r#"Me@Home::Two \"x\"""#.into()),
        // What the matches have in common is never less than what was typed.
        (&["'Wh"], "Wh", "What!\nWhAT ELSE".into()),
        (&["\"Wh"], "Wh", "WhAT ELSE".into()),
        (&[r"what\ "], r"what\ ", r"WHAT\ ELSE".into()),
        // An open quote inside a word would take the rest of the name in.
        (&["Ocean's"], "s", String::new()),
        (&["Ocean'"], "", String::new()),
        (&["\"Me@Home::Two \"x"], "x", String::new()),
        (&[r"Ocean\'"], r"Ocean\'", r"Ocean\'s\ 11".into()),
        // `istanbul` and `οδοσ` are other films to the player.
        (&["i"], "i", "Istanbul\\ Nights".into()),
        (&["İ"], "İ", "İstanbul".into()),
        (&["οδοσ"], "οδοσ", String::new()),
        (&["οδ"], "οδ", String::new()),
        (&["Οδ"], "Οδ", "Οδοσήμανση".into()),
    ] {
        assert_eq!(complete(&[&["-r"], words].concat(), text), want, "{words:?}");
    }
    // With the cursor inside a word every letter of it stays.
    assert_eq!(press(&["-r", "Other"], "Ot", 3), "");
    assert_eq!(press(&["-r", "Me", "@", "Home"], "@Ho", 2), "");
    assert_eq!(complete(&[":"], ""), "");
    assert_eq!(complete(&["--rec"], "--rec"), "--recent");
    // Behind a lone -- there are files alone.
    assert_eq!(complete(&["--", "--rec"], "--rec"), "");
    assert!(!dir.join("owned").exists());
}

#[test]
fn unavailable_queue_does_not_open_a_terminal() {
    let dir = scratch("missing");
    let run = || {
        Command::new(BIN)
            .env("XDG_STATE_HOME", dir.as_os_str())
            .arg("--resume")
            .output()
            .unwrap()
    };
    let out = run();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("No saved playlist"));
    std::fs::create_dir(dir.join("kinetty")).unwrap();
    let queue = dir.join("kinetty/queue.json");
    std::fs::write(&queue, r#"{"files":["https://invalid.example/private","-"],"index":0}"#).unwrap();
    let out = run();
    assert!(String::from_utf8_lossy(&out.stderr).contains("No files left"));
    std::fs::write(&queue, "broken").unwrap();
    assert!(!run().status.success());
    assert_eq!(std::fs::read_to_string(queue).unwrap(), "broken");
}

#[test]
fn eof_forgets_the_clock_and_keeps_marks() {
    let dir = scratch("finished-state");
    let state = dir.join("state");
    let trace = dir.join("trace");
    let env = [
        ("XDG_STATE_HOME", state.to_str().unwrap()),
        ("KINETTY_TRACE", trace.to_str().unwrap()),
    ];
    let media = clip(6);
    let mut t = Term::spawn("finished", true, &args(&["--start", "4", &media]), Stdio::null(), &env);
    assert!(t.playing());
    // The first picture can precede the clock a mark needs.
    wait_for_trace(&trace, "file loaded", 1);
    let marked = || std::fs::read_to_string(&trace).unwrap().contains("say Mark a");
    for _ in 0..20 {
        t.send(b"Ma");
        std::thread::sleep(Duration::from_millis(50));
        if marked() {
            break;
        }
    }
    assert!(marked(), "no mark was set");
    assert_eq!(t.wait_exit(), Some(0));
    let state = state.join("kinetty");
    let file = std::fs::read_dir(&state)
        .unwrap()
        .flatten()
        .find(|f| f.file_name() != "queue.json")
        .unwrap();
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(file.path()).unwrap()).unwrap();
    assert!(data["position"].is_null(), "{data}");
    assert!(data["marks"]["a"].as_f64().unwrap() >= 4.0);
    assert!(state.join("queue.json").is_file());
}

/// Type `keys` into a real shell and give what the player was started with, a
/// line for each time. None when the shell is not here, which `CI` does not
/// accept.
fn typed_into(shell: &str, setup: &str, keys: &[&str]) -> Option<Vec<String>> {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt;
    if Command::new(shell).arg("--version").output().is_err() {
        assert!(std::env::var_os("CI").is_none(), "{shell} is missing");
        eprintln!("no {shell} here: its completion was not tried");
        return None;
    }
    let dir = scratch(&format!("live-{shell}"));
    let program = dir.join("kinetty");
    let names = "Show 2: $(touch owned)\t0:10\nNight Train Two\tseen\nOcean's 11\tseen\nNight Bus\tseen\n";
    std::fs::write(dir.join("names"), names).unwrap();
    let fake = "#!/bin/sh\ncd \"${0%/*}\"\n[ \"$1\" = --complete-recent ] && exec cat names\n\
        { printf '<%s>' \"$@\"; echo; } >> ran\n";
    std::fs::write(&program, fake).unwrap();
    std::fs::set_permissions(&program, PermissionsExt::from_mode(0o755)).unwrap();
    // The prompt tells how many lines have run.
    std::fs::write(dir.join("ran"), "").unwrap();
    let mut run = Command::new("script")
        .args(["-qfec", setup, "/dev/null"])
        .current_dir(&*dir)
        .env("PATH", format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()))
        .env("COMPLETIONS", Path::new(env!("CARGO_MANIFEST_DIR")).join("completions"))
        .env("HOME", &*dir)
        .env("ZDOTDIR", &*dir)
        .env("XDG_CONFIG_HOME", dir.join("config"))
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("TERM", "xterm")
        .env("READY", PROMPT)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("script, from util-linux, gives the shell a terminal");
    let ran = || std::fs::read_to_string(dir.join("ran")).unwrap_or_default();
    let mut to = run.stdin.take().unwrap();
    let shown = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (mut from, all) = (run.stdout.take().unwrap(), shown.clone());
    let reader = std::thread::spawn(move || {
        let mut some = [0; 4096];
        while let Ok(n @ 1..) = std::io::Read::read(&mut from, &mut some) {
            all.lock().unwrap().extend_from_slice(&some[..n]);
        }
    });
    let start = std::time::Instant::now();
    for (i, line) in keys.iter().enumerate() {
        // A shell that still starts throws away what is typed.
        let prompt = format!("ready {i}> ");
        loop {
            let screen = String::from_utf8_lossy(&shown.lock().unwrap()).into_owned();
            if screen.contains(&prompt) {
                break;
            }
            assert!(start.elapsed() < PATIENCE, "{shell} gave no {prompt:?}: {screen:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        to.write_all(line.as_bytes()).unwrap();
        // The shell reads the next line once this one has run.
        while ran().lines().count() <= i {
            assert!(start.elapsed() < PATIENCE, "{shell} never ran {line:?}, only {}", ran());
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    to.write_all(b"exit\n").unwrap();
    drop(to);
    run.wait_with_output().unwrap();
    reader.join().unwrap();
    assert!(!dir.join("owned").exists(), "{shell} ran what a title says");
    Some(ran().lines().map(str::to_owned).collect())
}

/// How many lines have run, for bash and zsh.
const PROMPT: &str = "ready $(grep -c '' ran)> ";

/// What has to come of each line in every shell.
const TYPED: [(&str, &str); 3] = [
    ("kinetty -r sho\t\n", "<-r><Show 2: $(touch owned)>"),
    ("kinetty -r night tr\t\n", "<-r><night><Train Two>"),
    ("kinetty --rece\t oce\t\n", "<--recent><Ocean's 11>"),
];

fn completes(shell: &str, setup: &str) {
    if let Some(ran) = typed_into(shell, setup, &TYPED.map(|(keys, _)| keys)) {
        assert_eq!(ran, TYPED.map(|(_, want)| want), "{shell}");
    }
}

#[test]
fn bash_completes_what_somebody_types() {
    let setup = "source $COMPLETIONS/kinetty.bash; PS1=$READY";
    completes("bash", &format!("echo '{setup}' > rc; bash --rcfile rc -i"));
}

#[test]
fn zsh_completes_what_somebody_types() {
    let setup = "fpath=($COMPLETIONS $fpath); autoload -U compinit; compinit -u -D; setopt prompt_subst; PS1=$READY";
    // Ubuntu's own files ask a question where others may write to its folders.
    completes("zsh", &format!("echo '{setup}' > .zshrc; zsh --no-globalrcs -i"));
}

#[test]
fn fish_completes_what_somebody_types() {
    completes(
        "fish",
        "fish --no-config -C 'source $COMPLETIONS/kinetty.fish; \
         function fish_prompt; echo -n \"ready \"(count < ran)\"> \"; end'",
    );
}
