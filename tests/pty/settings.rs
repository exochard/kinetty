//! Settings and themes changed while the player runs.

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use super::harness::{PATIENCE, Term, args, clip, last_set, paused, scratch, wait_for_trace};

#[test]
fn theme_picker_previews_cancels_and_applies() {
    let source = clip(30);
    let mut t = Term::spawn("theme", true, &args(&[&source]), Stdio::null(), &[]);
    let wait = Duration::from_secs(5);
    assert!(t.wait_for("skip opening", wait));
    t.send(b":colo\r");
    assert!(t.wait_for("tokyo-night", wait));
    t.send(b"j");
    assert!(t.wait_for("38;2;136;57;239", wait));
    t.send(b"h");
    t.send(b":theme\rk");
    assert!(t.wait_for("38;2;122;162;247", wait));
    t.send(b"\r?");
    assert!(t.wait_for("38;2;192;202;245", wait));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));

    // The pick is saved, and the next launch opens with it.
    let config = t.dir.join("config");
    let saved = std::fs::read_to_string(config.join("kinetty/config.toml")).unwrap();
    assert_eq!(saved, "[theme]\nname = \"tokyo-night\"\n");
    let home = config.to_str().unwrap().to_owned();
    let mut t = Term::spawn(
        "theme-again",
        true,
        &args(&[&source]),
        Stdio::null(),
        &[("XDG_CONFIG_HOME", &home)],
    );
    assert!(t.wait_for("skip opening", wait));
    t.send(b"?");
    assert!(t.wait_for("38;2;192;202;245", wait));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
}

#[test]
fn a_refused_save_still_applies_and_the_next_one_replaces_it() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("refused-save");
    let config = dir.join("config.toml");
    std::fs::write(&config, "# mine\n").unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o444)).unwrap();
    let file = config.to_str().unwrap().to_owned();
    let mut t = Term::spawn(
        "refused-tty",
        true,
        &args(&["--config", &file, &clip(30)]),
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.wait_for("skip opening", wait));
    // tokyo-night is the last row; help shows its text colour.
    t.send(b":theme\rk\r");
    assert!(t.wait_for("is read-only", wait));
    t.send(b"?");
    t.sees("Keys and commands");
    assert!(t.wait_for("38;2;192;202;245", wait));
    t.send(b"\x1b");
    t.see("help closed", |s| !s.iter().any(|r| r.contains("Keys and commands")));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "# mine\n");

    // Neither pick nor step is in the file, and reading it again keeps both.
    t.send(b"o");
    t.sees("Subtitles");
    t.send(b"l");
    wait_for_trace(&t.trace, "say Not saved", 2);
    t.send(b"\x1b");
    t.see("the panel closed", |s| !s.iter().any(|r| r.contains("Subtitles")));
    t.send(b":so\r");
    wait_for_trace(&t.trace, "say Settings reloaded", 1);
    let log = std::fs::read_to_string(&t.trace).unwrap();
    assert_eq!(last_set(&log, "sub-scale"), Some("1.1"), "{log}");
    t.send(b":theme\r");
    t.see("tokyo-night is active", |s| {
        s.iter().any(|r| r.contains("* ■ tokyo-night"))
    });
    t.send(b"\x1b");
    t.see("the menu closed", |s| !s.iter().any(|r| r.contains("tokyo-night")));

    // Once the file can be written, the next pick goes in and a reload keeps it.
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o644)).unwrap();
    // The menu opens on the active theme, one row below solarized-light.
    t.send(b":theme\rk\r");
    becomes(&config, "# mine\n\n[theme]\nname = \"solarized-light\"\n");
    t.send(b":so\r");
    wait_for_trace(&t.trace, "say Settings reloaded", 2);
    t.send(b":theme\r");
    t.see("solarized-light is active", |s| {
        s.iter().any(|r| r.contains("* ■ solarized-light"))
    });
    t.send(b"\x1b");
    t.see("the menu closed", |s| !s.iter().any(|r| r.contains("tokyo-night")));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_edit_to_a_file_the_player_cannot_write_is_read_again() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("read-only");
    let config = dir.join("config.toml");
    let mode = |mode| std::fs::set_permissions(&config, std::fs::Permissions::from_mode(mode)).unwrap();
    let write = |text: &str| {
        if config.exists() {
            mode(0o644);
        }
        std::fs::write(&config, text).unwrap();
        mode(0o444);
    };
    std::fs::write(&config, "[subtitles]\nscale = 1.0\n").unwrap();
    let file = config.to_str().unwrap().to_owned();
    let film = clip(30);
    let all = args(&["--config", &file, &film]);
    let mut t = Term::spawn("read-only-tty", true, &all, Stdio::null(), &[]);
    let wait = Duration::from_secs(8);
    assert!(t.playing(wait));
    // Saved from here, and taken back in an editor.
    t.send(b"o");
    t.sees("Subtitles");
    t.send(b"l");
    wait_for_trace(&t.trace, "set sub-scale", 1);
    let start = Instant::now();
    while std::fs::read_to_string(&config).unwrap().contains("= 1.0\n") {
        assert!(start.elapsed() < wait, "the size was never saved");
        std::thread::sleep(Duration::from_millis(20));
    }
    t.send(b"\x1b");
    t.see("the panel closed", |s| !s.iter().any(|r| r.contains("Subtitles")));
    write("[subtitles]\nscale = 1.0\n");
    t.send(b":so\r");
    wait_for_trace(&t.trace, "say Settings reloaded", 1);
    let log = std::fs::read_to_string(&t.trace).unwrap();
    assert_eq!(last_set(&log, "sub-scale"), Some("1"), "{log}");
    // Edited, and then the player fails to save something else.
    write("[subtitles]\nscale = 2.0\n");
    t.send(b":theme\rk\r");
    wait_for_trace(&t.trace, "say Not saved", 1);
    t.send(b"o");
    t.sees("Subtitles");
    t.send(b"jl");
    wait_for_trace(&t.trace, "say Not saved", 2);
    t.send(b"\x1b");
    t.see("the panel closed", |s| !s.iter().any(|r| r.contains("Subtitles")));
    t.send(b":so\r");
    wait_for_trace(&t.trace, "say Settings reloaded", 2);
    let log = std::fs::read_to_string(&t.trace).unwrap();
    assert_eq!(last_set(&log, "sub-scale"), Some("2"), "{log}");
    // The theme that was not saved gives way to one written by hand.
    write("[subtitles]\nscale = 2.0\n[theme]\nname = \"by hand\"\n");
    t.send(b":so\r");
    wait_for_trace(&t.trace, "say No theme named \"by hand\"", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

/// Settings are written beside the interface, so a key returns before the file has changed.
fn becomes(file: &Path, want: &str) {
    let start = Instant::now();
    while std::fs::read_to_string(file).unwrap() != want && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(std::fs::read_to_string(file).unwrap(), want);
}

#[test]
fn a_setting_changed_just_before_quitting_is_in_the_file() {
    let dir = scratch("quit-save");
    let config = dir.join("config.toml");
    std::fs::write(&config, "").unwrap();
    let file = config.to_str().unwrap().to_owned();
    let mut t = Term::spawn(
        "quit-save-tty",
        true,
        &args(&["--config", &file, &clip(30)]),
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    t.send(b"o");
    t.sees("Subtitles");
    t.send(b"lll\x03");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "[subtitles]\nscale = 1.3\n");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_theme_somebody_deleted_does_not_stop_the_player() {
    let dir = scratch("no-theme");
    let config = dir.join("config.toml");
    std::fs::write(&config, "[theme]\nname = \"mine\"\n").unwrap();
    let mut t = Term::spawn(
        "no-theme-tty",
        true,
        &args(&["--config", config.to_str().unwrap(), &clip(30)]),
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.wait_for("No theme named \"mine\"", wait), "{}", t.output());
    assert!(t.playing(wait));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn choices_a_profile_controls_last_for_the_run() {
    let dir = scratch("profile-choice");
    let config = dir.join("config.toml");
    let text = "profile = \"night\"\n[profiles.night.theme]\nname = \"dracula\"\n";
    std::fs::write(&config, text).unwrap();
    let file = config.to_str().unwrap().to_owned();
    let mut t = Term::spawn(
        "profile-tty",
        true,
        &args(&["--config", &file, &clip(30)]),
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.wait_for("skip opening", wait));
    t.send(b":theme\rk\r");
    assert!(t.wait_for("For this run only: profile night sets theme.name", wait));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), text);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reload_changes_what_is_playing_and_keeps_the_rest() {
    let dir = scratch("reload");
    let config = dir.join("config.toml");
    std::fs::write(&config, "[playback]\nvolume = 80\n").unwrap();
    let file = config.to_str().unwrap().to_owned();
    let mut t = Term::spawn(
        "reload-tty",
        true,
        &args(&["--config", &file, &clip(30)]),
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    t.send(b" ");
    wait_for_trace(&t.trace, "cycle pause", 1);
    t.send(b"k");
    wait_for_trace(&t.trace, "set volume 85", 1);
    let reload = |t: &mut Term, text: &str, count: usize| {
        if !text.is_empty() {
            std::fs::write(&config, text).unwrap();
        }
        t.send(b":reload\r");
        wait_for_trace(&t.trace, "say Settings reloaded", count);
        std::fs::read_to_string(&t.trace).unwrap()
    };
    let changed = "[playback]\nvolume = 80\nsub_lang = 'jpn'\n[ui]\nfull_terminal = true\n\
        [subtitles]\nscale = 1.5\nfont = 'Serif'\nposition = 40\nkeep_ass_style = false\n";
    let log = reload(&mut t, changed, 1);
    for line in [
        "set panscan 1",
        "set sub-scale 1.5",
        "set sub-font Serif",
        "set sub-pos 40",
        "set sub-ass-override force",
        "set slang jpn",
    ] {
        assert!(log.lines().any(|l| l == line), "missing {line}\n{log}");
    }
    // The file asks for the same volume as before, so the viewer's stays.
    assert!(!log.contains("set volume 80"), "{log}");
    // The settings panel saves its change in place, and reloading the
    // file as it stands keeps it.
    t.send(b"o");
    t.sees("Subtitles");
    t.send(b"l");
    wait_for_trace(&t.trace, "set sub-scale 1.6", 1);
    t.send(b"\x1b");
    t.see("the panel closed", |s| !s.iter().any(|r| r.contains("Subtitles")));
    becomes(&config, &changed.replace("scale = 1.5", "scale = 1.6"));
    let log = reload(&mut t, "", 2);
    assert_eq!(log.matches("set sub-scale").count(), 2, "{log}");
    let log = reload(&mut t, "[playback]\nvolume = 60\n", 3);
    let back = log.rsplit_once("set slang jpn").unwrap().1;
    for line in [
        "set panscan 0",
        "set sub-scale 1",
        "set sub-font sans-serif",
        "set sub-ass-override no",
        "set volume 60",
    ] {
        assert!(back.lines().any(|l| l.starts_with(line)), "missing {line}\n{back}");
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn every_setting_changes_both_ways() {
    let mut t = paused("both-ways", &[&clip(30)], 120, 40);
    t.send(b"o");
    let value = |t: &Term, name: &str, want: &str| {
        t.see(want, |s| s.iter().any(|r| r.contains(name) && r.contains(want)));
    };
    t.sees("Show controls");
    for _ in 0..30 {
        if t.screen().iter().any(|r| r.contains("┣   Show controls")) {
            break;
        }
        t.send(b"j");
        std::thread::sleep(Duration::from_millis(60));
    }
    value(&t, "Show controls", "< on key or mouse >");
    t.send(b"h");
    value(&t, "Show controls", "< hidden >");
    t.send(b"ll");
    value(&t, "Show controls", "< always >");
    t.send(b"kh");
    value(&t, "Drawing characters", "< ascii >");
    t.send(b"\x1b");
    t.see("the panel closed", |s| !s.iter().any(|r| r.contains("Show controls")));
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
}
