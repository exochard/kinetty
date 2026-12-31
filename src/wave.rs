//! The swell of the timeline under a cursor. The line rises a little where the
//! cursor is, cell by cell and in steps like block characters, in its own
//! colour. It glides after the cursor and sinks when it leaves. It is a small
//! picture, since block characters stand on the edge of a cell and the line
//! lies in the middle.

use std::time::Instant;

use crate::config::Rgb;

/// How many steps it climbs. The last one ends with the cell, below the words
/// over the timeline.
const STEPS: u32 = 4;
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

/// A picture of the swell, clear around it, in the row of the timeline.
#[derive(Clone, PartialEq)]
pub struct Swell {
    /// The first cell it is in.
    pub cell: usize,
    /// How many pixels of it are above the row of the timeline.
    pub above: u32,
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

    /// Draw it on a line whose cells have these colours. `dark` is the alpha of
    /// the halo along the line.
    pub fn picture(&self, line: &[Rgb], dark: &[u8], (cw, ch): (u32, u32)) -> Option<Swell> {
        let step = |cell: usize| (self.height(cell as f32 + 0.5) * STEPS as f32).round() as u32;
        let first = (0..line.len()).find(|cell| step(*cell) > 0)?;
        let end = (first..line.len()).find(|cell| step(*cell) == 0).unwrap_or(line.len());
        // The line lies in the middle of its cell, and the steps stand on it.
        let floor = (ch / 2).max(1);
        // The halo along the line ends a block above it. Over the steps it goes
        // on, as high above each as above the line, and so out of the cell.
        let block = ch.div_ceil(4);
        let above = if dark[first..end].iter().any(|dark| *dark > 0) {
            block
        } else {
            0
        };
        let (width, height) = ((end - first) as u32 * cw, above + floor);
        // A thin gap after each keeps the cells apart.
        let filled = (cw - (cw / 8).max(1).min(cw - 1)) as usize * 4;
        let mut rgba = vec![0; (width * height * 4) as usize];
        for (i, cell) in (first..end).enumerate() {
            let top = height - (step(cell) * floor + STEPS / 2) / STEPS;
            let from = |y: u32| ((y * width + i as u32 * cw) * 4) as usize;
            for y in top.saturating_sub(block)..(above + block).min(height).min(above * 2) {
                rgba[from(y)..][..cw as usize * 4]
                    .as_chunks_mut::<4>()
                    .0
                    .fill([0, 0, 0, dark[cell]]);
            }
            let [r, g, b] = line[cell];
            for y in top..height {
                rgba[from(y)..][..filled].as_chunks_mut::<4>().0.fill([r, g, b, 255]);
            }
        }
        Some(Swell {
            cell: first,
            above,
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
    fn its_picture_climbs_cell_by_cell_in_the_colours_of_the_line() {
        let (mut wave, mut now) = (Wave::default(), Instant::now());
        let (played, to_come) = ([185, 167, 245], [90, 88, 100]);
        let line: Vec<Rgb> = (0..100).map(|i| if i < 30 { played } else { to_come }).collect();
        assert!(wave.picture(&line, &[0; 100], (10, 20)).is_none());
        rest(&mut wave, Some(30), &mut now);
        let Swell { cell, size, rgba, .. } = wave.picture(&line, &[0; 100], (10, 20)).unwrap();
        // It stays in the upper half of its cell.
        assert_eq!((size.1, rgba.len()), (10, (size.0 * size.1 * 4) as usize));
        let pixel = |x: u32, y: u32| &rgba[((y * size.0 + x) * 4) as usize..][..4];
        let filled = |x: u32| (0..size.1).filter(|y| pixel(x, *y)[3] == 255).count();
        let cells: Vec<usize> = (0..size.0 / 10).map(|i| filled(i * 10)).collect();
        let mirrored: Vec<usize> = cells.iter().rev().copied().collect();
        assert_eq!(cells, mirrored);
        assert_eq!((cells[0], cells[30 - cell], cells.len()), (3, 10, 13));
        let half = &cells[..=30 - cell];
        assert!(
            half.windows(2).all(|two| two[0] <= two[1] && two[1] - two[0] <= 3),
            "{half:?}"
        );
        for x in 0..size.0 {
            let expected = if x % 10 == 9 { 0 } else { cells[x as usize / 10] };
            assert_eq!(filled(x), expected, "column {x}");
        }
        let middle = (30 - cell as u32) * 10;
        assert_eq!(
            (&pixel(middle - 10, 9)[..3], &pixel(middle, 9)[..3]),
            (&played[..], &to_come[..])
        );
        // Over a bright film the dark along the line rises with it, step by step.
        let swell = wave.picture(&line, &[200; 100], (10, 20)).unwrap();
        assert_eq!((swell.above, swell.size), (5, (130, 15)));
        let dark = |cell: u32| {
            let at = |y: u32| &swell.rgba[((y * 130 + cell * 10) * 4) as usize..][..4];
            (0..10).find(|y| at(*y) == [0, 0, 0, 200]).unwrap()
        };
        assert!((0..6).all(|cell| dark(cell) >= dark(cell + 1)) && dark(0) > dark(6) && dark(6) == 0);
        // At the ends of the timeline it is cut off, and cells may be tiny.
        for at in [0, 99] {
            rest(&mut wave, Some(at), &mut now);
            for size in [(10, 20), (1, 1), (1, 2)] {
                let swell = wave.picture(&line, &[0; 100], size).unwrap();
                assert!(swell.cell + (swell.size.0 / size.0) as usize <= 100);
            }
        }
    }
}
