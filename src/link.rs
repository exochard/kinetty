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
/// Two steps down halve the pixels.
const STEPS: i32 = 12;
/// Smaller than this, fewer pictures are better than smaller ones.
const SMALLEST: f64 = 320.0 * 180.0;
/// How long the link must have had room before the size goes up.
const PATIENCE: Duration = Duration::from_millis(1500);
/// Pictures the measurement looks back on.
const MEMORY: usize = 8;
/// Without any answer for this long, one is not coming.
const LOST: Duration = Duration::from_secs(3);
/// The first picture, before anything is known about the link.
const FIRST: f64 = 640.0 * 360.0;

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
    bytes: usize,
    /// When the terminal began to read it.
    began: Option<Instant>,
}

pub struct Link {
    /// The terminal is on another machine and reads PNG.
    measured: bool,
    /// Seconds between two pictures of the film.
    pace: f64,
    last_frame: Option<Instant>,
    flights: VecDeque<Flight>,
    next: u32,
    /// Bytes and seconds of the last pictures.
    carried: VecDeque<(f64, f64)>,
    /// The way there and back, in seconds.
    trips: VecDeque<f64>,
    heard: Option<Instant>,
    /// Bytes sent for one pixel of a PNG, and seconds to encode it.
    density: f64,
    effort: f64,
    /// Seconds the last picture took to encode.
    encoding: f64,
    step: i32,
    room_since: Option<Instant>,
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
            pace: 1.0 / 24.0,
            last_frame: None,
            flights: VecDeque::new(),
            next: 0,
            carried: VecDeque::new(),
            trips: VecDeque::new(),
            heard: None,
            density: 2.0,
            effort: 1e-8,
            encoding: 0.0,
            step: 0,
            room_since: None,
            png: false,
            last: Plan::WHOLE,
        }
    }

    /// Bytes a second, once known: the middle of the last pictures, so that
    /// one held up on its way changes nothing.
    pub fn rate(&self) -> Option<f64> {
        let mut rates: Vec<f64> = self
            .carried
            .iter()
            .map(|(bytes, time)| bytes / time.max(1e-5))
            .collect();
        rates.sort_by(f64::total_cmp);
        rates.get(rates.len().saturating_sub(1) / 2).copied()
    }

    /// The way there and back, in seconds.
    pub fn trip(&self) -> f64 {
        self.trips.iter().copied().reduce(f64::min).unwrap_or(0.0)
    }

    /// The film has a new picture.
    pub fn frame(&mut self, now: Instant) {
        if let Some(gap) = self.last_frame.replace(now).map(|t| (now - t).as_secs_f64())
            && gap < 0.25
        {
            self.pace = (self.pace * 0.9 + gap * 0.1).clamp(0.004, 0.1);
        }
    }

    /// How to send a picture `width` by `height`, one of a moving film or one
    /// that nothing follows.
    pub fn plan(&mut self, width: u32, height: u32, moving: bool, now: Instant) -> Plan {
        let plan = self.choose(width, height, moving, now);
        self.png = plan.png;
        if plan != self.last {
            self.last = plan;
            crate::text::trace(&format!(
                "picture at {:.2} {}, link {:.1} MB/s {:.0} ms, {:.1} B and {:.0} ns a pixel",
                plan.scale,
                if plan.png { "PNG" } else { "RGB" },
                self.rate().unwrap_or(0.0) / 1e6,
                self.trip() * 1e3,
                self.density,
                self.effort * 1e9,
            ));
        }
        plan
    }

    fn choose(&mut self, width: u32, height: u32, moving: bool, now: Instant) -> Plan {
        if !self.measured {
            return Plan::WHOLE;
        }
        let pixels = f64::from(width) * f64::from(height);
        let Some(rate) = self.rate() else {
            self.step = step_for(pixels, FIRST);
            return self.sized(self.step);
        };
        let share = if self.last == Plan::WHOLE { FULL } else { SHARE };
        if pixels * 4.0 <= rate * self.pace * share {
            self.step = 0;
            return Plan::WHOLE;
        }
        if !moving {
            return self.sized(step_for(pixels, rate * STILL / self.density));
        }
        let room = |share: f64| (rate * self.pace * share / self.density).min(self.pace * EFFORT / self.effort);
        let sent = pixels * scale(self.step).powi(2);
        let fits = step_for(pixels, room(SHARE));
        if sent > room(FULL) && fits > self.step {
            self.step = fits;
            self.room_since = None;
        } else if fits >= self.step {
            self.room_since = None;
        } else if now - *self.room_since.get_or_insert(now) >= PATIENCE || self.carried.len() < MEMORY {
            self.step = fits;
            self.room_since = None;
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
    /// and one more.
    pub fn free(&mut self, now: Instant) -> bool {
        let heard = self.heard.max(self.flights.back().map(|f| f.sent));
        if heard.is_some_and(|t| now.saturating_duration_since(t) > LOST) {
            self.flights.clear();
        }
        let most = 1 + (self.trip() / self.pace).ceil().clamp(1.0, 30.0) as usize;
        self.flights.len() < most
    }

    /// Whether every picture has arrived.
    pub fn quiet(&self) -> bool {
        self.flights.is_empty()
    }

    /// Nobody will hear the answers still to come.
    pub fn forget(&mut self) {
        self.flights.clear();
    }

    /// How long before its time a picture has to leave.
    pub fn lead(&self) -> Option<Duration> {
        let (_, carrying) = self.carried.back()?;
        let lead = self.encoding + carrying + self.trip() / 2.0;
        Some(Duration::from_secs_f64(lead.clamp(0.0, 1.0)))
    }

    /// A picture leaves now, `bytes` long, its pixels encoded in some time.
    /// Returns the queries to put before and after it.
    pub fn send(&mut self, now: Instant, bytes: usize, encoded: Option<(u64, Duration)>) -> Option<[u32; 2]> {
        if !self.measured {
            return None;
        }
        self.encoding = 0.0;
        if let Some((pixels, effort)) = encoded {
            let near = |old: f64, new: f64| old * 0.7 + new * 0.3;
            self.encoding = effort.as_secs_f64();
            self.density = near(self.density, bytes as f64 / pixels as f64);
            self.effort = near(self.effort, self.encoding / pixels as f64);
        }
        let mark = MARKS + self.next;
        self.next = (self.next + 2) % MARKS;
        self.flights.push_back(Flight {
            mark,
            sent: now,
            bytes,
            began: None,
        });
        Some([mark, mark + 1])
    }

    /// The terminal has read everything up to this query. True when that was a
    /// picture.
    pub fn read(&mut self, id: u32, now: Instant) -> bool {
        let Some(at) = self.flights.iter().position(|f| f.mark == id & !1) else {
            return false;
        };
        let before = self.heard.replace(now);
        let flight = &mut self.flights[at];
        if id == flight.mark {
            flight.began = Some(now);
            // Read at once after the one before it, a picture waited for that
            // one and says nothing about the distance.
            if before.is_none_or(|t| t < flight.sent || (now - t).as_secs_f64() > self.pace / 4.0) {
                let trip = (now - flight.sent).as_secs_f64();
                keep(&mut self.trips, trip);
            }
            return false;
        }
        if let Some(began) = flight.began {
            keep(&mut self.carried, (flight.bytes as f64, (now - began).as_secs_f64()));
        }
        // What went before it has been read as well.
        self.flights.drain(..=at);
        true
    }
}

fn keep<T>(list: &mut VecDeque<T>, new: T) {
    if list.len() == MEMORY {
        list.pop_front();
    }
    list.push_back(new);
}

fn scale(step: i32) -> f64 {
    0.5f64.powf(f64::from(step) / 4.0)
}

/// The largest step that sends at most `room` of these pixels.
fn step_for(pixels: f64, room: f64) -> i32 {
    let room = room.max(SMALLEST);
    (0..STEPS).find(|s| pixels * scale(*s).powi(2) <= room).unwrap_or(STEPS)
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
                    self.waiting = Some((self.link.plan(WIDE.0, WIDE.1, true, now), self.ms));
                }
                if self.waiting.is_some() && self.link.free(now) {
                    let (plan, made) = self.waiting.take().unwrap();
                    let pixels = f64::from(WIDE.0 * WIDE.1) * plan.scale * plan.scale;
                    let bytes = pixels * if plan.png { 1.8 } else { 4.0 };
                    let encoded = plan
                        .png
                        .then(|| (pixels as u64, Duration::from_secs_f64(pixels * 1e-8)));
                    let marks = self.link.send(now, bytes as usize, encoded).unwrap();
                    self.pipe.push_back((bytes, bytes, made, plan, marks));
                }
                let mut left = self.rate / 1000.0;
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
        let still = world.link.plan(WIDE.0, WIDE.1, false, world.clock);
        assert!(still.scale > seen[0].2.scale * 1.15, "{still:?} after {:?}", seen[0].2);
    }

    #[test]
    fn a_terminal_that_is_not_measured_gets_whole_pictures() {
        let mut link = Link::new(false);
        let now = Instant::now();
        for i in 0..100 {
            let now = now + Duration::from_millis(40 * i);
            link.frame(now);
            assert_eq!(link.plan(1280, 720, true, now), Plan::WHOLE);
            assert!(link.free(now));
            assert_eq!(link.send(now, 3_686_400, None), None);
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
                let plan = link.plan(1280, 720, true, now);
                let pixels = 921_600.0 * plan.scale * plan.scale;
                let bytes = pixels * if plan.png { 1.8 } else { 4.0 };
                let encoded = plan.png.then(|| (pixels as u64, Duration::from_millis(3)));
                let [before, after] = link.send(now, bytes as usize, encoded).unwrap();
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
    fn a_lost_or_late_answer_belongs_to_nobody_else() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut link = Link::new(true);
        let first = link.send(at(0), 1_000_000, None).unwrap();
        let second = link.send(at(1), 1_000_000, None).unwrap();
        assert!(!link.free(at(2)), "two are on their way");
        assert!(!link.read(first[0], at(10)));
        // The end of the first never came; the second tells of both.
        assert!(!link.read(second[0], at(110)));
        assert!(link.read(second[1], at(210)));
        assert!(link.quiet());
        assert_eq!(link.rate().map(|r| (r / 1e6).round()), Some(10.0));
        // Told to forget, or silent for too long, it goes on; what comes after
        // all changes nothing.
        let third = link.send(at(300), 1, None).unwrap();
        link.forget();
        let fourth = link.send(at(301), 1, None).unwrap();
        assert!(!link.read(third[0], at(400)) && !link.read(third[1], at(401)));
        assert!(!link.quiet());
        assert!(link.free(at(301 + LOST.as_millis() as u64 + 1)) && link.quiet());
        assert!(!link.read(fourth[1], at(9000)));
        assert_eq!(link.rate().map(|r| (r / 1e6).round()), Some(10.0));
    }
}
