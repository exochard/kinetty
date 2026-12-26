//! The swell of the timeline under a cursor. The line rises a little where the
//! cursor is, in its own colour, glides after it and sinks when it leaves. It is
//! a small picture, since characters could only climb in steps.

use std::time::Instant;

use crate::config::Rgb;

/// Its height over the line, in rows. It ends below the words over the timeline.
const HIGH: f32 = 0.55;
/// How far it spreads to each side, in cells: the distance at which it has
/// three fifths of its height.
const SPREAD: f32 = 3.4;
/// How much further it spreads behind a cursor on the move.
const WAKE: f32 = 0.9;

/// A value on its way to another, without a jerk and without going past it.
#[derive(Clone, Copy, Default)]
struct Glide {
    now: f32,
    speed: f32,
}

impl Glide {
    /// `haste` is how many times a second it would get there at full speed.
    fn step(&mut self, goal: f32, haste: f32, time: f32) {
        let away = self.now - goal;
        let pull = self.speed + haste * away;
        let rest = (-haste * time).exp();
        self.now = goal + (away + pull * time) * rest;
        self.speed = (self.speed - haste * pull * time) * rest;
    }

    fn rests(&mut self, goal: f32, near: f32) -> bool {
        let rests = (self.now - goal).abs() < near && self.speed.abs() < near * 10.0;
        if rests {
            *self = Glide { now: goal, speed: 0.0 };
        }
        rests
    }
}

#[derive(Default)]
pub struct Wave {
    /// The middle of it, in cells of the timeline.
    at: Glide,
    /// From nothing to 1.
    height: Glide,
    last: Option<Instant>,
}

/// A picture of the swell, clear around it. Its first row of pixels is that of
/// the row of cells over the timeline.
#[derive(Clone, PartialEq)]
pub struct Swell {
    /// The first cell it is in.
    pub cell: usize,
    pub size: (u32, u32),
    pub rgba: Vec<u8>,
}

impl Wave {
    /// Move on to `now`. Returns whether there is more to come.
    pub fn step(&mut self, cursor: Option<usize>, now: Instant) -> bool {
        let since = self.last.map_or(0.016, |last| (now - last).as_secs_f32());
        let time = since.clamp(0.001, 0.05);
        let mut rests = true;
        if let Some(cursor) = cursor {
            let goal = cursor as f32 + 0.5;
            if self.at_rest() {
                self.at = Glide { now: goal, speed: 0.0 };
            }
            self.at.step(goal, 24.0, time);
            rests = self.at.rests(goal, 0.02);
        }
        let goal = f32::from(u8::from(cursor.is_some()));
        self.height.step(goal, if cursor.is_some() { 18.0 } else { 13.0 }, time);
        rests &= self.height.rests(goal, 0.01);
        self.last = (!rests).then_some(now);
        !rests
    }

    /// Flat, with no cursor over it.
    pub fn at_rest(&self) -> bool {
        self.height.now <= 0.0
    }

    /// Its height at a place in cells, from nothing to 1.
    fn height(&self, at: f32) -> f32 {
        let away = at - self.at.now;
        let behind = away * self.at.speed < 0.0;
        let wake = if behind {
            WAKE * (self.at.speed.abs() / 40.0).min(1.0)
        } else {
            0.0
        };
        let far = away / (SPREAD * (1.0 + wake));
        self.height.now * (-far * far / 2.0).exp()
    }

    /// Draw it on a line whose cells have these colours.
    pub fn picture(&self, line: &[Rgb], (cw, ch): (u32, u32)) -> Option<Swell> {
        if self.at_rest() || line.is_empty() {
            return None;
        }
        let reach = SPREAD * (1.0 + WAKE) * 3.0;
        let first = (self.at.now - reach).max(0.0) as usize;
        let end = ((self.at.now + reach).ceil().max(0.0) as usize).min(line.len());
        let cells = line.get(first..end).filter(|cells| !cells.is_empty())?;
        // The line lies in the middle of its cell, and the swell stands on it.
        let floor = ch + ch / 2 + 1;
        let (width, height) = (cells.len() as u32 * cw, floor);
        let mut rgba = vec![0; (width * height * 4) as usize];
        for x in 0..width {
            let at = first as f32 + (x as f32 + 0.5) / cw as f32;
            let top = floor as f32 - self.height(at) * HIGH * ch as f32;
            // What has played ends in the middle of the play head.
            let [r, g, b] = cells[(x.saturating_sub(cw / 2) / cw) as usize];
            for y in top.max(0.0) as u32..height {
                let covered = (y as f32 + 1.0 - top).clamp(0.0, 1.0);
                let i = ((y * width + x) * 4) as usize;
                rgba[i..i + 4].copy_from_slice(&[r, g, b, (covered * 255.0).round() as u8]);
            }
        }
        Some(Swell {
            cell: first,
            size: (width, height),
            rgba,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Lets time pass and returns how long the wave took to come to rest.
    fn rest(wave: &mut Wave, cursor: Option<usize>, now: &mut Instant) -> Duration {
        let start = *now;
        while wave.step(cursor, *now) {
            *now += Duration::from_millis(16);
            assert!(*now - start < Duration::from_secs(3), "it never rests");
        }
        *now - start
    }

    #[test]
    fn a_wave_rises_at_the_cursor_glides_after_it_and_sinks() {
        let (mut wave, mut now) = (Wave::default(), Instant::now());
        assert!(
            !wave.step(None, now) && wave.at_rest(),
            "nothing moves without a cursor"
        );
        rest(&mut wave, Some(30), &mut now);
        assert_eq!((wave.at.now, wave.height.now), (30.5, 1.0));
        let mut before = wave.at.now;
        let mut wake = false;
        while wave.step(Some(60), now) {
            assert!(wave.at.now >= before && wave.at.now < 60.51, "{}", wave.at.now);
            before = wave.at.now;
            wake |= wave.height(before - 5.0) > 2.0 * wave.height(before + 5.0);
            now += Duration::from_millis(16);
        }
        assert!(wake, "it trails behind a cursor on the move");
        assert_eq!(wave.height(55.5), wave.height(65.5));
        assert!(rest(&mut wave, None, &mut now) < Duration::from_secs(1));
        assert!(wave.at_rest());
    }

    #[test]
    fn its_picture_has_the_colours_of_the_line_and_no_steps() {
        let (mut wave, mut now) = (Wave::default(), Instant::now());
        let (played, rest_of_it) = ([185, 167, 245], [90, 88, 100]);
        let line: Vec<Rgb> = (0..100).map(|i| if i < 30 { played } else { rest_of_it }).collect();
        assert!(wave.picture(&line, (10, 20)).is_none());
        rest(&mut wave, Some(30), &mut now);
        let Swell { cell, size, rgba } = wave.picture(&line, (10, 20)).unwrap();
        assert_eq!((size.1, rgba.len()), (31, (size.0 * size.1 * 4) as usize));
        // How much of each column is filled.
        let filled = |x: u32| -> f32 {
            let column = (0..size.1).map(|y| rgba[((y * size.0 + x) * 4 + 3) as usize]);
            column.map(|a| f32::from(a) / 255.0).sum()
        };
        let middle = (30 - cell as u32) * 10 + 5;
        assert!((filled(middle) - HIGH * 20.0).abs() < 0.1, "{}", filled(middle));
        assert!(filled(0) < 0.1 && filled(size.0 - 1) < 0.1);
        for x in 1..size.0 {
            assert!((filled(x) - filled(x - 1)).abs() < 0.5, "a step at {x}");
        }
        let colour = |x: u32| {
            let i = (((size.1 - 1) * size.0 + x) * 4) as usize;
            [rgba[i], rgba[i + 1], rgba[i + 2]]
        };
        assert_eq!((colour(middle - 1), colour(middle)), (played, rest_of_it));
        // At the ends of the timeline it is cut off.
        for at in [0, 99] {
            rest(&mut wave, Some(at), &mut now);
            let swell = wave.picture(&line, (10, 20)).unwrap();
            assert!(swell.cell + swell.size.0 as usize / 10 <= 100);
        }
    }
}
