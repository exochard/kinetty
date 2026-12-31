//! A clip: a part of the film saved as a file of its own. [`Clip`] is what the
//! viewer cuts, two ends with a picture of each and a strip of small ones
//! around them. [`write`] plays that part once more in a silent mpv core that
//! encodes it, so a clip has the tracks, the captions and the limits of what
//! plays.

use std::collections::BTreeMap;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::config::{Rgb, mix};
use crate::mpv::{EndReason, Event, Mpv};
use crate::opening::{Door, Rules};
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
    /// Where the clip was asked for: the cursor of a precise seek counts.
    pub at: f64,
    pub moved: bool,
    /// Whether captions show, those below and those above, as mpv says it.
    pub captions: [String; 2],
}

/// Raw pictures by what they show, and what was last asked for and sent.
#[derive(Default)]
pub struct Pictures {
    pub ends: [Option<Vec<u8>>; 2],
    pub asked: [Option<(f64, (u32, u32))>; 2],
    /// The moments those two are of.
    pub shown: [Option<f64>; 2],
    pub strip: BTreeMap<i64, Vec<u8>>,
    pub strip_asked: Option<(Window, (u32, u32))>,
    /// How often each of the two ends and the strip got something new.
    pub news: [u64; 3],
    /// What the three on the screen were drawn from.
    pub drawn: [Option<Drawn>; 3],
    /// Whether the terminal holds any of them.
    pub there: bool,
}

/// Where a picture is, and all it depends on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drawn {
    pub at: (u32, u32, u32, u32),
    pub news: u64,
    pub ends: Ends,
    pub window: Window,
}

impl Pictures {
    /// Take a picture of an end. While a key is held down those on the way
    /// show where it goes, but none replaces the one that was asked for last.
    pub fn take(&mut self, end: usize, time: f64, size: (u32, u32), pixels: Vec<u8>) -> bool {
        let Some((wanted, asked)) = self.asked[end] else {
            return false;
        };
        if size != asked || time != wanted && self.shown[end] == Some(wanted) {
            return false;
        }
        self.ends[end] = Some(pixels);
        self.shown[end] = Some(time);
        self.news[end] += 1;
        true
    }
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
        (first..=last.max(first)).map(move |i| (i, Self::moment(i, step, film)))
    }

    fn moment(number: i64, step: f64, film: f64) -> f64 {
        ((number as f64 + 0.5) * step).min(film - 0.05).max(0.0)
    }

    /// Whether a small picture taken then is still the one of this number.
    pub fn has(&self, number: i64, time: f64, film: f64) -> bool {
        (Self::moment(number, self.step, film) - time).abs() < 1e-6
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
    /// Those of the tracks that are in files of their own, by the file and the
    /// place in it. Such a track has the number of the moment it was added in.
    pub files: Vec<(&'static str, [String; 2])>,
    /// How much later the sound plays than the film has it.
    pub delay: f64,
    /// Its channels, and samples a second.
    pub sound: (u32, u32),
    /// What the picture's colours are, as mpv says it: primaries and gamma.
    pub colours: [String; 2],
    /// How far before a moment the film has to be opened to have its picture.
    pub early: f64,
}

impl Job {
    /// Its colours need more than eight bits.
    fn deep(&self) -> bool {
        matches!(self.colours[1].as_str(), "pq" | "hlg")
    }
}

/// How far ahead of a picture an exact seek has to start in a file of this
/// format. A recording from the air has no index, so mpv lands anywhere in it
/// and finds no picture before the next whole one.
pub fn early(format: &str) -> f64 {
    if format.contains("mpegts") { 12.0 } else { 0.0 }
}

/// An encoder that has the film open and gets nothing new from it for so long
/// does not go on. mpv itself gives up a server that is silent for a minute.
const STUCK: Duration = Duration::from_secs(90);
/// How long one may take to stop.
const LEAVING: Duration = Duration::from_secs(5);

/// Encode into `part`. `news` is told of every further percent.
pub fn write(mut job: Job, part: &Path, order: &Order, mut news: impl FnMut()) -> Result<(), String> {
    yield_to_the_film();
    if encode(&job, part, order, &mut news)? == Sound::Over {
        for (_, value) in job.now.iter_mut().filter(|(name, _)| *name == "aid") {
            *value = "no".into();
        }
        job.files.retain(|(name, _)| *name != "aid");
        // The first encoder may still hold its file, which goes without a name.
        std::fs::remove_file(part).map_err(|e| e.to_string())?;
        std::fs::File::create_new(part).map_err(|e| e.to_string())?;
        if encode(&job, part, order, &mut news)? == Sound::Over {
            return Err("nothing more comes from the film".into());
        }
    }
    Ok(())
}

/// What came of the sound of a clip.
#[derive(PartialEq)]
enum Sound {
    Written,
    /// It ends before the clip begins. mpv's encoder would wait for it.
    Over,
}

fn encode(job: &Job, part: &Path, order: &Order, news: &mut impl FnMut()) -> Result<Sound, String> {
    let mpv = Mpv::new(&options(job, part)?).map_err(|e| e.message)?;
    let (why, broken) = match run(&mpv, job, order, news) {
        // The end of the file is written when the core goes.
        Ok(Some(end)) => {
            drop(mpv);
            end
        }
        // Nobody waits for one that is given up, stuck or broken.
        Ok(None) => {
            stop(mpv);
            return Ok(Sound::Over);
        }
        Err(e) => {
            stop(mpv);
            return Err(e);
        }
    };
    let length = job.ends[1] - job.ends[0];
    match playing_time(part) {
        // A server that goes away looks like the end of the film. A film may
        // have few pictures or little sound too, so a short clip alone says
        // nothing.
        Ok(Some(shortest)) if broken && shortest < length - slack(length) => Err("the server broke off".into()),
        // What fits on a full disk may still be a whole film.
        Ok(Some(_)) if why.as_deref().is_some_and(full) => Err(why.unwrap_or_default()),
        Ok(Some(_)) => Ok(Sound::Written),
        Ok(None) => Err(why.unwrap_or("the encoder wrote no picture".into())),
        Err(e) => Err(e.to_string()),
    }
}

/// Whether nothing more could be written.
fn full(why: &str) -> bool {
    ["No space left on device", "Disk quota exceeded"]
        .iter()
        .any(|said| why.contains(said))
}

/// What mpv complained of first, and whether a server went away.
type End = (Option<String>, bool);

/// See the film through the encoder. None when it waits for sound that is over.
/// How much may be missing at the end of a clip this long. The last picture and
/// the last sound of a film seldom end together.
fn slack(length: f64) -> f64 {
    (length / 2.0).min(1.0)
}

/// How far a film from the network was read.
#[derive(Default)]
struct Reading {
    /// The latest moment any of its tracks was read to. A track that ends
    /// before the others holds back what mpv calls the time of its cache.
    time: Option<f64>,
    /// Whether there was more to read than the index a film may end with.
    left: bool,
}

impl Reading {
    /// mpv forgets all of it at the end of the film.
    fn look(&mut self, mpv: &Mpv) {
        let number = |name: &str| mpv.property(name).and_then(|n| n.parse::<f64>().ok());
        if let Some((at, size)) = number("stream-pos").zip(number("file-size")) {
            self.left = size - at > (size / 50.0).max(65536.0);
        }
        let state = mpv.property("demuxer-cache-state");
        let time = state.as_deref().and_then(latest);
        self.time = time.into_iter().chain(self.time).reduce(f64::max);
    }
}

/// The latest time in the state of mpv's cache.
fn latest(state: &str) -> Option<f64> {
    let state: serde_json::Value = serde_json::from_str(state).ok()?;
    let tracks = state["ts-per-stream"].as_array().into_iter().flatten();
    let ends = tracks.map(|track| &track["cache-end"]);
    // Before 0.39 mpv has no times for each track.
    let ends = ends.chain([&state["debug-ts-last"], &state["cache-end"]]);
    ends.filter_map(serde_json::Value::as_f64).reduce(f64::max)
}

fn run(mpv: &Mpv, job: &Job, order: &Order, news: &mut impl FnMut()) -> Result<Option<End>, String> {
    let failed = |e: crate::mpv::Error| e.message;
    let length = job.ends[1] - job.ends[0];
    let far = crate::opening::network(&job.source);
    for h in &job.headers {
        mpv.command(&["change-list", "http-header-fields", "append", h])
            .map_err(failed)?;
    }
    for sound in &job.rules.sound {
        mpv.command(&["change-list", "audio-files", "append", sound])
            .map_err(failed)?;
    }
    let extras = &job.rules.extras;
    let mut door = Door::new(job.rules.clone());
    mpv.hook_opening().map_err(failed)?;
    mpv.hook_closing().map_err(failed)?;
    mpv.command(&["loadfile", &job.source]).map_err(failed)?;
    let mut why: Option<String> = None;
    let mut broken = false;
    let mut reading = Reading::default();
    // When it last came further, once the film is open.
    let mut moved: Option<(Instant, [Option<String>; 2])> = None;
    loop {
        order.wanted()?;
        match door.wait(mpv, 0.1, |_| ())? {
            Event::FileLoaded => {
                moved = Some((Instant::now(), [None, None]));
                // What a caller names on the network comes after the film.
                for extra in extras.iter().filter(|e| crate::opening::network(&e.path)) {
                    let args: Vec<&str> = extra.add.iter().map(String::as_str).collect();
                    let _ = mpv.command(&args);
                }
                for (name, value) in job.now.iter().filter(|(name, _)| TRACKS.contains(name)) {
                    let file = job.files.iter().find(|(track, _)| track == name);
                    let own = file.map(|(_, file)| track_of(mpv, name, file));
                    let missing = || "a track of the film is missing".to_owned();
                    let value = &own.unwrap_or_else(|| Some(value.clone())).ok_or_else(missing)?;
                    mpv.command(&["set", name, value]).map_err(failed)?;
                    if value != "no" && mpv.property(name).as_ref() != Some(value) {
                        return Err(missing());
                    }
                }
                mpv.command(&["set", "pause", "no"]).map_err(failed)?;
            }
            Event::Log { prefix, level, text } if matches!(level.as_str(), "error" | "fatal") => {
                broken |= far && READERS.contains(&prefix.as_str());
                let text = text.trim_end().trim_end_matches('.');
                // A full disk matters more than what went wrong before.
                if why.is_none() || full(text) {
                    why = Some(text.to_owned());
                }
            }
            Event::Closing(id) => {
                // The rest of the film may have come since the last look.
                if far {
                    reading.look(mpv);
                }
                mpv.continue_hook(id);
                continue;
            }
            Event::EndFile(EndReason::Eof, _) => {
                let short = reading.time.is_none_or(|time| time < job.ends[1] - slack(length));
                return Ok(Some((why, short && (broken || far && reading.left))));
            }
            Event::EndFile(EndReason::Redirect, _) => {}
            Event::EndFile(EndReason::Error(e) | EndReason::NotOpened(e), _) => return Err(why.unwrap_or(e)),
            Event::EndFile(..) | Event::Shutdown => return Err(why.unwrap_or("mpv stopped".into())),
            _ => {}
        }
        let now = ["time-pos", "demuxer-cache-time"].map(|name| mpv.property(name));
        if far {
            reading.look(mpv);
        }
        let at = now[0].as_ref().and_then(|t| t.parse::<f64>().ok());
        if let Some((since, last)) = &mut moved {
            if *last != now {
                (*since, *last) = (Instant::now(), now);
            } else if !broken && silent(mpv, job, far).is_some_and(|after| since.elapsed() > after) {
                return Ok(None);
            } else if since.elapsed() > STUCK {
                return Err(why.unwrap_or("nothing more comes from the film".into()));
            }
        }
        if let Some(at) = at {
            let percent = (at - job.ends[0]) / length * 100.0;
            if order.progress(percent.clamp(0.0, 99.0) as u32) {
                news();
            }
        }
    }
}

/// Who tells of a server in mpv's log.
const READERS: [&str; 5] = ["curl", "ffmpeg", "ffmpeg/demuxer", "lavf", "stream"];

/// Whether an encoder waits for sound that the film no longer has: its reader
/// is done and holds none. Gives how long that has to last. mpv tells nothing
/// about the reader of a sound file beside the film, so a slow disk gets more.
fn silent(mpv: &Mpv, job: &Job, far: bool) -> Option<Duration> {
    let beside = job.files.iter().find(|(name, _)| *name == "aid");
    let after = match beside {
        Some((_, [file, _])) if crate::opening::network(file) => return None,
        Some(_) => LEAVING,
        None => Duration::from_secs(1),
    };
    let wanted = mpv.property("aid").is_some_and(|id| id != "no");
    if !wanted || mpv.property("audio-params").is_some() || mpv.property("time-pos").is_none() {
        return None;
    }
    let state = mpv.property("demuxer-cache-state").unwrap_or_default();
    let has = |what: &str| state.contains(what);
    let done = has("\"eof\":true") || !far && has("\"idle\":true");
    (done && !has("\"type\":\"audio\"")).then_some(after)
}

/// End a core that is stuck. One that waits for a server lets go of its file.
/// One whose encoder never ends has threads that would hold whoever waits for
/// them, and writes no more.
fn stop(mpv: Mpv) {
    let asked = Instant::now();
    let _ = mpv.command_async(0, &["quit"]);
    while asked.elapsed() < LEAVING {
        match mpv.wait_event(0.1) {
            Event::Shutdown => return,
            Event::Closing(id) => mpv.continue_hook(id),
            _ => {}
        }
    }
    std::mem::forget(mpv);
}

const TRACKS: [&str; 3] = ["aid", "sid", "secondary-sid"];

/// The number of the track at this place in this file.
fn track_of(mpv: &Mpv, slot: &str, [file, place]: &[String; 2]) -> Option<String> {
    let kind = if slot == "aid" { "audio" } else { "sub" };
    let count = mpv.property("track-list/count")?.parse::<usize>().ok()?;
    let read = |i: usize, key: &str| mpv.property(&format!("track-list/{i}/{key}"));
    let is_it = |i: &usize| {
        let wanted = [("type", kind), ("external-filename", file), ("ff-index", place)];
        wanted
            .iter()
            .all(|(key, value)| read(*i, key).unwrap_or_default() == **value)
    };
    read((0..count).find(is_it)?, "id")
}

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
    // yt-dlp for what it found alone.
    if !job.rules.again.as_ref().is_some_and(|again| again.page) {
        options.push(("ytdl".into(), "no".into()));
    }
    // The last moment is the one before the end, however times were rounded,
    // and the first one is the start.
    let (start, end, frame) = ((job.ends[0] - 0.005).max(0.0), job.ends[1] - 0.005, job.frame);
    // An encoder has no clock to play sound late or early by.
    let sound = format!("asetpts=PTS+{:.6}/TB,atrim=end={end:.6}", job.delay);
    let early = job.early.max(job.delay + f64::from(u8::from(job.delay > 0.0)));
    // mpv gives the last picture no length, and players leave out one without.
    // A copy after it is the one left out. It comes with the time of the next
    // picture, which may be a slide much later, and goes where the clip ends. At
    // the end of the film it comes with the time of the picture before it.
    let whole = job.ends[1];
    let last = format!(
        "trim=end={end:.6},tpad=stop=1:stop_mode=clone,\
         setpts='if(lte(PTS,PREV_OUTPTS),max(PREV_OUTPTS+{frame:.6}/TB,{whole:.6}/TB),min(PTS,{whole:.6}/TB))'"
    );
    // The encoder takes even sizes only.
    let shape = "crop=trunc(iw/2)*2:trunc(ih/2)*2:0:0";
    let (encoder, quality) = encoder()?;
    let depth = depth(encoder, job.deep());
    let more = [
        ("start", format!("{start:.6}")),
        ("hr-seek-demuxer-offset", format!("{early:.3}")),
        ("end", format!("{:.6}", end + frame)),
        ("length", "none".into()),
        ("vf", format!("lavfi=[{last},{shape},format={depth}]")),
        ("af", format!("lavfi=[{sound}]")),
        ("audio-delay", "0".into()),
        ("o", part),
        ("of", "mp4".into()),
        ("ofopts", "movflags=+faststart".into()),
        ("ovc", encoder.into()),
        ("ovcopts", [quality, &tags(&job.colours)].concat()),
        ("oac", "aac".into()),
        ("oacopts", format!("b={}", bits(job.sound))),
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
        // Which captions the clip has says the choice of tracks alone.
        ("sub-visibility", "yes".into()),
        ("secondary-sub-visibility", "yes".into()),
    ];
    let own = |(name, value): (&str, String)| (name.to_owned(), value);
    options.extend(more.into_iter().map(own));
    options.extend(job.now.iter().cloned().map(own));
    Ok(options)
}

/// Bits a second for sound. FFmpeg's encoder never comes to an end with more
/// of them than a quiet channel can use.
fn bits((channels, rate): (u32, u32)) -> u32 {
    let rate = if rate == 0 { 48_000 } else { rate };
    channels.max(1).saturating_mul(rate.saturating_mul(2).min(96_000))
}

/// How the encoder is given its pictures. OpenH264 knows eight bits alone.
fn depth(encoder: &str, deep: bool) -> &'static str {
    match deep && encoder == "libx264" {
        true => "yuv420p10",
        false => "yuv420p",
    }
}

/// What tells a player how to show the colours. mpv writes the rest itself.
fn tags([primaries, gamma]: &[String; 2]) -> String {
    let primaries = match primaries.as_str() {
        "bt.709" => "bt709",
        "bt.2020" => "bt2020",
        "bt.601-525" => "smpte170m",
        "bt.601-625" => "bt470bg",
        "dci-p3" => "smpte431",
        "display-p3" => "smpte432",
        _ => "",
    };
    let gamma = match gamma.as_str() {
        "bt.1886" => "bt709",
        "srgb" => "iec61966-2-1",
        "pq" => "smpte2084",
        "hlg" => "arib-std-b67",
        _ => "",
    };
    [("color_primaries", primaries), ("color_trc", gamma)]
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(name, value)| format!(",{name}={value}"))
        .collect()
}

/// H.264, which plays everywhere, in a quality that shows no loss.
fn encoder() -> Result<(&'static str, &'static str), String> {
    // To ask takes a core, and the answer stays the same.
    static FOUND: std::sync::OnceLock<(&str, &str)> = std::sync::OnceLock::new();
    if let Some(found) = FOUND.get() {
        return Ok(*found);
    }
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
    let found = found.ok_or("this FFmpeg has no H.264 encoder")?;
    Ok(*FOUND.get_or_init(|| found))
}

/// How many seconds the shortest track of an MP4 plays, by the index of the
/// file, which is written last. None for a file without one.
fn playing_time(file: &Path) -> std::io::Result<Option<f64>> {
    let mut file = std::fs::File::open(file)?;
    let length = file.metadata()?.len();
    let mut at = 0u64;
    let mut index = None;
    while at + 8 <= length {
        let mut head = [0u8; 16];
        file.seek(SeekFrom::Start(at))?;
        let read = 16.min(length - at) as usize;
        file.read_exact(&mut head[..read])?;
        let short = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
        let (size, own) = match short {
            0 => (length - at, 8),
            1 if read == 16 => (u64::from_be_bytes(head[8..].try_into().expect("eight bytes")), 16),
            size => (u64::from(size), 8),
        };
        if size < own || size > length - at {
            return Ok(None);
        }
        if &head[4..8] == b"moov" {
            let mut body = Vec::new();
            file.seek(SeekFrom::Start(at + own))?;
            (&mut file).take(size - own).read_to_end(&mut body)?;
            index = Some(body);
        }
        at += size;
    }
    Ok(index.and_then(|index| {
        let header = boxes(&index).find(|(name, _)| name == b"mvhd")?.1;
        // Version 1 has longer times.
        let long = header.first() == Some(&1);
        let scale = number(header, if long { 20 } else { 12 }, false)?;
        let track = |(_, track)| {
            let (_, header) = boxes(track).find(|(name, _)| name == b"tkhd")?;
            let long = header.first() == Some(&1);
            number(header, if long { 28 } else { 20 }, long)
        };
        let shortest = boxes(&index)
            .filter(|(name, _)| name == b"trak")
            .filter_map(track)
            .min()?;
        Some(shortest as f64 / scale.max(1) as f64)
    }))
}

/// The boxes in a box, by name.
fn boxes(mut body: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        // One of no size goes on to the end, and a long one says so behind its name.
        let (size, head) = match number(body, 0, false)? {
            0 => (body.len(), 8),
            1 => (usize::try_from(number(body, 8, true)?).ok()?, 16),
            size => (size as usize, 8),
        };
        let one = body.get(..size).filter(|one| one.len() >= head)?;
        body = &body[size..];
        Some((&one[4..8], &one[head..]))
    })
}

/// A number of four bytes, or of eight.
fn number(body: &[u8], at: usize, long: bool) -> Option<u64> {
    let bytes = body.get(at..at + if long { 8 } else { 4 })?;
    Some(bytes.iter().fold(0, |sum, byte| sum << 8 | u64::from(*byte)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(ends: Ends) -> Clip {
        let before = Before {
            paused: false,
            time: 0.0,
            at: 0.0,
            moved: false,
            captions: Default::default(),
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
    fn boxes_of_every_size_are_read() {
        let long = [&[0, 0, 0, 1][..], b"long", &[0, 0, 0, 0, 0, 0, 0, 18], b"ab"].concat();
        let all = [&[0, 0, 0, 9][..], b"tinyx", &long, &[0, 0, 0, 0], b"lastrest"].concat();
        let found: Vec<_> = boxes(&all).collect();
        assert_eq!(found, [(&b"tiny"[..], &b"x"[..]), (b"long", b"ab"), (b"last", b"rest")]);
        assert_eq!(boxes(&[0, 0, 0, 1, 0, 0, 0, 0]).count(), 0);
    }

    #[test]
    fn what_an_encoder_cannot_take_it_is_not_given() {
        assert_eq!(depth("libx264", true), "yuv420p10");
        assert_eq!(
            (depth("libopenh264", true), depth("libx264", false)),
            ("yuv420p", "yuv420p")
        );
        assert_eq!((bits((2, 0)), bits((0, 8000))), (192_000, 16_000));
        assert!(bits((u32::MAX, u32::MAX)) > 0);
    }

    #[test]
    fn the_track_read_furthest_says_how_far_the_film_was_read() {
        let state = r#"{"cache-end":55.0,"debug-ts-last":55.0,"ts-per-stream":[
            {"type":"video","cache-end":99.9},{"type":"audio","cache-end":55.0}]}"#;
        assert_eq!(latest(state), Some(99.9));
        assert_eq!(latest(r#"{"cache-end":14.9,"eof":false}"#), Some(14.9));
        assert_eq!(latest(r#"{"ts-per-stream":[]}"#), None);
        assert_eq!([slack(20.0), slack(1.0)], [1.0, 0.5]);
    }

    #[test]
    fn a_file_without_its_index_is_not_whole() {
        let file = std::env::temp_dir().join(format!("kinetty-whole-{}.mp4", std::process::id()));
        let part = |name: &[u8; 4], body: &[u8]| {
            let size = (8 + body.len() as u32).to_be_bytes();
            [&size[..], name, body].concat()
        };
        let header = |name: &[u8; 4], version: u32, numbers: &[u32]| {
            let numbers = numbers.iter().flat_map(|n| n.to_be_bytes());
            let body = [
                &(version << 24).to_be_bytes()[..],
                &numbers.collect::<Vec<_>>(),
                &[0; 60],
            ]
            .concat();
            part(name, &body)
        };
        let track = |version, numbers: &[u32]| part(b"trak", &header(b"tkhd", version, numbers));
        // The film has the length of its longest track.
        let film = header(b"mvhd", 0, &[1, 2, 600, 3000]);
        let short = part(
            b"moov",
            &[film, track(0, &[1, 2, 1, 0, 3000]), track(0, &[1, 2, 2, 0, 1500])].concat(),
        );
        let film = header(b"mvhd", 1, &[0, 1, 0, 2, 1000, 0, 4000]);
        let long = part(b"moov", &[film, track(1, &[0, 1, 0, 2, 1, 0, 0, 4000])].concat());
        // The same with its size behind its name.
        let far = [
            &[0, 0, 0, 1][..],
            b"moov",
            &(short.len() as u64 + 8).to_be_bytes(),
            &short[8..],
        ]
        .concat();
        let (start, film) = (part(b"ftyp", &[7; 4]), part(b"mdat", &[7; 9]));
        for (parts, time) in [
            ([&start[..], &short, &film], Some(2.5)),
            ([&start[..], &long, &film], Some(4.0)),
            ([&start[..], &far, &film], Some(2.5)),
            ([&start[..], &film, &[]], None),
            ([&start[..], &short, &film[..12]], None),
            ([&[], &[], &[]], None),
        ] {
            std::fs::write(&file, parts.concat()).unwrap();
            assert_eq!(playing_time(&file).unwrap(), time);
        }
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn a_late_picture_of_an_end_replaces_only_older_ones() {
        let (small, large) = ((4, 2), (8, 4));
        let mut pictures = Pictures::default();
        assert!(!pictures.take(0, 1.0, small, vec![0]), "nothing was asked for");
        pictures.asked[0] = Some((3.0, small));
        assert!(pictures.take(0, 1.0, small, vec![1]) && pictures.take(0, 3.0, small, vec![3]));
        assert!(!pictures.take(0, 2.0, small, vec![2]));
        pictures.asked[0] = Some((3.0, large));
        assert!(
            !pictures.take(0, 3.0, small, vec![4]),
            "the window has another size now"
        );
        assert_eq!((pictures.ends[0].as_deref(), pictures.news[0]), (Some(&[3][..]), 2));
        assert!(pictures.take(0, 3.0, large, vec![5]));
    }

    #[test]
    fn made_up_indexes_give_a_length_or_none() {
        let sized = |name: &[u8], body: &[u8]| [&(body.len() as u32 + 8).to_be_bytes(), name, body].concat();
        let mut times = [0; 24];
        times[14..16].copy_from_slice(&1000u16.to_be_bytes());
        times[22..24].copy_from_slice(&2500u16.to_be_bytes());
        let track = sized(b"trak", &sized(b"tkhd", &times));
        let index = sized(b"moov", &[sized(b"mvhd", &times), track].concat());
        let film = [sized(b"ftyp", b"isom"), sized(b"mdat", &[0; 9]), index].concat();
        let file = std::env::temp_dir().join(format!("kinetty-index-{}.mp4", std::process::id()));
        let words: [&[u8]; 6] = [&[0; 4], &[0, 0, 0, 1], &[0xff; 8], b"moov", b"trak", &[1]];
        crate::fuzz::grown(1500, &[&film], &words, |bytes, _| {
            std::fs::write(&file, bytes).unwrap();
            let length = playing_time(&file).unwrap();
            assert!(length.is_none_or(|s| s.is_finite() && s >= 0.0), "{length:?}");
            if bytes == film {
                assert_eq!(length, Some(2.5));
            }
        });
        std::fs::remove_file(file).unwrap();
    }
}
