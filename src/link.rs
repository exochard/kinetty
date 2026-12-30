//! How much picture the way to the terminal carries.
//!
//! Pictures sent inline share one stream with the text. Over ssh that stream
//! has room for a megabyte or two before a write waits, so write times say
//! little, and a picture can be a second old when it is seen. Each picture
//! therefore goes out between two graphics queries with numbers of their own.
//! The time between the two answers is what the picture itself took, whatever
//! the distance, and a query without its answer is a picture on its way.
//!
//! From that follow the size of the next picture and whether it may go at all.
//!
//! None of this is for a terminal on the same machine. There the bytes cost
//! little and unpacking a PNG costs the terminal more, so pictures go whole.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The ids of the queries start here, even before a picture and odd after it.
/// No picture has one of these.
const MARKS: u32 = 3_000_000;

/// The share of the time between two pictures that one may take. The rest is
/// for text, for uneven links and for emptying what has queued up.
const SHARE: f64 = 0.7;
/// Above this share the size goes down.
const FULL: f64 = 0.9;
/// The same for encoding, which has a thread to itself but not a processor.
const EFFORT: f64 = 0.6;
/// Seconds a picture nothing follows, like a paused one, may take. Keys wait
/// behind it.
const STILL: f64 = 0.5;
/// Smaller than this, fewer pictures are better than smaller ones.
const SMALLEST: f64 = 320.0 * 180.0;
/// How long the link must have had room before the size goes up. Twice as long
/// each time a larger size did not last.
const PATIENCE: Duration = Duration::from_millis(1500);
const LONGEST: Duration = Duration::from_secs(60);
const LASTING: Duration = Duration::from_secs(8);
/// Bytes for a pixel to count on at least. A black scene can end with the next
/// picture, and that one should not be far too large.
const LIGHTEST: f64 = 0.5;
/// The first picture, before anything is known about the link.
const FIRST: f64 = 640.0 * 360.0;

/// The measurement looks back this far, and further while it has less than so
/// many seconds of sending to go by. So long the very first picture has to be on
/// its way before it counts, too.
const WINDOW: Duration = Duration::from_millis(1500);
const EVIDENCE: f64 = 0.1;
/// Measured pictures to keep, enough for the window at 60 a second.
const MEMORY: usize = 96;
/// A terminal may read and answer several commands at once, so two answers
/// can come closer together than what lay between them took.
const GRAIN: f64 = 0.003;
/// Those of a larger picture that come at the same moment may have waited for
/// each other: a link that delivers in bursts tells nothing about its speed then.
const TOGETHER: f64 = 0.001;
/// Answers come unevenly by about this much, so a shorter time says little
/// about a link. With few bytes a longer one says nothing either.
const JITTER: f64 = 0.01;
const FEW: f64 = 64e3;
const UNEVEN: f64 = 0.04;

/// Without any answer for this long, a picture nobody began to read no longer
/// holds up the next.
const LOST: Duration = Duration::from_secs(3);
/// The same for one it began to read, which a slow link may still be bringing.
const HALTED: Duration = Duration::from_secs(9);
/// Gaps between pictures to tell the pace from.
const GAPS: usize = 7;
const TRIPS: usize = 8;

/// How to send a picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plan {
    /// Its sides, as a share of those it is shown at.
    pub scale: f64,
    /// Compressed. Uncompressed costs no time where the link has the room.
    pub png: bool,
}

impl Plan {
    pub const WHOLE: Plan = Plan { scale: 1.0, png: false };
}

struct Flight {
    mark: u32,
    sent: Instant,
    bytes: f64,
    /// When the terminal began to read it.
    began: Option<Instant>,
    /// It took too long to begin, and holds up nothing any more.
    late: bool,
}

/// A picture that arrived.
#[derive(Clone, Copy)]
struct Carried {
    at: Instant,
    bytes: f64,
    time: f64,
}

pub struct Link {
    /// The terminal is on another machine and reads PNG.
    measured: bool,
    last_frame: Option<Instant>,
    /// Seconds between the last pictures of the film.
    gaps: VecDeque<f64>,
    /// Pictures on their way, oldest first.
    flights: VecDeque<Flight>,
    next: u32,
    carried: VecDeque<Carried>,
    /// Seconds the last picture was on its way.
    carrying: Option<f64>,
    /// The way there and back, in seconds.
    trips: VecDeque<f64>,
    heard: Option<Instant>,
    /// This terminal never answers, so there is nothing to wait for.
    mute: bool,
    /// Bytes sent for one pixel of a PNG, and seconds to encode it.
    density: f64,
    effort: f64,
    /// Seconds the last picture took to encode.
    encoding: f64,
    step: i32,
    room_since: Option<Instant>,
    patience: Duration,
    grown: Option<Instant>,
    /// Whether the last plan was a PNG. Previews follow it.
    pub png: bool,
    last: Plan,
}

impl Default for Link {
    fn default() -> Self {
        Link::new(false)
    }
}

impl Link {
    pub fn new(measured: bool) -> Self {
        Link {
            measured,
            last_frame: None,
            gaps: VecDeque::new(),
            flights: VecDeque::new(),
            next: 0,
            carried: VecDeque::new(),
            carrying: None,
            trips: VecDeque::new(),
            heard: None,
            mute: false,
            density: 2.0,
            effort: 1e-8,
            encoding: 0.0,
            step: 0,
            room_since: None,
            patience: PATIENCE,
            grown: None,
            png: false,
            last: Plan::WHOLE,
        }
    }

    /// Bytes a second, once known. A picture that is on its way for longer
    /// than it should be counts already.
    pub fn rate(&self, now: Instant) -> Option<f64> {
        let known = self.over(None);
        let running = self.flights.iter().find(|f| !f.late).and_then(|f| {
            // Nothing before it is left, so it began a trip after it was sent.
            let due = || Some(f.sent + Duration::from_secs_f64(self.shortest_trip()?)).max(self.heard);
            let began = f.began.or_else(due)?;
            let time = now.checked_duration_since(began)?.as_secs_f64();
            (time > JITTER).then_some(Carried {
                at: now,
                bytes: f.bytes,
                time,
            })
        });
        match (known, running) {
            (Some(known), Some(r)) => self.over(Some(r)).map(|rate| rate.min(known)),
            (None, Some(r)) if r.time >= EVIDENCE => self.over(Some(r)),
            _ => known,
        }
    }

    /// All bytes of the last pictures over all their time. One of them alone
    /// says little where bytes arrive in bursts.
    fn over(&self, running: Option<Carried>) -> Option<f64> {
        let newest = running.as_ref().or(self.carried.back())?.at;
        let (mut bytes, mut time) = (0.0, 0.0);
        for c in running.iter().chain(self.carried.iter().rev()) {
            if newest.saturating_duration_since(c.at) > WINDOW && time >= EVIDENCE {
                break;
            }
            bytes += c.bytes;
            time += c.time;
        }
        Some(bytes / time)
    }

    /// A picture arrived.
    fn learn(&mut self, now: Instant, bytes: f64, time: f64) {
        self.carrying = Some(time);
        let floor = if bytes >= FEW && time < TOGETHER { JITTER } else { GRAIN };
        if time < if bytes < FEW { UNEVEN } else { JITTER } {
            let least = bytes / time.max(floor);
            if self.over(None).is_some_and(|rate| least <= rate) {
                return;
            }
        }
        let time = time.max(floor);
        keep(&mut self.carried, MEMORY, Carried { at: now, bytes, time });
    }

    fn shortest_trip(&self) -> Option<f64> {
        self.trips.iter().copied().reduce(f64::min)
    }

    /// The way there and back, in seconds.
    pub fn trip(&self) -> f64 {
        self.shortest_trip().unwrap_or(0.0)
    }

    /// Whether a picture has arrived.
    pub fn arrived(&self) -> bool {
        self.carrying.is_some()
    }

    /// Seconds between two pictures of the film.
    fn pace(&self) -> f64 {
        let mut gaps: Vec<f64> = self.gaps.iter().copied().collect();
        gaps.sort_by(f64::total_cmp);
        gaps.get(gaps.len() / 2)
            .map_or(1.0 / 24.0, |gap| gap.clamp(0.004, STILL))
    }

    /// Without a new picture for this long, the film stands still.
    pub fn standing(&self) -> Duration {
        Duration::from_secs_f64((self.pace() * 1.5).max(0.25))
    }

    /// Whether nothing is on its way and the film has no further picture.
    pub fn stands(&self, now: Instant) -> bool {
        self.quiet()
            && self
                .last_frame
                .is_some_and(|t| now.saturating_duration_since(t) > self.standing())
    }

    /// The film has a new picture.
    pub fn frame(&mut self, now: Instant) {
        if let Some(gap) = self.last_frame.replace(now).map(|t| (now - t).as_secs_f64())
            // Longer ones are pauses.
            && gap < 0.6
        {
            keep(&mut self.gaps, GAPS, gap);
        }
    }

    /// How to send a picture `width` by `height`, one of a moving film or one
    /// that nothing follows. Whether that is another way than before.
    pub fn plan(&mut self, width: u32, height: u32, moving: bool, now: Instant) -> (Plan, bool) {
        let plan = self.choose(width, height, moving, now);
        self.png = plan.png;
        (plan, std::mem::replace(&mut self.last, plan) != plan)
    }

    /// What the last plan was made of.
    pub fn reasons(&self, now: Instant) -> String {
        format!(
            "picture at {:.2} {}, link {:.1} MB/s {:.0} ms, {:.1} B and {:.0} ns a pixel",
            self.last.scale,
            if self.last.png { "PNG" } else { "RGB" },
            self.rate(now).unwrap_or(0.0) / 1e6,
            self.trip() * 1e3,
            self.density,
            self.effort * 1e9,
        )
    }

    fn choose(&mut self, width: u32, height: u32, moving: bool, now: Instant) -> Plan {
        if !self.measured {
            return Plan::WHOLE;
        }
        let pixels = f64::from(width) * f64::from(height);
        let pace = self.pace();
        let Some(rate) = self.rate(now) else {
            self.step = step_for(pixels, FIRST);
            return self.sized(self.step);
        };
        let share = if self.last == Plan::WHOLE { FULL } else { SHARE };
        if pixels * 4.0 <= rate * pace * share {
            self.step = 0;
            return Plan::WHOLE;
        }
        if !moving {
            let room = (rate * STILL / self.density).min(STILL / self.effort);
            return self.sized(step_for(pixels, room));
        }
        let room = |share: f64| (rate * pace * share / self.density).min(pace * EFFORT / self.effort);
        let sent = pixels * scale(self.step).powi(2);
        let fits = step_for(pixels, room(SHARE));
        if sent > room(FULL) && fits > self.step {
            self.step = fits;
            self.room_since = None;
            let brief = self.grown.take().is_some_and(|t| now - t < LASTING);
            self.patience = if brief {
                (self.patience * 2).min(LONGEST)
            } else {
                PATIENCE
            };
        } else if fits >= self.step {
            self.room_since = None;
        } else if self.carried.len() < TRIPS {
            self.step = fits;
        } else if now - *self.room_since.get_or_insert(now) >= self.patience {
            self.step = fits;
            self.room_since = None;
            self.grown = Some(now);
        }
        self.sized(self.step)
    }

    fn sized(&self, step: i32) -> Plan {
        Plan {
            scale: scale(step),
            png: true,
        }
    }

    /// Whether another picture may go: enough of them to fill the distance,
    /// and one more. Neither may hold more bytes than the link takes meanwhile,
    /// or keys would wait behind them: small pictures of a dark scene say
    /// nothing about how many large ones there is room for.
    pub fn free(&mut self, now: Instant) -> bool {
        let heard = self.heard.max(self.flights.back().map(|f| f.sent));
        let silent = heard.map(|t| now.saturating_duration_since(t)).unwrap_or_default();
        let begun = self.half_read();
        if silent > if begun { HALTED } else { LOST } {
            self.flights.iter_mut().for_each(|f| f.late = true);
            self.mute = self.heard.is_none();
        }
        if self.mute {
            return true;
        }
        // One picture of some size shows what the link carries.
        if self.carried.is_empty() && self.flights.iter().filter(|f| !f.late).any(|f| f.bytes >= FEW) {
            return false;
        }
        let each = self.pace().max(self.carrying.unwrap_or(0.0));
        let most = 1 + (self.trip() / each).ceil().clamp(1.0, 30.0) as usize;
        let rate = self.rate(now).unwrap_or(f64::INFINITY);
        let there = self.flights.iter().filter(|f| !f.late).map(|f| f.bytes);
        there.clone().count() < most && there.sum::<f64>() < rate * (self.trip() + each)
    }

    /// Whether the terminal has begun to read a picture it has not answered for.
    pub fn half_read(&self) -> bool {
        self.flights.front().is_some_and(|f| f.began.is_some())
    }

    /// Whether every picture has arrived.
    pub fn quiet(&self) -> bool {
        self.flights.is_empty()
    }

    /// Nobody will hear the answers still to come.
    pub fn forget(&mut self) {
        self.flights.clear();
    }

    /// When the terminal last answered.
    pub fn heard(&self) -> Option<Instant> {
        self.heard
    }

    /// How long before its time a picture has to leave.
    pub fn lead(&self) -> Option<Duration> {
        let lead = self.encoding + self.carrying? + self.trip() / 2.0;
        Some(Duration::from_secs_f64(lead.clamp(0.0, 1.0)))
    }

    /// A picture leaves now, `bytes` long, its pixels encoded in some time.
    /// Returns the queries to put before and after it. Only one of the film
    /// says how large the next will be and how long that takes.
    pub fn send(
        &mut self,
        now: Instant,
        bytes: usize,
        encoded: Option<(u64, Duration)>,
        films: bool,
    ) -> Option<[u32; 2]> {
        if !self.measured {
            return None;
        }
        if films {
            self.encoding = 0.0;
        }
        if let Some((pixels, effort)) = encoded.filter(|(pixels, _)| films && *pixels > 0) {
            self.encoding = effort.as_secs_f64();
            let near = |old: f64, new: f64| old * 0.7 + new * 0.3;
            self.effort = near(self.effort, self.encoding / pixels as f64);
            self.density = near(self.density, bytes as f64 / pixels as f64).max(LIGHTEST);
        }
        let mark = MARKS + self.next;
        self.next = (self.next + 2) % MARKS;
        let flight = Flight {
            mark,
            sent: now,
            bytes: bytes as f64,
            began: None,
            late: false,
        };
        keep(&mut self.flights, MEMORY, flight);
        Some([mark, mark + 1])
    }

    /// The terminal has read everything up to this query. True when that was a
    /// picture.
    pub fn read(&mut self, id: u32, now: Instant) -> bool {
        let Some(at) = self.flights.iter().position(|f| f.mark == id & !1) else {
            return false;
        };
        let before = self.heard.replace(now);
        self.mute = false;
        let flight = &mut self.flights[at];
        if id == flight.mark {
            flight.began = Some(now);
            // Read at once after the one before it, a picture waited for that
            // one and says nothing about the distance.
            if before.is_none_or(|t| t < flight.sent || (now - t).as_secs_f64() > JITTER) {
                let trip = (now - flight.sent).as_secs_f64();
                keep(&mut self.trips, TRIPS, trip);
            }
            return false;
        }
        let (bytes, began) = (flight.bytes, flight.began);
        // What went before it has been read as well.
        self.flights.drain(..=at);
        if let Some(began) = began {
            self.learn(now, bytes, (now - began).as_secs_f64());
        }
        true
    }
}

fn keep<T>(list: &mut VecDeque<T>, most: usize, new: T) {
    if list.len() == most {
        list.pop_front();
    }
    list.push_back(new);
}

fn scale(step: i32) -> f64 {
    0.5f64.powf(f64::from(step) / 4.0)
}

/// The first step that sends at most `room` of these pixels. Two steps halve
/// them.
fn step_for(pixels: f64, room: f64) -> i32 {
    let room = room.max(SMALLEST);
    (0..).find(|s| pixels * scale(*s).powi(2) <= room).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: (u32, u32) = (1280, 720);

    /// A film played over a link that takes any amount at once and delivers it
    /// at its own speed, as ssh does.
    struct World {
        link: Link,
        clock: Instant,
        ms: u64,
        /// Bytes a second, and milliseconds there and back.
        rate: f64,
        trip: u64,
        /// Milliseconds between two deliveries.
        burst: u64,
        /// Bytes for one pixel as PNG.
        light: f64,
        waiting: Option<(Plan, u64)>,
        pipe: VecDeque<(f64, f64, u64, Plan, [u32; 2])>,
        answers: VecDeque<(u64, u32)>,
        /// When each picture arrived, how old it was, and how it was sent.
        seen: Vec<(u64, u64, Plan)>,
    }

    impl World {
        fn new(rate: f64, trip: u64) -> Self {
            World {
                link: Link::new(true),
                clock: Instant::now(),
                ms: 0,
                rate,
                trip,
                burst: 1,
                light: 1.8,
                waiting: None,
                pipe: VecDeque::new(),
                answers: VecDeque::new(),
                seen: Vec::new(),
            }
        }

        /// Play for so long at 24 pictures a second and return what arrived.
        fn play(&mut self, seconds: u64) -> Vec<(u64, u64, Plan)> {
            let from = self.seen.len();
            for _ in 0..seconds * 1000 {
                self.ms += 1;
                let now = self.clock + Duration::from_millis(self.ms);
                if self.ms * 24 / 1000 != (self.ms - 1) * 24 / 1000 {
                    self.link.frame(now);
                    self.waiting = Some((self.link.plan(WIDE.0, WIDE.1, true, now).0, self.ms));
                }
                if self.waiting.is_some() && self.link.free(now) {
                    let (plan, made) = self.waiting.take().unwrap();
                    let pixels = f64::from(WIDE.0 * WIDE.1) * plan.scale * plan.scale;
                    let bytes = pixels * if plan.png { self.light } else { 4.0 };
                    let encoded = plan
                        .png
                        .then(|| (pixels as u64, Duration::from_secs_f64(pixels * 1e-8)));
                    let marks = self.link.send(now, bytes as usize, encoded, true).unwrap();
                    self.pipe.push_back((bytes, bytes, made, plan, marks));
                }
                let mut left = if self.ms.is_multiple_of(self.burst) {
                    self.rate / 1000.0 * self.burst as f64
                } else {
                    0.0
                };
                while left > 0.0
                    && let Some((bytes, whole, made, plan, marks)) = self.pipe.front_mut()
                {
                    if bytes == whole {
                        self.answers.push_back((self.ms + self.trip, marks[0]));
                    }
                    let now = bytes.min(left);
                    *bytes -= now;
                    left -= now;
                    if *bytes > 0.0 {
                        break;
                    }
                    self.answers.push_back((self.ms + self.trip, marks[1]));
                    let arrived = self.ms + self.trip / 2;
                    self.seen.push((arrived, arrived - *made, *plan));
                    self.pipe.pop_front();
                }
                while self.answers.front().is_some_and(|a| a.0 <= self.ms) {
                    let (_, id) = self.answers.pop_front().unwrap();
                    self.link.read(id, now);
                }
            }
            self.seen[from..].to_vec()
        }
    }

    fn sizes(seen: &[(u64, u64, Plan)]) -> usize {
        1 + seen.windows(2).filter(|w| w[0].2.scale != w[1].2.scale).count()
    }

    #[test]
    fn every_picture_arrives_on_a_link_of_any_speed_and_distance() {
        for (mbytes, trip, least) in [
            (3.0, 2, 0.24),
            (3.0, 80, 0.24),
            (12.0, 2, 0.48),
            (12.0, 200, 0.48),
            (40.0, 20, 0.84),
            (110.0, 2, 1.0),
            (400.0, 0, 1.0),
        ] {
            let mut world = World::new(mbytes * 1e6, trip);
            let first = world.play(4);
            let then = world.play(10);
            let name = format!("{mbytes} MB/s, {trip} ms");
            assert!(first.len() > 85, "{name}: {} in the first four seconds", first.len());
            assert!(then.len() >= 238, "{name}: {} of 240", then.len());
            assert!(then.iter().all(|s| s.2.scale >= least), "{name}: {:?}", then[0].2);
            assert_eq!(sizes(&then), 1, "{name}: the size keeps changing");
            let old = then.iter().map(|s| s.1).max().unwrap();
            assert!(old <= trip / 2 + 60, "{name}: a picture came {old} ms late");
            // Compression only costs time where the link has the room. At
            // 110 MB/s either will do.
            if mbytes != 110.0 {
                assert_eq!(then[0].2.png, mbytes < 110.0, "{name}");
            }
        }
    }

    #[test]
    fn the_size_follows_a_link_that_changes() {
        let mut world = World::new(12e6, 30);
        world.play(5);
        let before = world.link.step;
        world.rate = 3e6;
        let drop = world.play(3);
        let late = drop.iter().map(|s| s.1).max().unwrap();
        assert!(late < 450, "{late} ms behind after the link slowed down");
        let slow = world.play(5);
        assert!(
            world.link.step > before && slow.len() >= 118 && sizes(&slow) == 1,
            "{slow:?}"
        );
        world.rate = 12e6;
        world.play(4);
        // Between two sizes the smaller one may stay.
        let back = |link: &Link| (before..=before + 1).contains(&link.step);
        assert!(back(&world.link), "left {before}, now {}", world.link.step);
        // A stall longer than any answer takes.
        world.rate = 0.0;
        world.play(5);
        world.rate = 12e6;
        let after = world.play(6);
        assert!(
            after.len() > 120 && back(&world.link),
            "{} {}",
            after.len(),
            world.link.step
        );
    }

    #[test]
    fn a_link_too_slow_for_the_smallest_picture_shows_fewer_of_them() {
        let mut world = World::new(0.8e6, 40);
        world.play(5);
        let seen = world.play(10);
        assert!((60..=90).contains(&seen.len()), "{}", seen.len());
        let old = seen.iter().map(|s| s.1).max().unwrap();
        assert!(old < 400, "{old} ms behind");
        // Paused, there is time for a sharper one.
        let now = world.clock + Duration::from_millis(world.ms);
        let still = world.link.plan(WIDE.0, WIDE.1, false, now).0;
        assert!(still.scale > seen[0].2.scale * 1.15, "{still:?} after {:?}", seen[0].2);
    }

    #[test]
    fn a_terminal_that_is_not_measured_gets_whole_pictures() {
        let mut link = Link::new(false);
        let now = Instant::now();
        for i in 0..100 {
            let now = now + Duration::from_millis(40 * i);
            link.frame(now);
            assert_eq!(link.plan(1280, 720, true, now).0, Plan::WHOLE);
            assert!(link.free(now));
            assert_eq!(link.send(now, 3_686_400, None, true), None);
        }
        assert!(link.quiet() && link.lead().is_none());
    }

    /// Play 200 pictures, the terminal reading each at a speed of its own.
    fn plans(rate: impl Fn(usize) -> f64) -> Vec<Plan> {
        let start = Instant::now();
        let mut link = Link::new(true);
        (0..200)
            .map(|i| {
                let now = start + Duration::from_micros(41_667 * i as u64);
                link.frame(now);
                let plan = link.plan(1280, 720, true, now).0;
                let pixels = 921_600.0 * plan.scale * plan.scale;
                let bytes = pixels * if plan.png { 1.8 } else { 4.0 };
                let encoded = plan.png.then(|| (pixels as u64, Duration::from_millis(3)));
                let [before, after] = link.send(now, bytes as usize, encoded, true).unwrap();
                link.read(before, now + Duration::from_millis(1));
                link.read(after, now + Duration::from_secs_f64(0.001 + bytes / rate(i)));
                plan
            })
            .collect()
    }

    #[test]
    fn one_picture_held_up_does_not_shrink_the_next() {
        let plans = plans(|i| if i % 10 == 9 { 12e6 } else { 60e6 });
        assert!(plans[20..].iter().all(|p| *p == plans[20]), "{plans:?}");
        assert!(plans[20].scale > 0.8, "{:?}", plans[20]);
    }

    #[test]
    fn a_link_at_the_edge_keeps_to_one_format() {
        // A plain picture takes its share of the time at 126 MB/s.
        let plans = plans(|i| if i % 24 < 12 { 120e6 } else { 133e6 });
        let changes = plans.windows(2).filter(|w| w[0].png != w[1].png).count();
        assert!(changes <= 1, "{changes} changes");
    }

    #[test]
    fn a_link_that_collapses_soon_has_pictures_that_fit_it() {
        for trip in [2, 80] {
            let mut world = World::new(110e6, trip);
            world.play(5);
            world.rate = 0.5e6;
            // The whole pictures on their way take seven seconds each.
            world.play(25);
            let then = world.play(10);
            let name = format!("{trip} ms");
            assert!(then.len() >= 40, "{name}: {} pictures in ten seconds", then.len());
            assert!(
                then.iter().all(|s| s.2.png && s.2.scale < 0.3),
                "{name}: {:?}",
                then[0].2
            );
            let old = then.iter().map(|s| s.1).max().unwrap();
            assert!(old <= trip / 2 + 700, "{name}: a picture came {old} ms late");
        }
    }

    #[test]
    fn the_first_picture_goes_alone() {
        let mut world = World::new(0.5e6, 20);
        let first = world.play(4);
        // It takes 830 ms, and the next is made for the link.
        let old: Vec<u64> = first.iter().map(|s| s.1).collect();
        assert!(old[0] < 900 && old[1..].iter().all(|ms| *ms < 500), "{old:?}");
    }

    #[test]
    fn a_black_opening_says_nothing_about_the_link() {
        for rate in [0.5e6, 3e6, 40e6] {
            let mut world = World::new(rate, 20);
            world.light = 0.003;
            let black = world.play(4);
            assert!(black.len() > 90 && black.iter().all(|s| s.2.png), "{:?}", black.last());
            world.light = 1.8;
            let first = world.play(4);
            assert!(first.iter().all(|s| s.2.png), "{rate}: sent whole");
            // The usual first size, and no smaller one for want of bytes.
            let fast = first.iter().skip(2).all(|s| s.2.scale >= 0.5);
            assert!(fast || rate < 40e6, "{rate}: {:?}", first[2].2);
            let old = first.iter().map(|s| s.1).max().unwrap();
            assert!(old < 1000, "{rate}: a picture came {old} ms late");
            // Nor does one in the middle change what is known.
            world.play(4);
            let before = world.link.rate(world.clock + Duration::from_millis(world.ms)).unwrap();
            world.light = 0.003;
            world.play(10);
            let after = world.link.rate(world.clock + Duration::from_millis(world.ms)).unwrap();
            assert!((0.7..1.4).contains(&(after / before)), "{rate}: {before} then {after}");
        }
    }

    #[test]
    fn a_link_that_delivers_in_bursts_keeps_its_size() {
        for (rate, burst) in [(3e6, 20), (3e6, 100), (12e6, 100), (40e6, 50)] {
            let mut world = World::new(rate, 20);
            world.burst = burst;
            world.play(6);
            let seen = world.play(20);
            let name = format!("{rate} every {burst} ms");
            assert!(seen.iter().all(|s| s.2.png), "{name}: sent whole");
            assert!(sizes(&seen) <= 5, "{name}: {} sizes", sizes(&seen));
            assert!(seen.len() > 350, "{name}: {}", seen.len());
        }
    }

    #[test]
    fn a_terminal_that_never_answers_gets_its_pictures() {
        let start = Instant::now();
        let mut link = Link::new(true);
        let mut sent = 0;
        for i in 0..240 {
            let now = start + Duration::from_millis(42 * i);
            link.frame(now);
            if link.free(now) {
                link.send(now, 400_000, None, true);
                sent += 1;
            }
        }
        assert!(sent > 160, "{sent} of 240");
        assert!(link.flights.len() <= MEMORY);
    }

    #[test]
    fn a_hiccup_in_the_dark_says_nothing_either() {
        let start = Instant::now();
        let at = |us: u64| start + Duration::from_micros(us);
        let mut link = Link::new(true);
        for i in 0..200 {
            // Two seconds of bright pictures at 40 MB/s, then black ones.
            let (bytes, time) = if i < 48 { (800_000, 20_000) } else { (2_000, 100) };
            let time = if i % 10 == 9 { time + 12_000 } else { time };
            let now = 41_667 * i;
            let [before, after] = link.send(at(now), bytes, None, true).unwrap();
            link.read(before, at(now + 100));
            link.read(after, at(now + 100 + time));
        }
        let rate = link.rate(at(200 * 41_667)).unwrap() / 1e6;
        assert!(rate > 28.0, "{rate}");
    }

    #[test]
    fn a_slow_and_distant_link_has_no_queue_before_it() {
        let mut world = World::new(0.5e6, 500);
        world.play(6);
        let seen = world.play(10);
        // A picture takes 200 ms.
        let old = seen.iter().map(|s| s.1).max().unwrap();
        assert!(old < 250 + 700, "{old} ms behind");
        assert!(seen.len() >= 40, "{}", seen.len());
    }

    #[test]
    fn the_picture_after_a_black_scene_is_not_far_too_large() {
        let mut world = World::new(3e6, 20);
        world.play(5);
        world.light = 0.003;
        world.play(8);
        world.light = 1.8;
        let first = world.play(1);
        let old = first.iter().map(|s| s.1).max().unwrap();
        assert!(old < 250, "{old} ms late");
    }

    #[test]
    fn bright_pictures_after_dark_ones_do_not_pile_up() {
        for (rate, trip) in [(0.5e6, 500), (1e6, 500), (0.5e6, 200)] {
            let mut world = World::new(rate, trip);
            world.play(6);
            world.light = 0.003;
            let dark = world.play(8);
            assert!(dark.len() > 180, "{} dark pictures", dark.len());
            world.light = 1.8;
            // Half the distance, and two pictures of 200 ms at 0.5 MB/s.
            let old = world.play(5).iter().map(|s| s.1).max().unwrap();
            assert!(old < trip / 2 + trip + 450, "{rate} and {trip} ms: {old} ms behind");
        }
    }

    #[test]
    fn answers_that_come_together_do_not_make_a_link_fast() {
        // Each delivery holds two pictures or three, with all their answers.
        for wait in [0].into_iter().chain((1500..3500).step_by(130)) {
            let mut world = World::new(25e6, 20);
            world.burst = 100;
            world.play(6);
            // Nothing is sent meanwhile.
            world.ms += wait;
            for second in 0..8 {
                let seen = world.play(1);
                let whole = seen.iter().filter(|s| !s.2.png).count();
                assert_eq!(whole, 0, "sent whole in second {second} after {wait} ms");
                assert!(seen.len() >= 14, "{} in second {second} after {wait} ms", seen.len());
            }
        }
    }

    #[test]
    fn a_picture_whose_end_was_lost_does_not_stop_the_film() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        for others in [0, 3] {
            let mut link = Link::new(true);
            for i in 0..others {
                let [before, after] = link.send(at(i), 200_000, None, true).unwrap();
                link.read(before, at(i + 1));
                link.read(after, at(i + 20));
            }
            let [before, _] = link.send(at(100), 1_000_000, None, true).unwrap();
            link.read(before, at(110));
            // A slow link may still be bringing it.
            assert!(!link.free(at(7_000)), "after {others}");
            assert!(link.free(at(10_000)), "after {others}");
        }
    }

    #[test]
    fn distance_is_not_slowness() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut link = Link::new(true);
        let first = link.plan(1280, 720, true, at(0)).0;
        let [before, after] = link.send(at(0), 400_000, None, true).unwrap();
        // Nothing came back yet from a terminal 400 ms away.
        assert_eq!(link.rate(at(399)), None);
        assert!(!link.arrived());
        assert_eq!(link.plan(1280, 720, false, at(399)).0, first);
        link.read(before, at(400));
        link.read(after, at(433));
        assert!(link.arrived());
        let still = link.plan(1280, 720, false, at(434)).0;
        assert_eq!(still.scale, 1.0, "{still:?}");
    }

    #[test]
    fn a_film_of_few_bytes_is_not_kept_small() {
        let mut world = World::new(40e6, 20);
        world.light = 0.1;
        world.play(3);
        let seen = world.play(3);
        assert!(seen.iter().all(|s| s.2.scale > 0.9), "{:?}", seen[0].2);
        let still = world.link.plan(WIDE.0, WIDE.1, false, world.clock).0;
        assert_eq!(still.scale, 1.0);
    }

    #[test]
    fn a_slow_film_has_the_time_between_its_pictures() {
        let start = Instant::now();
        let mut link = Link::new(true);
        for i in 0..12 {
            let now = start + Duration::from_millis(333 * i);
            link.frame(now);
            let [before, after] = link.send(now, 300_000, None, true).unwrap();
            link.read(before, now + Duration::from_millis(1));
            link.read(after, now + Duration::from_millis(101));
        }
        // Three pictures a second are a film and no row of still ones.
        assert!(link.standing() > Duration::from_millis(400), "{:?}", link.standing());
        let now = start + Duration::from_secs(4);
        let slow = link.plan(1280, 720, true, now).0;
        assert!(slow.scale > 0.55, "{slow:?}");
    }

    #[test]
    fn a_lost_or_late_answer_belongs_to_nobody_else() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut link = Link::new(true);
        let first = link.send(at(0), 1_000_000, None, true).unwrap();
        let second = link.send(at(1), 1_000_000, None, true).unwrap();
        assert!(!link.free(at(2)), "two are on their way");
        assert!(!link.read(first[0], at(10)));
        // The end of the first never came; the second tells of both.
        assert!(!link.read(second[0], at(110)));
        assert!(link.read(second[1], at(210)));
        assert!(link.quiet());
        let rate = |link: &Link| link.rate(at(0)).map(|r| (r / 1e6).round());
        assert_eq!(rate(&link), Some(10.0));
        // Told to forget, it goes on; what comes after all changes nothing.
        let third = link.send(at(300), 1, None, true).unwrap();
        link.forget();
        let fourth = link.send(at(301), 1, None, true).unwrap();
        assert!(!link.read(third[0], at(400)) && !link.read(third[1], at(401)));
        // One that never begins holds up nothing for long, and is still owed.
        link.send(at(302), 1, None, true);
        assert!(!link.free(at(303)));
        assert!(link.free(at(302 + LOST.as_millis() as u64 + 1)) && !link.quiet());
        // One that began is waited for longer, and heard however late.
        assert!(!link.read(fourth[0], at(4000)));
        link.send(at(4001), 1, None, true);
        link.send(at(4002), 1, None, true);
        assert!(!link.free(at(4002 + HALTED.as_millis() as u64)));
        assert!(link.read(fourth[1], at(60_001)));
    }

    /// A link that has carried a picture of a megabyte in a tenth of a second.
    fn measured(start: Instant) -> Link {
        let mut link = Link::new(true);
        let at = |ms: u64| start + Duration::from_millis(ms);
        for i in 0..6 {
            let [before, after] = link.send(at(i * 200), 1_000_000, None, true).unwrap();
            link.read(before, at(i * 200 + 40));
            link.read(after, at(i * 200 + 140));
        }
        link
    }

    #[test]
    fn a_picture_given_up_says_nothing_about_the_link() {
        let start = Instant::now();
        let mut link = measured(start);
        let known = link.rate(start + Duration::from_secs(2)).unwrap();
        link.send(start + Duration::from_secs(2), 1_000_000, None, true);
        let later = start + Duration::from_secs(8);
        link.free(later);
        let [before, after] = link.send(later, 1_000_000, None, true).unwrap();
        assert_eq!(link.rate(later + Duration::from_millis(50)), Some(known));
        // Its answer is lost for good, and the one of the next picture counts.
        link.read(before, later + Duration::from_millis(40));
        assert!(link.read(after, later + Duration::from_millis(140)) && link.quiet());
    }

    #[test]
    fn a_still_or_an_empty_picture_does_not_change_the_plan_for_the_film() {
        let now = Instant::now();
        let mut link = measured(now);
        let before = (link.density, link.effort);
        link.send(now, 500, Some((0, Duration::from_millis(1))), true);
        link.send(now, 9_000_000, Some((10, Duration::from_millis(900))), false);
        assert_eq!((link.density, link.effort), before);
    }

    #[test]
    fn the_largest_window_has_a_picture_as_small_as_any_other() {
        for (w, h) in [(1280.0, 720.0), (3840.0, 2160.0), (7680.0, 4320.0)] {
            let sent = w * h * scale(step_for(w * h, 0.0)).powi(2);
            assert!(sent <= SMALLEST && sent * 1.5 > SMALLEST, "{w}: {sent}");
        }
        assert_eq!(step_for(0.0, 0.0), 0);
    }

    #[test]
    fn a_film_that_stands_still_is_not_encoded_for_seconds() {
        let start = Instant::now();
        let mut link = measured(start);
        link.effort = 1e-6;
        let (plan, _) = link.plan(3840, 2160, false, start + Duration::from_secs(2));
        assert!(
            3840.0 * 2160.0 * plan.scale.powi(2) * link.effort <= STILL * 1.01,
            "{plan:?}"
        );
    }
}
