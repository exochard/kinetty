//! The timeline under a cursor: a strip in the colours of the film that opens
//! from the cursor outwards and swells where it is. Cells rise fast and sink
//! slowly, so a moving cursor leaves a wake.

use std::time::Instant;

use crate::config::Rgb;

/// How many rows the crest reaches, the timeline's own included.
pub const CREST: u16 = 3;
/// Its height there, which leaves a gap below what stands over it.
const HIGH: f32 = 2.75;

#[derive(Default)]
pub struct Wave {
    /// In rows, for each cell of the timeline.
    heights: Vec<f32>,
    /// How far from the cursor the strip has opened, in cells.
    reach: f32,
    last: Option<Instant>,
}

impl Wave {
    /// Move on to `now`. Returns whether there is more to come.
    pub fn step(&mut self, width: usize, cursor: Option<usize>, now: Instant) -> bool {
        if self.heights.len() != width {
            self.heights = vec![0.0; width];
            self.reach = 0.0;
        }
        if cursor.is_none() && self.last.is_none() {
            return false;
        }
        let since = self.last.map_or(0.016, |last| (now - last).as_secs_f32());
        let time = since.clamp(0.001, 0.05);
        self.reach = match cursor {
            Some(_) => (self.reach + width as f32 * time / 0.3).min(width as f32),
            None => 0.0,
        };
        let spread = (width as f32 / 12.0).clamp(3.0, 11.0);
        let opening = self.reach < width as f32 * 0.4;
        let mut moves = cursor.is_some() && self.reach < width as f32;
        for (i, height) in self.heights.iter_mut().enumerate() {
            let away = cursor
                .map(|at| i.abs_diff(at) as f32)
                .filter(|away| *away <= self.reach);
            let goal = away.map_or(0.0, |away| 1.0 + (HIGH - 1.0) * (-(away / spread).powi(2)).exp());
            // Once it is open the crest keeps up with the cursor.
            let slow = match goal > *height {
                true if opening => 0.05,
                true => 0.01,
                false => 0.12,
            };
            *height += (goal - *height) * (1.0 - (-time / slow).exp());
            // Less than a third of the smallest block.
            if (goal - *height).abs() < 0.04 {
                *height = goal;
            } else {
                moves = true;
            }
        }
        self.last = (moves || cursor.is_some()).then_some(now);
        moves
    }

    /// Flat, with no cursor over it.
    pub fn at_rest(&self) -> bool {
        self.last.is_none()
    }

    /// The height of a cell of the timeline, in rows.
    pub fn height(&self, cell: usize) -> f32 {
        self.heights.get(cell).copied().unwrap_or(0.0)
    }

    /// How much of the cell `row` rows above the timeline is filled, in eighths.
    pub fn eighths(&self, cell: usize, row: u16) -> usize {
        ((self.height(cell) - f32::from(row)).clamp(0.0, 1.0) * 8.0).round() as usize
    }
}

/// What is known of a film's colours, in the order of time.
#[derive(Default)]
pub struct Colours(Vec<(f64, Rgb)>);

impl Colours {
    pub fn learn(&mut self, time: f64, colour: Rgb) {
        match self.0.binary_search_by(|(at, _)| at.total_cmp(&time)) {
            Ok(i) => self.0[i].1 = colour,
            Err(i) => self.0.insert(i, (time, colour)),
        }
    }

    /// The colour known nearest to a time in a film this long. One seen far
    /// from it says nothing about it, but the first ones stand for their
    /// surroundings until more are known.
    pub fn at(&self, time: f64, duration: f64) -> Option<Rgb> {
        let reach = (duration / 32.0).max(duration / count(duration) as f64);
        let next = self.0.partition_point(|(at, _)| *at < time);
        let near = [next.checked_sub(1), Some(next)];
        let near = near.into_iter().flatten().filter_map(|i| self.0.get(i));
        let near = near.filter(|(at, _)| (at - time).abs() <= reach);
        near.min_by(|a, b| (a.0 - time).abs().total_cmp(&(b.0 - time).abs()))
            .map(|(_, colour)| *colour)
    }
}

/// How many moments of a film are looked at, at most one a second.
fn count(duration: f64) -> usize {
    (duration as usize).clamp(1, 192)
}

/// Moments to look at, spread over a film: first far apart, then between.
pub fn moments(duration: f64) -> Vec<f64> {
    let count = count(duration);
    let mut order: Vec<usize> = (0..count).collect();
    // A number read backwards in binary comes far from the one before it.
    order.sort_by_key(|i| i.reverse_bits());
    let middle = |i: usize| (i as f64 + 0.5) * duration / count as f64;
    order.into_iter().map(middle).collect()
}

/// The colour a picture is remembered by. What shines or has a colour counts
/// for more than the dark around it.
pub fn colour(pixels: &[u8]) -> Rgb {
    let (mut sum, mut all) = ([0u64; 3], 0u64);
    for pixel in pixels.as_chunks::<4>().0 {
        let (low, high) = pixel[..3]
            .iter()
            .fold((255u8, 0u8), |(low, high), v| (low.min(*v), high.max(*v)));
        let weight = (u64::from(high - low) + 8) * (u64::from(high) + 8);
        for (sum, value) in sum.iter_mut().zip(pixel) {
            *sum += u64::from(*value) * weight;
        }
        all += weight;
    }
    sum.map(|v| (v / all.max(1)) as u8)
}

/// A colour of the film as light in a terminal, `part` percent of it on the
/// background. Dark scenes are lifted, and on a light background bright ones
/// are held back, so that no scene is lost against it.
pub fn shown(colour: Rgb, paper: Rgb, part: u16) -> Rgb {
    let light = crate::config::is_light(paper);
    let mut c = colour.map(|v| f32::from(v) / 255.0);
    if !light {
        c = c.map(|v| v.powf(0.76));
    }
    let luma = |c: [f32; 3]| 0.299 * c[0] + 0.587 * c[1] + 0.114 * c[2];
    let grey = luma(c);
    c = c.map(|v| (grey + (v - grey) * 1.42).clamp(0.0, 1.0));
    let part = f32::from(part) / 100.0;
    for (c, paper) in c.iter_mut().zip(paper) {
        *c = *c * part + f32::from(paper) / 255.0 * (1.0 - part);
    }
    let now = luma(c).max(0.001);
    let (least, most) = if light { (0.25, 0.74) } else { (0.2, 1.0) };
    if now < least {
        c = c.map(|v| (v + (least - now)).min(1.0));
    } else if now > most {
        c = c.map(|v| v * most / now);
    }
    c.map(|v| (v * 255.0).round() as u8)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Lets time pass and returns how long the wave took to come to rest.
    fn rest(wave: &mut Wave, cursor: Option<usize>, now: &mut Instant) -> Duration {
        let start = *now;
        while wave.step(100, cursor, *now) {
            *now += Duration::from_millis(16);
            assert!(*now - start < Duration::from_secs(3), "it never rests");
        }
        *now - start
    }

    #[test]
    fn a_wave_rises_at_the_cursor_leaves_a_wake_and_sinks() {
        let (mut wave, mut now) = (Wave::default(), Instant::now());
        assert!(!wave.step(100, None, now), "nothing moves without a cursor");
        rest(&mut wave, Some(30), &mut now);
        assert_eq!((wave.height(30), wave.height(99)), (HIGH, 1.0));
        now += Duration::from_millis(16);
        assert!(wave.step(100, Some(60), now));
        let (new, old) = (wave.height(60), wave.height(30));
        assert!(new > 2.3 && old > 2.3, "{new} {old}");
        now += Duration::from_millis(80);
        wave.step(100, Some(60), now);
        assert!(wave.height(60) > wave.height(30) + 0.5, "the wake sinks");
        rest(&mut wave, Some(60), &mut now);
        assert!((wave.height(30) - 1.0).abs() < 0.01 && wave.eighths(60, 2) == 6);
        assert!(rest(&mut wave, None, &mut now) < Duration::from_secs(1));
        assert!((0..100).all(|i| wave.height(i) == 0.0));
    }

    #[test]
    fn a_strip_opens_from_the_cursor_outwards() {
        let (mut wave, mut now) = (Wave::default(), Instant::now());
        for _ in 0..5 {
            wave.step(100, Some(10), now);
            now += Duration::from_millis(16);
        }
        assert!(wave.height(12) > 1.0 && wave.height(90) == 0.0);
    }

    #[test]
    fn colours_come_from_the_nearest_moment_known() {
        let mut known = Colours::default();
        assert_eq!(known.at(5.0, 1000.0), None);
        known.learn(10.0, [1; 3]);
        known.learn(20.0, [2; 3]);
        assert_eq!(
            [8.0, 14.0, 16.0, 44.0].map(|t| known.at(t, 1000.0).unwrap()[0]),
            [1, 1, 2, 2]
        );
        assert_eq!(known.at(60.0, 1000.0), None);
        let all = moments(1000.0);
        assert_eq!(all.len(), 192);
        assert!((all[0] - all[1]).abs() > 300.0);
        assert_eq!(moments(0.4).len(), 1);
    }

    #[test]
    fn a_dark_scene_is_known_by_its_light() {
        let mut picture = [10u8, 10, 12, 0].repeat(90);
        picture.extend([250u8, 120, 20, 0].repeat(10));
        let [r, g, b] = colour(&picture);
        assert!(r > 200 && r > g && g > b, "{r} {g} {b}");
        for part in [50, 100] {
            assert!(shown([4, 4, 6], [16, 16, 20], part).iter().all(|v| *v > 45));
            assert!(shown([250, 250, 250], [250, 248, 244], part).iter().all(|v| *v < 200));
        }
        assert_eq!(colour(&[]), [0; 3]);
    }
}
