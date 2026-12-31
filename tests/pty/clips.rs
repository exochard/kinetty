//! Cutting clips.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use super::harness::{
    Arrives, Term, args, brightness, clip, ffmpeg, last_set, manifest, mp4s, paused, scratch, serve, serve_film,
    wait_for_trace, ytdlp,
};

/// A film of 10 seconds, 25 pictures in each, that get brighter from one to
/// the next, with a caption from 4 to 6 seconds. Its size is odd.
fn numbered(dir: &Path) -> PathBuf {
    let film = dir.join("numbered.mkv");
    let captions = dir.join("said.srt");
    std::fs::write(
        &captions,
        "1\n00:00:04,000 --> 00:00:06,000\nIIIIIIIIIIIIIIIIIIIIIIII\n",
    )
    .unwrap();
    let picture = "color=black:size=321x181:rate=25:duration=10,format=gray,geq=lum='if(lt(Y,90),mod(N,125)*1.6+20,0)'";
    let made = [
        &[
            "-f",
            "lavfi",
            "-i",
            picture,
            "-f",
            "lavfi",
            "-i",
            "sine=duration=10",
            "-i",
            captions.to_str().unwrap(),
        ][..],
        &[
            "-c:v",
            "ffv1",
            "-c:a",
            "flac",
            "-c:s",
            "srt",
            "-metadata:s:s:0",
            "language=eng",
        ][..],
    ];
    ffmpeg(&made.concat(), &film);
    film
}

#[test]
fn a_clip_has_the_pictures_between_its_ends_and_the_captions_one_sees() {
    let dir = scratch("clip-cuts");
    let film = numbered(&dir);
    let before = brightness(&film);
    let trace = dir.join("trace");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let film = film.to_str().unwrap();
    let mut t = Term::spawn(
        "clip",
        true,
        &args(&["--set", "playback.sub_lang=\"eng\"", film]),
        Stdio::null(),
        &env,
    );
    assert!(t.playing());
    t.send(b" ");
    t.sees("PAUSE");
    // The line that is spoken there, from its first picture to its last.
    t.send(format!(":5\r:clip {}/said\r", dir.display()).as_bytes());
    t.see("both ends of the line", |s| {
        let row = |a: &str, b: &str| s.iter().any(|r| r.contains(a) && r.contains(b));
        row("Start  0:04.000", "End  0:06.000") && row("2.000 s", "0:06.000") && row("Enter save", "Esc back")
    });
    t.sees("IIIIIIII");
    // The time of the chosen end, and those of both.
    t.send(b"y");
    wait_for_trace(&trace, "say Copy requested · 0:04.000", 1);
    t.send(b"\tyY");
    wait_for_trace(&trace, "say Copy requested · 0:06.000", 1);
    wait_for_trace(&trace, "say Copy requested · 0:04.000 0:06.000", 1);
    assert!(t.wait_for("\x1b]52;c;MDowNC4wMDAgMDowNi4wMDA=\x07"));
    t.send(b"\t");
    t.see("the keys again", |s| s.iter().any(|r| r.contains("y Y copy times")));
    t.send(b"\r");
    wait_for_trace(&trace, "say Saved", 1);
    t.sees("PAUSE  0:05");
    let whole = brightness(&dir.join("said.mp4"));
    assert_eq!(whole.len(), 50);
    let near = |a: u8, b: u8| a.abs_diff(b) <= 2;
    for (i, (level, low)) in whole.iter().enumerate() {
        assert!(
            near(*level, before[100 + i].0),
            "picture {i}: {level} for {:?}",
            before[100 + i]
        );
        assert!(*low > 60, "picture {i} has no caption");
    }
    // Two pictures off the start, a second and three pictures off the end, and
    // no captions.
    t.send(format!(":clip {}/cut\rllH\tHhhhs", dir.display()).as_bytes());
    t.see("the ends moved", |s| {
        let row = |a: &str, b: &str| s.iter().any(|r| r.contains(a) && r.contains(b));
        // Start cannot go before the end by H and comes back to where l left it.
        row("Start  0:03.080", "End  0:04.880") && row("subs off", "Esc")
    });
    assert!(!t.screen().iter().any(|r| r.contains("IIIIIIII")));
    t.send(b"\r");
    wait_for_trace(&trace, "say Saved", 2);
    let cut = brightness(&dir.join("cut.mp4"));
    assert_eq!(cut.len(), 45);
    for (i, (level, low)) in cut.iter().enumerate() {
        assert!(
            near(*level, before[77 + i].0),
            "picture {i}: {level} for {:?}",
            before[77 + i]
        );
        assert!(*low < 40, "picture {i} has a caption");
    }
    // A file that is there stays, unless it is meant.
    let saved = std::fs::read(dir.join("cut.mp4")).unwrap();
    t.send(format!(":clip {}/cut\r", dir.display()).as_bytes());
    wait_for_trace(&trace, "say Not saved", 1);
    assert!(
        std::fs::read_to_string(&trace)
            .unwrap()
            .contains("exists (:clip! replaces it)")
    );
    assert_eq!(std::fs::read(dir.join("cut.mp4")).unwrap(), saved);
    t.send(format!(":clip! {}/cut\r", dir.display()).as_bytes());
    t.sees("Start  0:04.000");
    t.send(b"\r");
    wait_for_trace(&trace, "say Saved", 3);
    assert_eq!(brightness(&dir.join("cut.mp4")).len(), 50);
    assert_eq!(mp4s(&dir), ["cut.mp4", "said.mp4"]);
    // What was typed is one thing, where the film stands another.
    t.send(b":6\r");
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn a_clip_plays_in_its_place_and_the_film_goes_on_where_it_was() {
    let dir = scratch("clip-plays");
    let trace = dir.join("trace");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let mut t = Term::spawn("clip-play", true, &args(&[&clip(30)]), Stdio::null(), &env);
    assert!(t.playing());
    // A loop is what the clip begins with.
    t.send(b" :10\rv:12\rv:20\rc");
    t.see("the loop as a clip", |s| {
        let has = |text: &str| s.iter().any(|r| r.contains(text));
        has("Start  0:10.000") && has("End  0:12.000") && has("Space play") && !has("╋")
    });
    // A narrow window has all of the keys on two rows.
    t.resize(66, 40);
    t.see("every key", |s| {
        let row = |text: &str| s.iter().position(|r| r.contains(text));
        row("H L second").is_some() && row("Esc back") == row("H L second").map(|y| y + 1)
    });
    t.resize(120, 40);
    // Both large pictures and the strip.
    t.see("three pictures", |_| {
        let out = t.output();
        ["i=4,", "i=5,", "i=6,"].iter().all(|id| out.contains(id))
    });
    t.send(b" ");
    t.see("the head between the ends", |s| {
        let has = |text: &str| s.iter().any(|r| r.contains(text));
        has("━│") && has("Play  0:1") && has("Space stop")
    });
    t.send(b" ");
    t.sees("Space play");
    t.send(b"\x1b");
    t.see("the film where it was", |s| s.iter().any(|r| r.contains("PAUSE  0:20")));
    let log = std::fs::read_to_string(&trace).unwrap();
    assert_eq!(last_set(&log, "ab-loop-a"), Some("10"));
    assert_eq!(last_set(&log, "ab-loop-b"), Some("12"));
    // The pictures of the clip go with it.
    let out = t.output();
    for id in [4, 5, 6] {
        let last = |what: String| out.rfind(&what).unwrap_or_else(|| panic!("no {what}"));
        assert!(
            last(format!("a=d,d=I,i={id},")) > last(format!("i={id},p=1")),
            "picture {id} stayed"
        );
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

/// Cut from one time to another and save, with keys pressed before that.
fn cut(dir: &Path, name: &str, film: &Path, settings: &[&str], ends: [&str; 2], keys: &str) -> PathBuf {
    let trace = dir.join(format!("trace-{name}"));
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let given = [settings, &[film.to_str().unwrap()]].concat();
    let mut t = Term::spawn(name, true, &args(&given), Stdio::null(), &env);
    assert!(t.playing());
    t.send(format!(" :{}\rv:{}\rv", ends[0], ends[1]).as_bytes());
    t.send(format!(":clip {}/{name}\r{keys}\r", dir.display()).as_bytes());
    wait_for_trace(&trace, "say Saved", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    dir.join(format!("{name}.mp4"))
}

/// When the sound of a file is first heard, in seconds.
fn first_heard(file: &Path) -> f64 {
    let raw = file.with_extension("s16");
    ffmpeg(
        &["-i", file.to_str().unwrap(), "-ac", "1", "-ar", "8000", "-f", "s16le"],
        &raw,
    );
    let raw = std::fs::read(raw).unwrap();
    let (samples, _) = raw.as_chunks::<2>();
    let loud = samples
        .iter()
        .position(|s| i16::from_le_bytes(*s).unsigned_abs() > 3000);
    loud.expect("a sound") as f64 / 8000.0
}

#[test]
fn a_clip_of_one_channel_comes_to_an_end() {
    let dir = scratch("clip-mono");
    let film = dir.join("mono.mkv");
    let picture = "color=gray:size=160x90:rate=25:duration=4";
    let sound = "aevalsrc='if(gt(t,2),0.5*sin(880*PI*t),0)':s=48000:d=4";
    ffmpeg(
        &[
            "-f", "lavfi", "-i", picture, "-f", "lavfi", "-i", sound, "-c:v", "ffv1", "-c:a", "flac",
        ],
        &film,
    );
    let clip = cut(&dir, "mono", &film, &[], ["1", "3"], "");
    assert_eq!(brightness(&clip).len(), 50);
    assert!((first_heard(&clip) - 1.0).abs() < 0.05, "{}", first_heard(&clip));
}

/// When each picture of a file is shown, and how long the last one stays.
fn shown(file: &Path) -> Vec<(f64, f64)> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v", "-of", "csv=p=0"])
        .args(["-show_entries", "packet=pts_time,duration_time"])
        .arg(file)
        .output()
        .unwrap();
    let number = |field: Option<&str>| field.and_then(|f| f.parse::<f64>().ok()).unwrap_or(0.0);
    let text = String::from_utf8(out.stdout).unwrap();
    let mut shown: Vec<_> = text
        .lines()
        .map(|line| line.split(','))
        .map(|mut line| (number(line.next()), number(line.next())))
        .collect();
    shown.sort_by(|a, b| a.0.total_cmp(&b.0));
    shown
}

#[test]
fn the_last_slide_of_a_clip_stays_as_long_as_in_the_film() {
    let dir = scratch("clip-slides");
    let film = dir.join("slides.mkv");
    let picture = "testsrc2=size=160x90:rate=1/5:duration=30";
    ffmpeg(&["-f", "lavfi", "-i", picture, "-c:v", "ffv1"], &film);
    for (name, ends, slides, last) in [("in", ["5", "12"], 2, 2.0), ("end", ["20", "30"], 2, 5.0)] {
        let clip = shown(&cut(&dir, name, &film, &[], ends, ""));
        // Players leave out the last picture, a repeat without a length.
        assert_eq!(clip.len(), slides + 1, "{name}: {clip:?}");
        let stays = clip[slides].0 - clip[slides - 1].0;
        assert!((stays - last).abs() < 0.1, "{name}: {clip:?}");
    }
}

#[test]
fn a_clip_after_the_end_of_a_sound_file_has_its_pictures() {
    let dir = scratch("clip-beside");
    let (film, sound) = (dir.join("film.mkv"), dir.join("sound.flac"));
    let picture = "color=gray:size=160x90:rate=25:duration=12";
    ffmpeg(&["-f", "lavfi", "-i", picture, "-c:v", "ffv1"], &film);
    ffmpeg(&["-f", "lavfi", "-i", "sine=duration=3"], &sound);
    let beside = format!("engine.options.audio-files=\"{}\"", sound.display());
    let clip = cut(&dir, "beside-clip", &film, &["--set", &beside], ["6", "8"], "");
    assert_eq!(brightness(&clip).len(), 50);
}

#[test]
fn a_clip_after_the_end_of_the_sound_has_its_pictures() {
    let dir = scratch("clip-quiet");
    let film = dir.join("quiet.mkv");
    let picture = "color=gray:size=160x90:rate=25:duration=12";
    let sound = "sine=duration=3";
    ffmpeg(
        &[
            "-f", "lavfi", "-i", picture, "-f", "lavfi", "-i", sound, "-c:v", "ffv1", "-c:a", "flac",
        ],
        &film,
    );
    let clip = cut(&dir, "quiet-clip", &film, &[], ["6", "9"], "");
    assert_eq!(brightness(&clip).len(), 75);
}

#[test]
fn a_clip_from_a_server_may_have_few_pictures() {
    let dir = scratch("clip-sparse");
    let film = dir.join("sparse.mkv");
    let picture = "color=gray:size=160x90:rate=1/3:duration=30";
    ffmpeg(&["-f", "lavfi", "-i", picture, "-c:v", "ffv1"], &film);
    let film = serve_film(film.to_str().unwrap(), Arrives::Whole);
    let clip = cut(&dir, "sparse-clip", Path::new(&film), &[], ["1", "11"], "");
    assert!(!brightness(&clip).is_empty());
}

#[test]
fn a_clip_of_a_recording_without_an_index_begins_where_it_says() {
    let dir = scratch("clip-ts");
    let numbered = numbered(&dir);
    let film = dir.join("air.ts");
    // One whole picture at the beginning and none after it.
    let coded = [
        "-an",
        "-sn",
        "-c:v",
        "libx264",
        "-qp",
        "8",
        "-g",
        "500",
        "-sc_threshold",
        "0",
    ];
    let even = ["-vf", "crop=320:180:0:0,format=yuv420p"];
    ffmpeg(
        &[&["-i", numbered.to_str().unwrap()][..], &coded, &even].concat(),
        &film,
    );
    let before = brightness(&film);
    let clip = brightness(&cut(&dir, "ts", &film, &[], ["6", "8"], ""));
    assert_eq!(clip.len(), 50);
    for (i, (level, _)) in clip.iter().enumerate() {
        assert!(level.abs_diff(before[150 + i].0) <= 3, "picture {i}: {level}");
    }
}

#[test]
fn a_clip_keeps_the_delay_of_the_sound_and_the_colours() {
    let dir = scratch("clip-sync");
    let film = dir.join("beep.mkv");
    let picture = "color=gray:size=160x90:rate=25:duration=10,format=yuv420p10le,\
                   setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv";
    let sound = "aevalsrc='if(between(t,5,5.2),0.8*sin(2000*PI*t),0)|0':s=48000:d=10";
    ffmpeg(
        &[
            "-f", "lavfi", "-i", picture, "-f", "lavfi", "-i", sound, "-c:v", "ffv1", "-c:a", "flac",
        ],
        &film,
    );
    // Late sound is there from the start on, and early sound to the end.
    for (name, delay, ends, heard) in [
        ("none", "0", ["4", "7"], 1.0),
        ("late", "0.5", ["4", "7"], 1.5),
        ("late-start", "0.5", ["5.4", "7"], 0.1),
        ("early", "-0.5", ["4", "7"], 0.5),
        ("early-end", "-0.5", ["2", "4.6"], 2.5),
    ] {
        let delay = format!("engine.options.audio-delay=\"{delay}\"");
        let clip = cut(&dir, name, &film, &["--set", &delay], ends, "");
        let first = first_heard(&clip);
        assert!((first - heard).abs() < 0.05, "{name}: {first}");
    }
    let about = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v", "-of", "csv=p=0"])
        .args([
            "-show_entries",
            "stream=pix_fmt,color_transfer,color_primaries,color_space",
        ])
        .arg(dir.join("none.mp4"))
        .output()
        .unwrap();
    let about = String::from_utf8(about.stdout).unwrap();
    assert_eq!(about.trim(), "yuv420p10le,bt2020nc,smpte2084,bt2020");
}

#[test]
fn a_clip_has_captions_that_stand_at_the_top_alone() {
    let dir = scratch("clip-second");
    let film = numbered(&dir);
    let trace = dir.join("trace");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let film = film.to_str().unwrap();
    let mut t = Term::spawn("second", true, &args(&[film]), Stdio::null(), &env);
    assert!(t.playing());
    t.send(b" :sub off\r:sub2 eng\r:5\r");
    wait_for_trace(&trace, "seek ", 1);
    for (name, keys) in [("with", ""), ("without", "s")] {
        t.send(format!(":clip {}/{name}\r", dir.display()).as_bytes());
        t.see("the line at the top", |s| {
            let row = |a: &str, b: &str| s.iter().any(|r| r.contains(a) && r.contains(b));
            row("Start  0:04.000", "End  0:06.000") && row("IIIIIIII", "") && row("s subtitles", "subs en")
        });
        t.send(format!("{keys}\r").as_bytes());
        wait_for_trace(&trace, "say Saved", if name == "with" { 1 } else { 2 });
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    // The film is dark there.
    let white = |name: &str| {
        let raw = dir.join(format!("{name}.raw"));
        let args = ["-vf", "format=gray", "-frames:v", "1", "-f", "rawvideo"];
        let clip = dir.join(format!("{name}.mp4"));
        ffmpeg(&[&["-ss", "1", "-i", clip.to_str().unwrap()][..], &args].concat(), &raw);
        std::fs::read(raw).unwrap()[..320 * 40]
            .iter()
            .filter(|p| **p > 120)
            .count()
    };
    assert!(
        white("with") > 20 && white("without") == 0,
        "{} {}",
        white("with"),
        white("without")
    );
}

#[test]
fn music_with_a_cover_is_no_film_to_clip() {
    let dir = scratch("clip-cover");
    let music = dir.join("song.m4a");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=duration=20",
            "-f",
            "lavfi",
            "-i",
            "color=red:size=200x200:rate=1:duration=1",
            "-t",
            "20",
            "-c:v",
            "png",
            "-c:a",
            "aac",
            "-disposition:v:0",
            "attached_pic",
        ],
        &music,
    );
    let mut t = Term::spawn("cover", true, &args(&[music.to_str().unwrap()]), Stdio::null(), &[]);
    assert!(t.playing());
    t.send(b" c");
    t.sees("No film to clip");
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn a_clip_takes_the_captions_one_sees_of_a_file_with_several() {
    let dir = scratch("clip-several");
    let film = dir.join("film.mkv");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:size=320x180:rate=25:duration=4",
            "-c:v",
            "ffv1",
        ],
        &film,
    );
    let said = |name: &str, text: &str| {
        let file = dir.join(name);
        std::fs::write(&file, format!("1\n00:00:00,000 --> 00:00:04,000\n{text}\n")).unwrap();
        file
    };
    let (first, second) = (said("first.srt", "MM"), said("second.srt", "MMMM\nMMMM"));
    ffmpeg(
        &[
            "-i",
            first.to_str().unwrap(),
            "-i",
            second.to_str().unwrap(),
            "-map",
            "0",
            "-map",
            "1",
            "-c",
            "copy",
            "-f",
            "matroska",
        ],
        &dir.join("film.mks"),
    );
    let white = |name: &str, given: &[&str], keys: &str, inside: &str| {
        let trace = dir.join(format!("trace-{name}"));
        let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
        let given = args(&[given, &[film.to_str().unwrap()]].concat());
        let mut t = Term::spawn(name, true, &given, Stdio::null(), &env);
        assert!(t.playing());
        t.send(format!(" {keys}:clip {}/{name}\r{inside}\r", dir.display()).as_bytes());
        wait_for_trace(&trace, "say Saved", 1);
        t.send(b"q");
        assert_eq!(t.wait_exit(), Some(0));
        let raw = dir.join(format!("{name}.raw"));
        let clip = dir.join(format!("{name}.mp4"));
        ffmpeg(
            &[
                "-i",
                clip.to_str().unwrap(),
                "-vf",
                "format=gray",
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
            ],
            &raw,
        );
        std::fs::read(raw).unwrap().iter().filter(|p| **p > 120).count()
    };
    let (one, other) = (white("one", &[], "", ""), white("other", &[], "s", ""));
    assert!(one > 5 && other > one * 2, "{one} {other}");
    // Hidden over the film, they are in a clip only when its own key says so.
    let hidden = ["--set", "engine.options.sub-visibility=\"no\""];
    assert_eq!(white("hidden", &hidden, "", ""), 0);
    assert_eq!(white("back", &hidden, "", "s"), one);
}

#[test]
fn a_film_that_became_a_pipe_is_not_opened_again() {
    let dir = scratch("clip-pipe");
    let film = dir.join("film.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    let list = dir.join("list.m3u");
    std::fs::write(&list, film.to_str().unwrap()).unwrap();
    // Typed or out of a list.
    for (name, source) in [("typed", &film), ("listed", &list)] {
        let _ = std::fs::remove_file(&film);
        std::fs::copy(clip(30), &film).unwrap();
        let trace = dir.join(format!("trace-{name}"));
        let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
        let mut t = Term::spawn(name, true, &args(&[source.to_str().unwrap()]), Stdio::null(), &env);
        assert!(t.playing());
        std::fs::remove_file(&film).unwrap();
        let pipe = std::ffi::CString::new(film.to_str().unwrap()).unwrap();
        // SAFETY: the name is NUL-terminated.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        t.send(format!(" :clip {}/{name}\r\r", dir.display()).as_bytes());
        t.sees("film.mkv may not be opened");
        t.send(b"q");
        assert_eq!(t.wait_exit(), Some(0));
        assert!(!dir.join(format!("{name}.mp4")).exists());
    }
}

#[test]
fn a_clip_a_server_breaks_off_is_not_saved() {
    let dir = scratch("clip-broken");
    // How much of the film arrives, and a clip that goes on behind it: a long
    // one, a very short one, and one near the end of the film.
    for (i, (arrives, from, to)) in [(50, "5", "25"), (50, "14.8", "15.7"), (94, "20", "29.8")]
        .into_iter()
        .enumerate()
    {
        let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let film = serve_film(&clip(30), Arrives::Until(gone.clone(), arrives));
        let trace = dir.join(format!("trace-{i}"));
        let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
        let mut t = Term::spawn(&format!("broken-{i}"), true, &args(&[&film]), Stdio::null(), &env);
        assert!(t.playing());
        t.send(format!(" :{from}\rv:{to}\rv:clip {}/broken-{i}\r", dir.display()).as_bytes());
        t.sees("Enter save");
        gone.store(true, std::sync::atomic::Ordering::SeqCst);
        t.send(b"\r");
        t.sees("Not saved: ");
        t.send(b"q");
        assert_eq!(t.wait_exit(), Some(0));
        assert!(mp4s(&dir).is_empty(), "{i}");
    }
}

#[test]
fn a_clip_from_a_server_may_go_on_behind_the_sound() {
    let dir = scratch("clip-quiet");
    let film = dir.join("quiet.mkv");
    let picture = "testsrc2=size=320x180:rate=25:duration=20";
    let sound = "sine=duration=8";
    let inputs = ["-f", "lavfi", "-i", picture, "-f", "lavfi", "-i", sound];
    ffmpeg(&[&inputs[..], &["-c:v", "ffv1", "-c:a", "flac"]].concat(), &film);
    let film = serve_film(film.to_str().unwrap(), Arrives::Whole);
    let clip = cut(&dir, "quiet-clip", Path::new(&film), &[], ["6", "14"], "");
    assert!(brightness(&clip).len() >= 199);
}

#[test]
fn a_clip_from_a_server_is_whole_when_its_end_comes_all_at_once() {
    let dir = scratch("clip-burst");
    let film = dir.join("burst.mkv");
    let picture = "testsrc2=size=320x180:rate=25:duration=20";
    let inputs = ["-f", "lavfi", "-i", picture, "-f", "lavfi", "-i", "sine=duration=8"];
    ffmpeg(&[&inputs[..], &["-c:v", "ffv1", "-c:a", "flac"]].concat(), &film);
    for i in 0..4 {
        let held = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let served = serve_film(film.to_str().unwrap(), Arrives::Held(held.clone(), 88));
        let name = format!("burst-{i}");
        let trace = dir.join(format!("trace-{name}"));
        let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
        let mut t = Term::spawn(&name, true, &args(&[&served]), Stdio::null(), &env);
        assert!(t.playing());
        t.send(format!(" :6\rv:20\rv:clip {}/{name}\r", dir.display()).as_bytes());
        t.sees("Enter save");
        held.store(true, std::sync::atomic::Ordering::SeqCst);
        t.send(b"\r");
        std::thread::sleep(std::time::Duration::from_secs(3));
        held.store(false, std::sync::atomic::Ordering::SeqCst);
        wait_for_trace(&trace, "say Saved", 1);
        t.send(b"q");
        assert_eq!(t.wait_exit(), Some(0));
    }
}

#[test]
fn a_clip_shows_both_ends_and_the_strip_at_once() {
    let mut t = paused("clip-first", &["--set", "ui.hide_after=60", &clip(30)], 120, 40);
    t.send(b":10\r");
    t.sees("0:10");
    t.send(b"c");
    t.see("three pictures", |_| {
        let out = t.output();
        ["i=4,", "i=5,", "i=6,"].iter().all(|id| out.contains(id))
    });
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
}

#[test]
fn a_film_ytdlp_found_in_a_list_can_be_cut() {
    let dir = scratch("clip-page");
    for page in ["watch", "episode"] {
        std::fs::write(dir.join(page), "<html>no media here</html>").unwrap();
    }
    let (base, _) = serve(&dir);
    let media = serve_film(&clip(30), Arrives::Whole);
    let (page, episode) = (format!("{base}/watch"), format!("{base}/episode"));
    let list = serde_json::json!({"_type": "playlist", "extractor": "x", "webpage_url": page,
        "entries": [{"_type": "url", "url": episode, "ie_key": "Generic", "title": "One"}]});
    let film = serde_json::json!({"extractor": "x", "webpage_url": episode, "title": "One", "ext": "mkv",
        "protocol": "http", "url": media});
    let (path, log, _bin) = ytdlp("clip-page", None);
    let says =
        format!("#!/bin/sh\ncase \"$*\" in */watch*) echo '{list}';; */episode*) echo '{film}';; *) exit 1;; esac\n");
    std::fs::write(log.with_file_name("yt-dlp"), says).unwrap();
    // With the limits of kinetty for yt-dlp, and with those of mpv.
    for (name, own) in [("page", &[][..]), ("own", &["--set", "engine.options.ytdl=\"yes\""])] {
        let trace = dir.join(format!("trace-{name}"));
        let env = [("PATH", path.as_str()), ("KINETTY_TRACE", trace.to_str().unwrap())];
        let given = [own, &[page.as_str()]].concat();
        let mut t = Term::spawn(name, true, &args(&given), Stdio::null(), &env);
        assert!(t.playing(), "{}", t.output());
        t.send(format!(" :5\rv:7\rv:clip {}/{name}\r", dir.display()).as_bytes());
        t.see("three pictures", |_| {
            let out = t.output();
            ["i=4,", "i=5,", "i=6,"].iter().all(|id| out.contains(id))
        });
        t.send(b"\r");
        wait_for_trace(&trace, "say Saved", 1);
        t.send(b"q");
        assert_eq!(t.wait_exit(), Some(0));
    }
}

#[test]
fn a_clip_that_plays_is_not_where_the_film_was_left() {
    let dir = scratch("clip-place");
    let (session, result) = manifest(&dir, &clip(30), "", None);
    let mut t = Term::spawn(
        "place",
        true,
        &["--session", session.to_str().unwrap()],
        Stdio::null(),
        &[],
    );
    assert!(t.playing());
    t.send(b" :10\rv:12\rv:20\rc ");
    t.sees("Space stop");
    // A button that comes up beside everything stops nothing.
    t.send(b"\x1b[<0;2;1m");
    t.see("the clip goes on", |s| s.iter().any(|r| r.contains("Play  0:11")));
    // A window too small for the pictures has none.
    let before = t.output().len();
    t.resize(38, 10);
    t.see("no pictures", |_| {
        let out = &t.output()[before..];
        ["i=4,", "i=5,", "i=6,"]
            .iter()
            .all(|id| out.contains(&format!("a=d,d=I,{id}")))
    });
    t.send(b"q");
    assert_eq!(t.wait_exit(), Some(0));
    let ended: serde_json::Value = serde_json::from_slice(&std::fs::read(result).unwrap()).unwrap();
    let place = ended["position"].as_f64().unwrap();
    assert!((place - 20.0).abs() < 0.2, "{ended}");
}

#[test]
fn a_second_clip_shows_how_far_it_is_when_the_first_is_done() {
    let dir = scratch("clip-two");
    let film = dir.join("long.mkv");
    let part = dir.join("part.mkv");
    let noise = "testsrc2=size=1280x720:rate=25:duration=40";
    ffmpeg(&["-f", "lavfi", "-i", noise, "-c:v", "mpeg4", "-q:v", "3"], &part);
    // Long enough to be on its way for as long as the other one is announced.
    ffmpeg(
        &["-stream_loop", "7", "-i", part.to_str().unwrap(), "-c", "copy"],
        &film,
    );
    let trace = dir.join("trace");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let mut t = Term::spawn("two", true, &args(&[film.to_str().unwrap()]), Stdio::null(), &env);
    assert!(t.playing());
    let clip = |t: &mut Term, name: &str| t.send(format!(":clip {}/{name}\r\r", dir.display()).as_bytes());
    t.send(b" :0\rv:319\rv");
    clip(&mut t, "long");
    wait_for_trace(&trace, "say Saving", 1);
    t.send(b"v:0\rv:1\rv");
    t.send(format!(":clip {}/other\r\r", dir.display()).as_bytes());
    wait_for_trace(&trace, "say Saved", 1);
    wait_for_trace(&trace, "say Saving", 3);
    t.see("the long one again", |s| {
        s.iter().any(|r| r.contains("Saving") && r.contains("long.mp4"))
    });
    t.send(b"\x03");
    assert!(t.wait_exit().is_some());
}

#[test]
fn a_clip_replaces_a_file_only_for_the_key_that_says_so() {
    let dir = scratch("clip-over");
    std::fs::create_dir(dir.join("later")).unwrap();
    let mut t = paused("clip-over-term", &[&clip(6)], 120, 40);
    t.send(format!(":clip {}/later/one\r", dir.display()).as_bytes());
    t.sees("Esc back");
    std::fs::remove_dir(dir.join("later")).unwrap();
    t.send(b"!");
    t.sees("Not saved: no folder");
    std::fs::create_dir(dir.join("later")).unwrap();
    let file = dir.join("later/one.mp4");
    std::fs::write(&file, "mine").unwrap();
    t.send(b"\r");
    t.sees("(! replaces it)");
    assert_eq!(std::fs::read(&file).unwrap(), b"mine");
    t.send(b"!");
    wait_for_trace(&t.trace, "say Saved", 1);
    assert!(std::fs::metadata(&file).unwrap().len() > 1000);
    t.send(b"q");
    assert!(t.wait_exit().is_some());
}
