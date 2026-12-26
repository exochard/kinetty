//! A clip: a part of the film saved as a file of its own. [`Clip`] is what the
//! viewer cuts, two ends with a picture of each and a strip of small ones
//! around them. [`write`] plays that part once more in a silent mpv core that
//! encodes it, so a clip has the tracks, the captions and the limits of what
//! plays.

use std::collections::BTreeMap;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

use crate::config::{Rgb, mix};
use crate::mpv::{EndReason, Event, Mpv};
use crate::opening::{Gate, Rules};
use crate::save::Order;
use crate::timeline::column_at;

/// The start and the end, in the film's time. The end is the first moment that
/// is no longer in the clip, so the length is the difference.
pub type Ends = [f64; 2];

pub struct Clip {
    pub ends: Ends,
    /// The one the keys move.
    pub end: usize,
    pub captions: bool,
    pub window: Window,
    /// The film plays it, from the start and over again.
    pub playing: bool,
    /// The viewer chose the ends, or a loop did.
    pub chosen: bool,
    /// The pointer has hold of an end.
    pub held: bool,
    /// Name and `!` as typed.
    pub typed: (String, bool),
    /// How long a picture stands.
    pub frame: f64,
    pub film: f64,
    pub before: Before,
    pub pictures: Pictures,
}

/// What the film goes back to.
pub struct Before {
    pub paused: bool,
    pub time: f64,
    pub moved: bool,
    /// Whether captions show, as mpv says it.
    pub captions: String,
}

/// Raw pictures by what they show, and what was last asked for and sent.
#[derive(Default)]
pub struct Pictures {
    pub ends: [Option<Vec<u8>>; 2],
    pub asked: [Option<(f64, (u32, u32))>; 2],
    pub strip: BTreeMap<i64, Vec<u8>>,
    pub strip_asked: Option<(Window, (u32, u32))>,
    /// How often each of the two ends and the strip got something new.
    pub news: [u64; 3],
    /// What the three on the screen were drawn from.
    pub drawn: [Option<Drawn>; 3],
}

/// Where a picture is, and all it depends on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drawn {
    pub at: (u32, u32, u32, u32),
    pub news: u64,
    pub ends: Ends,
    pub window: Window,
}

impl Clip {
    pub fn new(ends: Ends, frame: f64, film: f64, before: Before) -> Self {
        let mut clip = Clip {
            ends: [0.0, film],
            end: 0,
            captions: true,
            window: Window::default(),
            playing: false,
            chosen: false,
            held: false,
            typed: Default::default(),
            frame,
            film,
            before,
            pictures: Default::default(),
        };
        clip.set(ends);
        clip
    }

    /// Put both ends, as far as the film goes.
    pub fn set(&mut self, ends: Ends) {
        let start = ends[0].clamp(0.0, (self.film - self.frame).max(0.0));
        let least = start + self.frame;
        self.ends = [start, ends[1].clamp(least, self.film.max(least))];
    }

    pub fn length(&self) -> f64 {
        self.ends[1] - self.ends[0]
    }

    /// Put an end somewhere, at least a picture away from the other.
    pub fn put(&mut self, end: usize, time: f64) {
        self.end = end;
        self.ends[end] = match end {
            0 => time.min(self.ends[1] - self.frame).max(0.0),
            _ => time.max(self.ends[0] + self.frame).min(self.film),
        };
    }

    /// Move the chosen end.
    pub fn shift(&mut self, by: f64) {
        self.put(self.end, self.ends[self.end] + by);
    }

    /// The moment whose picture stands for an end: the last one in the clip
    /// for the second.
    pub fn moment(&self, end: usize) -> f64 {
        match end {
            0 => self.ends[0],
            _ => (self.ends[1] - self.frame).max(self.ends[0]),
        }
    }
}

/// The part of the film the strip shows: where it starts, and the seconds from
/// one small picture to the next, none before it is chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Window {
    pub start: f64,
    pub step: f64,
}

impl Window {
    /// Steps a person counts in.
    const STEPS: [f64; 14] = [
        0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0, 3600.0,
    ];

    /// Room for both ends and what is around them. It stays where it is while
    /// they are well inside. `fits` is how many pictures the strip holds.
    pub fn around(self, ends: Ends, film: f64, fits: f64) -> Self {
        let length = ends[1] - ends[0];
        let span = self.step * fits;
        let (left, right) = (self.start, self.start + span);
        let margin = span / 25.0;
        let inside = (ends[0] >= left + margin || left <= 0.0 && ends[0] >= 0.0)
            && (ends[1] <= right - margin || right >= film && ends[1] <= right);
        // A clip that is a sliver of the strip gets a closer look.
        let known = self.step == Self::STEPS[0] || length >= span / 12.0;
        if self.step > 0.0 && inside && known {
            return self;
        }
        let step = Self::STEPS.into_iter().find(|step| step * fits >= length * 2.4);
        let step = step.unwrap_or(length * 2.4 / fits).min(film / fits);
        let start = (ends[0] + ends[1] - step * fits) / 2.0;
        // Pictures taken for one place serve the next one as well.
        let start = (start / step).round() * step;
        Window {
            start: start.clamp(0.0, (film - step * fits).max(0.0)),
            step,
        }
    }

    pub fn span(&self, fits: f64) -> f64 {
        self.step * fits
    }

    /// The small pictures it takes, by number, and the moment each one shows.
    pub fn moments(&self, fits: f64, film: f64) -> impl Iterator<Item = (i64, f64)> + use<> {
        let step = self.step;
        let first = (self.start / step).floor() as i64;
        let last = ((self.start + self.span(fits)) / step - 1e-6).floor() as i64;
        (first..=last.max(first)).map(move |i| (i, ((i as f64 + 0.5) * step).min(film - 0.05).max(0.0)))
    }

    pub fn number(&self, moment: f64) -> i64 {
        (moment / self.step).floor() as i64
    }

    /// The column of a time in a strip of `width` cells.
    pub fn column(&self, time: f64, width: usize, fits: f64) -> usize {
        column_at((time - self.start).max(0.0), width, self.span(fits))
    }
}

/// The strip: small pictures side by side with a gap between them, dark
/// outside the clip. Those not there yet are left out.
pub fn strip(clip: &Clip, size: (u32, u32), small: (u32, u32), paper: Rgb) -> Vec<u8> {
    let (width, height) = (size.0 as usize, size.1 as usize);
    let (w, h) = (small.0 as usize, small.1 as usize);
    let fits = width as f64 / w as f64;
    let window = clip.window;
    let mut out = Vec::with_capacity(width * height * 4);
    for _ in 0..width * height {
        out.extend([paper[0], paper[1], paper[2], 255]);
    }
    let empty = mix([128; 3], paper, 14, 100);
    // Darker than the clip is outside of it, also when the film is a dark one.
    let dim = if paper.iter().all(|c| *c < 128) { [0; 3] } else { paper };
    for x in 0..width {
        let time = window.start + (x as f64 + 0.5) / width as f64 * window.span(fits);
        let place = time / window.step;
        let column = ((place - place.floor()) * w as f64) as usize;
        // The gap, which also tells one picture from the next.
        if column + 2 >= w {
            continue;
        }
        let picture = clip.pictures.strip.get(&(place.floor() as i64));
        let part = if (clip.ends[0]..clip.ends[1]).contains(&time) {
            100
        } else {
            28
        };
        for y in 0..height.min(h) {
            let from = (y * w + column) * 4;
            let shown = picture.and_then(|p| p.get(from..from + 3)).unwrap_or(&empty);
            let to = (y * width + x) * 4;
            for c in 0..3 {
                let (ink, dim) = (u32::from(shown[c]), u32::from(dim[c]));
                out[to + c] = ((ink * part + dim * (100 - part)) / 100) as u8;
            }
        }
    }
    out
}

/// What a clip is made from.
pub struct Job {
    pub source: String,
    pub ends: Ends,
    /// How long a picture stands.
    pub frame: f64,
    /// Those of the player.
    pub options: Vec<(String, String)>,
    pub headers: Vec<String>,
    pub rules: Rules,
    /// Values that hold now, a track by its number among them.
    pub now: Vec<(&'static str, String)>,
    /// Its colours need more than eight bits.
    pub deep: bool,
}

/// Encode into `part`. `news` is told of every further percent.
pub fn write(job: Job, part: &Path, order: &Order, mut news: impl FnMut()) -> Result<(), String> {
    yield_to_the_film();
    let failed = |e: crate::mpv::Error| e.message;
    let length = job.ends[1] - job.ends[0];
    let mpv = Mpv::new(&options(&job, part)?).map_err(failed)?;
    for h in &job.headers {
        mpv.command(&["change-list", "http-header-fields", "append", h])
            .map_err(failed)?;
    }
    for sound in &job.rules.sound {
        mpv.command(&["change-list", "audio-files", "append", sound])
            .map_err(failed)?;
    }
    let extras = job.rules.extras.clone();
    let mut gate = Gate::new(job.rules);
    mpv.hook_opening().map_err(failed)?;
    mpv.command(&["loadfile", &job.source]).map_err(failed)?;
    let mut why: Option<String> = None;
    let mut given_up = None;
    loop {
        order.wanted()?;
        match mpv.wait_event(if given_up.is_some() { 0.0 } else { 0.1 }) {
            Event::Loading(id) => {
                let refused = gate.loading(&mpv);
                mpv.continue_hook(id);
                if let Some(name) = refused {
                    return Err(format!("{name} may not be opened"));
                }
            }
            Event::NotOpened(id) => {
                gate.failed(&mpv);
                mpv.continue_hook(id);
            }
            Event::GivenUp(id) => given_up = Some(id),
            Event::Nothing => {
                given_up.take().inspect(|id| mpv.continue_hook(*id));
            }
            Event::Preloaded(id) => {
                gate.opened(&mpv);
                mpv.continue_hook(id);
            }
            Event::FileLoaded => {
                // What a caller names on the network comes after the film.
                for extra in extras.iter().filter(|e| crate::opening::network(&e.path)) {
                    let args: Vec<&str> = extra.add.iter().map(String::as_str).collect();
                    let _ = mpv.command(&args);
                }
                for (name, value) in job.now.iter().filter(|(name, _)| TRACKS.contains(name)) {
                    mpv.command(&["set", name, value]).map_err(failed)?;
                    if value != "no" && mpv.property(name).as_ref() != Some(value) {
                        return Err("a track of the film is missing".into());
                    }
                }
                mpv.command(&["set", "pause", "no"]).map_err(failed)?;
            }
            Event::Log { level, text, .. } if why.is_none() && matches!(level.as_str(), "error" | "fatal") => {
                why = Some(text.trim_end().trim_end_matches('.').to_owned());
            }
            Event::EndFile(EndReason::Eof, _) => break,
            Event::EndFile(EndReason::Redirect, _) => {}
            Event::EndFile(EndReason::Error(e) | EndReason::NotOpened(e), _) => return Err(why.unwrap_or(e)),
            Event::EndFile(..) | Event::Shutdown => return Err(why.unwrap_or("mpv stopped".into())),
            _ => {}
        }
        let at = mpv.property("time-pos").and_then(|t| t.parse::<f64>().ok());
        if let Some(at) = at {
            let percent = (at - job.ends[0]) / length * 100.0;
            if order.progress(percent.clamp(0.0, 99.0) as u32) {
                news();
            }
        }
    }
    // The end of the file is written when the core goes.
    drop(mpv);
    match is_whole(part) {
        Ok(true) => Ok(()),
        Ok(false) => Err(why.unwrap_or("the encoder wrote no picture".into())),
        Err(e) => Err(e.to_string()),
    }
}

const TRACKS: [&str; 3] = ["aid", "sid", "secondary-sid"];

/// The encoder gets what the film leaves. Its threads inherit this one's rank.
fn yield_to_the_film() {
    // SAFETY: plain values. On Linux it holds for the calling thread alone.
    #[cfg(target_os = "linux")]
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
}

fn options(job: &Job, part: &Path) -> Result<Vec<(String, String)>, String> {
    let part = std::path::absolute(part).map_err(|e| e.to_string())?;
    let part = crate::text::from_bytes(std::os::unix::ffi::OsStrExt::as_bytes(part.as_os_str()));
    let mut options = job.options.clone();
    // What stands for the picture on the screen or the sound in the room.
    let ours =
        |name: &str| ["vf", "af", "panscan"].contains(&name) || name.starts_with("vf-") || name.starts_with("af-");
    options.retain(|(name, _)| !ours(name));
    // The last moment is the one before the end, however times were rounded.
    let (end, frame) = (job.ends[1] - 0.005, job.frame);
    // mpv gives the last picture no length, and players leave out one without.
    // A copy after it is the one left out. At the end of the film the copy comes
    // with the time of the picture before it.
    let last = format!(
        "trim=end={end:.6},tpad=stop=1:stop_mode=clone,setpts='if(lte(PTS,PREV_OUTPTS),PREV_OUTPTS+{frame:.6}/TB,PTS)'"
    );
    // The encoder takes even sizes only.
    let shape = "crop=trunc(iw/2)*2:trunc(ih/2)*2:0:0";
    let depth = if job.deep { "yuv420p10" } else { "yuv420p" };
    let (encoder, quality) = encoder()?;
    let more = [
        ("start", format!("{:.6}", job.ends[0])),
        ("end", format!("{:.6}", end + frame)),
        ("length", "none".into()),
        ("vf", format!("lavfi=[{last},{shape},format={depth}]")),
        ("af", format!("lavfi=[atrim=end={end:.6}]")),
        ("o", part),
        ("of", "mp4".into()),
        ("ofopts", "movflags=+faststart".into()),
        ("ovc", encoder.into()),
        ("ovcopts", quality.into()),
        ("oac", "aac".into()),
        ("oacopts", "b=192k".into()),
        ("vo", "lavc".into()),
        ("ao", "lavc".into()),
        ("hwdec", "no".into()),
        ("pause", "yes".into()),
        ("idle", "yes".into()),
        ("keep-open", "no".into()),
        ("loop-file", "no".into()),
        ("loop-playlist", "no".into()),
        ("hr-seek", "yes".into()),
        ("speed", "1".into()),
        ("volume", "100".into()),
        ("mute", "no".into()),
        ("framedrop", "no".into()),
    ];
    let own = |(name, value): (&str, String)| (name.to_owned(), value);
    options.extend(more.into_iter().map(own));
    options.extend(job.now.iter().cloned().map(own));
    Ok(options)
}

/// H.264, which plays everywhere, in a quality that shows no loss.
fn encoder() -> Result<(&'static str, &'static str), String> {
    const ENCODERS: [(&str, &str); 2] = [("libx264", "crf=18,preset=medium"), ("libopenh264", "b=12M")];
    let plain = [
        ("config", "no"),
        ("terminal", "no"),
        ("idle", "yes"),
        ("vo", "null"),
        ("ao", "null"),
    ];
    let plain = plain.map(|(name, value)| (name.to_owned(), value.to_owned()));
    let mpv = Mpv::new(&plain).map_err(|e| e.message)?;
    let known = mpv.property("encoder-list").unwrap_or_default();
    let has = |name: &str| known.contains(&format!("\"{name}\""));
    let found = ENCODERS.into_iter().find(|(name, _)| has(name));
    found.ok_or("this FFmpeg has no H.264 encoder".into())
}

/// Whether an MP4 has its index, which is written last.
fn is_whole(file: &Path) -> std::io::Result<bool> {
    let mut file = std::fs::File::open(file)?;
    let length = file.metadata()?.len();
    let mut at = 0u64;
    let mut index = false;
    while at + 8 <= length {
        let mut head = [0u8; 16];
        file.seek(SeekFrom::Start(at))?;
        let read = file.read(&mut head)?;
        let short = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        let size = match short {
            0 => length - at,
            1 if read == 16 => u64::from_be_bytes(head[8..].try_into().expect("eight bytes")),
            size => u64::from(size),
        };
        if size < 8 || at + size > length {
            return Ok(false);
        }
        index |= &head[4..8] == b"moov";
        at += size;
    }
    Ok(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(ends: Ends) -> Clip {
        let before = Before {
            paused: false,
            time: 0.0,
            moved: false,
            captions: String::new(),
        };
        Clip::new(ends, 0.04, 100.0, before)
    }

    #[test]
    fn the_ends_stay_in_the_film_and_a_picture_apart() {
        let mut c = clip([98.0, 103.0]);
        assert_eq!(c.ends, [98.0, 100.0]);
        c.shift(5.0);
        assert!((c.length() - 0.04).abs() < 1e-9);
        c.put(0, -3.0);
        c.put(1, 99.0);
        assert_eq!(c.ends, [0.0, 99.0]);
        assert_eq!(c.moment(0), 0.0);
        assert!((c.moment(1) - 98.96).abs() < 1e-9);
        assert!((clip([200.0, 1.0]).length() - 0.04).abs() < 1e-9);
    }

    #[test]
    fn the_strip_shows_the_clip_and_what_is_around_it() {
        let nothing = Window::default();
        let window = nothing.around([208.75, 214.417], 629.0, 5.0);
        let edges = (window.start, window.start + window.span(5.0));
        assert!(edges.0 < 207.0 && edges.1 > 216.0, "{edges:?}");
        // Small steps leave it where it is, and one to its edge does not.
        assert_eq!(window.around([209.0, 214.0], 629.0, 5.0), window);
        let moved = window.around([edges.0, 214.0], 629.0, 5.0);
        assert!(moved.start < edges.0);
        for (ends, film) in [
            ([0.0, 5.0], 629.0),
            ([626.0, 629.0], 629.0),
            ([0.0, 3.0], 3.0),
            ([0.0, 0.04], 1.0),
        ] {
            let w = nothing.around(ends, film, 5.0);
            assert!(w.start >= 0.0 && w.start <= ends[0], "{w:?}");
            assert!(
                w.start + w.span(5.0) >= ends[1] - 1e-9 && w.start + w.span(5.0) <= film + 1e-9,
                "{w:?}"
            );
            assert!(w.moments(5.0, film).all(|(_, at)| (0.0..film).contains(&at)));
            // Once chosen it holds.
            assert_eq!(w.around(ends, film, 5.0), w);
        }
    }

    #[test]
    fn the_strip_is_dark_outside_the_clip() {
        let mut c = clip([2.0, 4.0]);
        c.window = Window { start: 0.0, step: 2.0 };
        c.pictures.strip = (0..3).map(|i| (i, vec![200; 10 * 2 * 4])).collect();
        c.pictures.strip.remove(&2);
        let out = strip(&c, (30, 2), (10, 2), [0; 3]);
        let at = |x: usize| out[x * 4];
        assert_eq!((at(3), at(13), at(9), at(19)), (56, 200, 0, 0));
        assert!(at(23) < 20, "a picture that is not there");
        assert_eq!(out.len(), 30 * 2 * 4);
    }

    #[test]
    fn a_file_without_its_index_is_not_whole() {
        let file = std::env::temp_dir().join(format!("kinetty-whole-{}.mp4", std::process::id()));
        let part = |name: &[u8; 4], body: usize| {
            let mut out = (8 + body as u32).to_be_bytes().to_vec();
            out.extend(name);
            out.resize(8 + body, 7);
            out
        };
        for (parts, whole) in [
            (vec![part(b"ftyp", 4), part(b"moov", 20), part(b"mdat", 9)], true),
            (vec![part(b"ftyp", 4), part(b"mdat", 9)], false),
            (vec![part(b"moov", 4), part(b"mdat", 9)[..12].to_vec()], false),
            (vec![], false),
        ] {
            std::fs::write(&file, parts.concat()).unwrap();
            assert_eq!(is_whole(&file).unwrap(), whole);
        }
        std::fs::remove_file(file).unwrap();
    }
}
