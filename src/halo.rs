//! Controls that stand on the film. The renderer measures how bright the
//! picture is behind their cells. Where it is too bright for light text, a
//! halo darkens it around the letters and along the timeline: blocks of a
//! cell, in steps, only as dark as the text needs.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use ratatui::layout::Rect;

use crate::config::{Rgb, light};
use crate::render::Target;

/// The cells to measure: these rows, from the first column to `cols`.
#[derive(Clone, Default, PartialEq)]
pub struct Place {
    pub rows: Vec<u16>,
    pub cols: u16,
    /// What shows where a cell reaches past the picture.
    pub paper: Rgb,
}

/// Between the renderer, which measures, and the main thread, which draws.
#[derive(Default)]
pub struct Behind {
    pub place: Place,
    /// The controls are on the film, so every picture counts.
    pub shown: bool,
    seen: Vec<f32>,
    count: u64,
    last: Option<Instant>,
    /// A picture went by that was not measured.
    missed: bool,
}

/// Points measured in a cell, across and down.
const POINTS: u32 = 4;
/// How often to measure while there are no controls to see. The first picture
/// with them starts from that.
const SELDOM: Duration = Duration::from_millis(250);

impl Behind {
    /// What to measure in the picture that was just drawn, if anything.
    pub fn due(&self, now: Instant) -> Option<Place> {
        let due = self.shown || self.last.is_none_or(|last| now - last >= SELDOM);
        (due && !self.place.rows.is_empty()).then(|| self.place.clone())
    }

    pub fn miss(&mut self) {
        self.missed = true;
    }

    /// The controls stand here, or do not. Returns whether the picture on the
    /// screen has yet to be measured for them.
    pub fn at(&mut self, place: Place, shown: bool) -> bool {
        self.shown = shown;
        if self.place != place {
            self.place = place;
            // What was seen belongs to the place before.
            self.seen.clear();
            self.missed = true;
        }
        shown && self.missed
    }

    pub fn put(&mut self, place: &Place, seen: Vec<f32>, now: Instant) {
        if self.place == *place {
            self.seen = seen;
            self.count += 1;
            self.missed = false;
            self.last = Some(now);
        }
    }
}

impl Place {
    /// How bright the picture is in each cell, as linear light, row by row:
    /// the brightest of its points but two, which are a spark or an edge.
    /// `size` is that of the picture, which may be sent smaller than `target`.
    pub fn measure(&self, pixels: &[u8], size: (u32, u32), target: &Target) -> Vec<f32> {
        let (cw, ch) = target.cell;
        let left = u32::from(target.place.col) * cw + target.place.x_off;
        let top = u32::from(target.place.row) * ch + target.place.y_off;
        // Where a point of the screen lies in the picture.
        let inside = |at: u32, from: u32, shown: u32, sent: u32| {
            let at = at.checked_sub(from).filter(|at| *at < shown)?;
            Some((u64::from(at) * u64::from(sent) / u64::from(shown)) as usize)
        };
        let point = |cell: u16, i: u32, size: u32| u32::from(cell) * size + (2 * i + 1) * size / (2 * POINTS);
        let columns: Vec<Option<usize>> = (0..self.cols)
            .flat_map(|col| (0..POINTS).map(move |i| (col, i)))
            .map(|(col, i)| inside(point(col, i, cw), left, target.width, size.0))
            .collect();
        let paper = light(self.paper);
        let mut seen = Vec::with_capacity(self.rows.len() * usize::from(self.cols));
        for row in &self.rows {
            let lines: [Option<usize>; POINTS as usize] =
                std::array::from_fn(|i| inside(point(*row, i as u32, ch), top, target.height, size.1));
            for columns in columns.as_chunks::<{ POINTS as usize }>().0 {
                let mut most = [0f32; 3];
                for line in lines {
                    for column in columns {
                        let at = line.zip(*column).map(|(y, x)| (y * size.0 as usize + x) * 4);
                        let pixel = at.and_then(|at| pixels.get(at..at + 3));
                        let bright = pixel.map_or(paper, |p| light([p[0], p[1], p[2]]));
                        if bright > most[0] {
                            most[0] = bright;
                            most.sort_unstable_by(f32::total_cmp);
                        }
                    }
                }
                seen.push(most[0]);
            }
        }
        seen
    }
}

/// The least light on the film of plain text, of muted text and amber, of all other
/// words, and of the quiet parts of the timeline. [`crate::config::raise`] brings the colours of a theme there.
pub const PLAIN: f32 = 0.75;
pub const MUTED: f32 = 0.56;
pub const WORDS: f32 = 0.46;
pub const QUIET: f32 = 0.36;

/// Contrast by WCAG: what text needs, and what a line needs.
const TEXT_CONTRAST: f32 = 4.5;
const LINE_CONTRAST: f32 = 3.0;

/// How many steps there are between clear and black. The last is never taken,
/// and the one before is enough for light text on white.
const STEPS: u8 = 16;

/// The steps it takes for text of the light `ink` on a picture that `bright`.
fn need(bright: f32, ink: f32, contrast: f32) -> f32 {
    let most = (ink + 0.05) / contrast - 0.05;
    let dark = 1.0 - most / bright.max(most);
    (dark * f32::from(STEPS)).min(f32::from(STEPS - 1))
}

/// How fast it follows a picture that changes, in seconds. A cut is followed
/// at once.
const FOLLOW: f32 = 0.3;
/// How different two pictures are across a cut, on average over the cells.
const CUT: f32 = 0.1;
/// A step is given back only when the picture is darker by this much more, so
/// one that wavers between two steps changes nothing.
const HOLD: f32 = 1.25;

/// How many cells apart two words are joined.
const JOINED: u16 = 3;

/// Cells of the timeline that get their step together.
const STRETCH: usize = 8;

/// A halo on the screen, as a picture. Black, so only its alpha counts.
#[derive(Clone, PartialEq)]
pub struct Shade {
    pub cells: Rect,
    pub size: (u32, u32),
    pub rgba: Vec<u8>,
}

/// What of the controls stands on the film.
#[derive(Clone, Default, PartialEq)]
pub struct Stand {
    /// The film, in cells. A halo ends with it.
    pub film: Rect,
    /// First column, end and row of each run of letters.
    pub words: Vec<(u16, u16, u16)>,
    pub line: Option<(u16, u16, u16)>,
    /// Where the line has a sign as high as its cell, such as the play head.
    pub signs: Vec<u16>,
    /// Where it has none, as between two chapters.
    pub gaps: Vec<u16>,
}

#[derive(Default)]
pub struct Halo {
    place: Place,
    count: u64,
    when: Option<Instant>,
    /// The last picture as measured, and followed smoothly.
    last: Vec<f32>,
    bright: Vec<f32>,
    stand: Stand,
    /// The step of each cell of the words, and of the timeline.
    words: BTreeMap<(u16, u16), u8>,
    line: Vec<u8>,
    /// It changed since it was last drawn.
    changed: bool,
}

impl Halo {
    /// Take what the renderer measured last. Returns whether the halo changes.
    pub fn follow(&mut self, behind: &Behind, now: Instant) -> bool {
        if behind.count == self.count || behind.seen.is_empty() {
            // The last picture is followed to the end, also when none comes after it.
            return self.follows() && self.ease(now);
        }
        self.count = behind.count;
        let seen = &behind.seen;
        let apart = |(a, b): (&f32, &f32)| (a.sqrt() - b.sqrt()).abs();
        let moved = self.last.iter().zip(seen).map(apart).sum::<f32>() / seen.len().max(1) as f32;
        self.last.clone_from(seen);
        if self.place != behind.place || moved > CUT {
            self.place = behind.place.clone();
            self.bright = seen.clone();
            // A cut hides any change, so nothing is held back.
            self.words.clear();
            self.line.clear();
        }
        self.ease(now)
    }

    /// Whether it is still on its way to the last picture.
    pub fn follows(&self) -> bool {
        let apart = |(bright, last): (&f32, &f32)| (bright - last).abs() > 0.004;
        self.bright.iter().zip(&self.last).any(apart)
    }

    fn ease(&mut self, now: Instant) -> bool {
        let time = self.when.replace(now).map_or(1.0, |when| (now - when).as_secs_f32());
        let part = 1.0 - (-time / FOLLOW).exp();
        for (bright, last) in self.bright.iter_mut().zip(&self.last) {
            *bright += (last - *bright) * part;
        }
        self.settle()
    }

    /// Whether it has to be drawn again.
    pub fn redrawn(&mut self) -> bool {
        std::mem::take(&mut self.changed)
    }

    /// The controls stand here now. Returns whether the halo changes.
    pub fn stand(&mut self, stand: Stand) -> bool {
        let moved = self.stand != stand;
        self.stand = stand;
        self.changed |= moved;
        self.settle() | moved
    }

    fn bright(&self, col: u16, row: u16) -> f32 {
        let row = self.place.rows.iter().position(|r| *r == row);
        let at = row.map(|row| row * usize::from(self.place.cols) + usize::from(col));
        // Not measured yet: as bright as the rest was.
        let rest = || self.bright.iter().sum::<f32>() / self.bright.len().max(1) as f32;
        at.and_then(|at| self.bright.get(at)).copied().unwrap_or_else(rest)
    }

    fn settle(&mut self) -> bool {
        let hold = |need: f32, had: u8| {
            let (more, had) = (need > f32::from(had), f32::from(had));
            if more || need < had - HOLD {
                need.ceil() as u8
            } else {
                had as u8
            }
        };
        let mut words = BTreeMap::new();
        let close = |a: &(u16, u16, u16), b: &(u16, u16, u16)| a.2 == b.2 && b.0 - a.1 <= JOINED;
        for phrase in self.stand.words.chunk_by(close) {
            // What stands together has one step, that of its brightest cell.
            let cells = || {
                phrase
                    .iter()
                    .flat_map(|&(from, end, row)| (from..end).map(move |col| (row, col)))
            };
            let most = cells().map(|(row, col)| self.bright(col, row)).fold(0.0, f32::max);
            let had = cells().filter_map(|cell| self.words.get(&cell)).max();
            let step = hold(need(most, WORDS, TEXT_CONTRAST), had.copied().unwrap_or(0));
            words.extend(cells().map(|cell| (cell, step)));
        }
        let mut line: Vec<u8> = Vec::new();
        if let Some((from, end, row)) = self.stand.line {
            let cells: Vec<u16> = (from..end).collect();
            let kept = self.line.len() == cells.len();
            for (i, cells) in cells.chunks(STRETCH).enumerate() {
                let most = cells.iter().map(|col| self.bright(*col, row)).fold(0.0, f32::max);
                // Those beside it may stand higher only to lead up to them.
                let had = self.line.get(i * STRETCH + cells.len() / 2).filter(|_| kept);
                let step = hold(need(most, QUIET, LINE_CONTRAST), had.copied().unwrap_or(0));
                line.extend(cells.iter().map(|_| step));
            }
            // From one stretch to the next it climbs step by step.
            for i in 1..line.len() {
                line[i] = line[i].max(line[i - 1].saturating_sub(1));
            }
            for i in (1..line.len()).rev() {
                line[i - 1] = line[i - 1].max(line[i].saturating_sub(1));
            }
        }
        let changed = words != self.words || line != self.line;
        (self.words, self.line) = (words, line);
        self.changed |= changed;
        changed
    }

    /// How dark it is at a cell of the timeline, as alpha.
    pub fn at_line(&self, col: u16) -> u8 {
        let from = self.stand.line.map_or(0, |(from, ..)| from);
        let dark = col.checked_sub(from).map_or(0.0, |i| self.along(usize::from(i)));
        (dark * 255.0).round() as u8
    }

    /// How dark it is at the n-th cell of the timeline, from 0 to 1. Towards
    /// both ends it goes down in steps, and the line ends on the clear film.
    fn along(&self, n: usize) -> f32 {
        let step = self.line.get(n).map_or(0.0, |step| f32::from(*step) / f32::from(STEPS));
        let part = match n.min(self.line.len().saturating_sub(n + 1)) {
            0 => 0.0,
            1 => 0.33,
            2 => 0.66,
            _ => 1.0,
        };
        step * part
    }

    /// The halos as pictures, for cells of this size: one for each group of
    /// rows, the title and the controls.
    pub fn shades(&self, cell: (u32, u32)) -> Vec<Shade> {
        let line = self.stand.line.map(|(.., row)| row);
        let mut rows: Vec<u16> = self.words.keys().map(|(row, _)| *row).chain(line).collect();
        rows.sort_unstable();
        rows.dedup();
        let groups = rows.chunk_by(|a, b| b - a <= 2);
        groups
            .filter_map(|rows| self.shade(rows[0], rows[rows.len() - 1], cell))
            .collect()
    }

    fn shade(&self, first: u16, last: u16, (cw, ch): (u32, u32)) -> Option<Shade> {
        let film = self.stand.film;
        // A cell has four blocks, one over the other. The halo of a word is a
        // block higher and lower than its row.
        let top = first.saturating_sub(1).max(film.y);
        let bottom = (last + 2).min(film.bottom());
        let (cols, blocks) = (usize::from(film.width), usize::from(bottom.saturating_sub(top)) * 4);
        let mut dark = vec![0f32; cols * blocks];
        let block = |col: i32, row: u16, i: i32| {
            let col = usize::try_from(col - i32::from(film.x))
                .ok()
                .filter(|col| *col < cols)?;
            let y = usize::try_from((i32::from(row) - i32::from(top)) * 4 + i).ok()?;
            (y < blocks).then_some(y * cols + col)
        };
        let put = |dark: &mut [f32], col: i32, row: u16, i: i32, value: f32| {
            if let Some(at) = block(col, row, i) {
                dark[at] = dark[at].max(value);
            }
        };
        // Beside a word it fades over two cells. What stands close together is
        // joined, or the film would shine through as a bright slot.
        let ends = self.stand.words.iter().filter(|(.., row)| (first..=last).contains(row));
        let ends: Vec<_> = ends
            .map(|&(from, end, row)| (from, end, row, self.words[&(row, from)]))
            .collect();
        let part = |step: f32| step / f32::from(STEPS);
        for (n, &(from, end, row, step)) in ends.iter().enumerate() {
            let next = ends.get(n + 1).filter(|next| next.2 == row && next.0 - end <= JOINED);
            let joined = n > 0 && ends[n - 1].2 == row && from - ends[n - 1].1 <= JOINED;
            if let Some(next) = next {
                for i in -1..5 {
                    let dark_here = part(step.into()) * if (0..4).contains(&i) { 1.0 } else { 0.5 };
                    (end..next.0).for_each(|col| put(&mut dark, col.into(), row, i, dark_here));
                }
            }
            for i in 0..4 {
                for (away, faint) in [(1, 0.66), (2, 0.33)] {
                    if next.is_none() {
                        put(&mut dark, i32::from(end) - 1 + away, row, i, part(step.into()) * faint);
                    }
                    if !joined {
                        put(&mut dark, i32::from(from) - away, row, i, part(step.into()) * faint);
                    }
                }
            }
        }
        for (&(row, col), step) in self.words.range((first, 0)..=(last, u16::MAX)) {
            let step = f32::from(*step) / f32::from(STEPS);
            for i in -1..5 {
                put(
                    &mut dark,
                    col.into(),
                    row,
                    i,
                    step * if (0..4).contains(&i) { 1.0 } else { 0.5 },
                );
            }
        }
        if let Some((from, end, row)) = self.stand.line.filter(|(.., row)| (first..=last).contains(row)) {
            for &col in self.stand.signs.iter().filter(|col| (from..end).contains(col)) {
                (0..4).for_each(|i| put(&mut dark, col.into(), row, i, self.along(usize::from(col - from))));
            }
            // The line lies in the middle of its cell.
            for i in 1..3 {
                let drawn = (from..end).filter(|col| !self.stand.gaps.contains(col));
                drawn.for_each(|col| put(&mut dark, col.into(), row, i, self.along(usize::from(col - from))));
            }
        }
        // Only the cells with something in them are sent.
        let full = |col: &usize| dark.iter().skip(*col).step_by(cols.max(1)).any(|dark| *dark > 0.0);
        let left = (0..cols).find(full)?;
        let right = (0..cols).rev().find(full)?;
        let cells = Rect::new(film.x + left as u16, top, (right - left + 1) as u16, bottom - top);
        let size = (u32::from(cells.width) * cw, u32::from(cells.height) * ch);
        let mut rgba = Vec::with_capacity((size.0 * size.1 * 4) as usize);
        for y in 0..size.1 {
            // The rows of pixels in a block are alike.
            let row = (y * 4 / ch) as usize * cols;
            for dark in &dark[row + left..=row + right] {
                let pixel = [0, 0, 0, (dark * 255.0).round() as u8];
                rgba.extend(std::iter::repeat_n(pixel, cw as usize).flatten());
            }
        }
        Some(Shade { cells, size, rgba })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CELL: (u32, u32) = (10, 20);

    /// A film of 40 by 10 cells whose brightness each cell gives, with two
    /// words and a timeline on it.
    fn film(bright: impl Fn(u16) -> f32) -> Behind {
        let place = Place {
            rows: vec![7, 8, 9],
            cols: 40,
            paper: [0; 3],
        };
        let mut behind = Behind {
            place,
            ..Behind::default()
        };
        show(&mut behind, bright);
        behind
    }

    fn show(behind: &mut Behind, bright: impl Fn(u16) -> f32) {
        let seen = (0..3).flat_map(|_| (0..40).map(&bright)).collect();
        behind.put(&behind.place.clone(), seen, Instant::now());
    }

    fn stand() -> Stand {
        Stand {
            film: Rect::new(0, 0, 40, 10),
            words: vec![(5, 10, 7), (12, 16, 7)],
            line: Some((2, 38, 8)),
            signs: vec![20],
            gaps: vec![25],
        }
    }

    fn halo(behind: &Behind) -> Halo {
        let mut halo = Halo::default();
        halo.stand(stand());
        halo.follow(behind, Instant::now());
        halo
    }

    /// The alpha in the middle of a block of a cell.
    fn alpha(shade: &Shade, col: u16, row: u16, block: u32) -> f32 {
        let Some(x) = col.checked_sub(shade.cells.x).filter(|x| *x < shade.cells.width) else {
            return 0.0;
        };
        let y = u32::from(row - shade.cells.y) * CELL.1 + block * CELL.1 / 4 + 2;
        let at = (y * shade.size.0 + u32::from(x) * CELL.0 + 5) as usize * 4;
        f32::from(shade.rgba[at + 3]) / 255.0
    }

    #[test]
    fn text_is_readable_on_any_brightness_and_dark_film_stays_clear() {
        for i in 0..=100 {
            let bright = i as f32 / 100.0;
            let shades = halo(&film(|_| bright)).shades(CELL);
            // The terminal blends in linear light.
            let left = |col, row, block| bright * (1.0 - shades.first().map_or(0.0, |s| alpha(s, col, row, block)));
            for (contrast, ink, left) in [
                (TEXT_CONTRAST, WORDS, left(6, 7, 0)),
                (TEXT_CONTRAST, WORDS, left(13, 7, 3)),
                (LINE_CONTRAST, QUIET, left(30, 8, 1)),
            ] {
                let got = (ink + 0.05) / (left + 0.05);
                // Alpha has 255 steps.
                assert!(got >= contrast - 0.03, "{got:.2} on {bright}");
            }
            assert!(bright > 0.06 || shades.is_empty(), "a halo on {bright}");
        }
        // On white it is still not a black bar.
        let white = halo(&film(|_| 1.0)).shades(CELL);
        assert!(white[0].rgba.as_chunks::<4>().0.iter().all(|p| p[3] < 245));
    }

    #[test]
    fn it_climbs_in_steps_and_joins_words_that_stand_close() {
        let shades = halo(&film(|_| 0.5)).shades(CELL);
        let [shade] = &shades[..] else {
            panic!("{} pictures", shades.len())
        };
        let across: Vec<f32> = (2..20).map(|col| alpha(shade, col, 7, 1)).collect();
        assert_eq!(across[0], 0.0);
        assert!(
            across[0] < across[1] && across[1] < across[2] && across[2] < across[3],
            "{across:?}"
        );
        assert!(across[3..14].iter().all(|a| *a == across[3]), "{across:?}");
        assert!(
            across[14] > across[15] && across[15] > 0.0 && across[16] == 0.0,
            "{across:?}"
        );
        // Half as dark above the letters, and nothing over that.
        assert!((alpha(shade, 6, 6, 3) * 2.0 - across[4]).abs() < 0.01);
        assert_eq!(alpha(shade, 6, 6, 2), 0.0);
        // The line keeps to the middle of its cell.
        let line: Vec<bool> = (0..4).map(|block| alpha(shade, 30, 8, block) > 0.0).collect();
        assert_eq!(line, [false, true, true, false]);
        assert!((0..4).all(|block| alpha(shade, 25, 8, block) == 0.0), "a gap is dark");
        assert!(
            (0..4).all(|block| alpha(shade, 20, 8, block) > 0.0),
            "the head sticks out"
        );
        // Towards both ends of the line it goes down in steps to nothing.
        let end: Vec<f32> = (0..4).map(|n| alpha(shade, 37 - n, 8, 1)).collect();
        assert!(
            end[0] == 0.0 && end[1] > 0.0 && end[1] < end[2] && end[2] < end[3],
            "{end:?}"
        );
        let start: Vec<f32> = (0..4).map(|n| alpha(shade, 2 + n, 8, 1)).collect();
        assert_eq!(start, end);
        // A block has one colour, up to its edges.
        let row = &shade.rgba[..shade.size.0 as usize * 4];
        assert!(row.chunks(40).all(|cell| cell.chunks(4).all(|p| p == &cell[..4])));
    }

    #[test]
    fn it_ends_with_the_film() {
        let mut halo = halo(&film(|_| 1.0));
        halo.stand(Stand {
            film: Rect::new(4, 0, 12, 9),
            line: Some((4, 16, 8)),
            words: vec![(4, 16, 7)],
            ..Stand::default()
        });
        let shade = &halo.shades(CELL)[0];
        assert_eq!(shade.cells, Rect::new(4, 6, 12, 3));
        assert_eq!(shade.rgba.len(), (12 * 10 * 3 * 20 * 4) as usize);
    }

    #[test]
    fn a_film_around_the_middle_does_not_make_it_flicker() {
        for middle in [0.07, 0.1, 0.18, 0.3, 0.5, 0.8] {
            let mut behind = film(|_| middle);
            let mut halo = halo(&behind);
            let mut now = Instant::now();
            let mut changes = 0;
            for frame in 0..240u16 {
                now += Duration::from_millis(42);
                // Grain, and a light that wavers by a tenth.
                show(&mut behind, |col| {
                    let grain = f32::from((col * 7 + frame * 13) % 11) / 11.0 - 0.5;
                    let light = if frame % 6 < 3 { 0.05 } else { -0.05 };
                    middle * (1.0 + light + grain * 0.1)
                });
                changes += usize::from(halo.follow(&behind, now));
            }
            // It may take a step or two to settle, and rests from then on.
            assert!(changes <= 4, "{changes} changes in ten seconds around {middle}");
        }
    }

    #[test]
    fn a_cut_counts_at_once_and_a_slow_change_goes_step_by_step() {
        let dark = |halo: &Halo| halo.words[&(7, 5)];
        let mut behind = film(|_| 0.02);
        let mut halo = halo(&behind);
        assert_eq!(dark(&halo), 0);
        let mut now = Instant::now() + Duration::from_millis(40);
        show(&mut behind, |_| 0.9);
        assert!(halo.follow(&behind, now));
        assert_eq!(dark(&halo), STEPS - 1);
        show(&mut behind, |_| 0.02);
        now += Duration::from_millis(40);
        halo.follow(&behind, now);
        assert_eq!(dark(&halo), 0, "the halo stays after the light is gone");
        let mut before = 0;
        for i in 0..100 {
            show(&mut behind, |_| 0.02 + 0.005 * i as f32);
            now += Duration::from_millis(40);
            halo.follow(&behind, now);
            assert!(
                (before..=before + 3).contains(&dark(&halo)),
                "{before} to {}",
                dark(&halo)
            );
            before = dark(&halo);
        }
        assert!(before > 10);
    }

    #[test]
    fn a_film_that_stops_in_the_middle_of_a_change_is_followed_to_its_end() {
        let mut behind = film(|_| 0.02);
        let mut halo = halo(&behind);
        // Behind one word only, so it is no cut.
        show(&mut behind, |col| if (5..10).contains(&col) { 0.4 } else { 0.02 });
        let mut now = Instant::now() + Duration::from_millis(40);
        halo.follow(&behind, now);
        assert!(halo.follows());
        for _ in 0..60 {
            now += Duration::from_millis(50);
            halo.follow(&behind, now);
        }
        assert!(!halo.follows());
        assert_eq!(f32::from(halo.words[&(7, 5)]), need(0.4, WORDS, TEXT_CONTRAST).ceil());
    }

    #[test]
    fn only_a_picture_nobody_measured_is_drawn_again() {
        let mut behind = film(|_| 0.5);
        let place = behind.place.clone();
        assert!(!behind.at(place.clone(), true));
        assert!(!behind.at(place.clone(), false));
        behind.miss();
        assert!(!behind.at(place.clone(), false) && behind.at(place.clone(), true));
        show(&mut behind, |_| 0.5);
        assert!(!behind.at(place.clone(), true));
        let other = Place { cols: 30, ..place };
        assert!(behind.at(other, true) && behind.seen.is_empty());
    }

    #[test]
    fn a_word_that_grows_keeps_its_step_and_one_phrase_has_one() {
        // Half of the word is on a bright place.
        let behind = film(|col| if col < 8 { 0.6 } else { 0.03 });
        let mut halo = halo(&behind);
        assert_eq!(halo.words[&(7, 5)], halo.words[&(7, 9)]);
        // Two cells further on another begins, which belongs to it.
        assert_eq!(halo.words[&(7, 12)], halo.words[&(7, 5)]);
        let step = halo.words[&(7, 5)];
        halo.stand(Stand {
            words: vec![(5, 11, 7)],
            ..stand()
        });
        assert_eq!(halo.words[&(7, 10)], step);
        assert!(!halo.stand(Stand {
            words: vec![(5, 11, 7)],
            ..stand()
        }));
    }

    #[test]
    fn the_brightness_of_a_cell_is_the_same_however_small_the_picture_is_sent() {
        let target = Target {
            width: 200,
            height: 100,
            place: crate::kitty::Placement {
                col: 1,
                row: 1,
                x_off: 5,
                y_off: 10,
            },
            cell: CELL,
            visible: true,
        };
        let place = Place {
            rows: vec![0, 2, 6],
            cols: 23,
            paper: [255; 3],
        };
        // White on the left half, black on the right.
        let picture = |w: u32, h: u32| -> Vec<u8> {
            (0..w * h)
                .flat_map(|i| if i % w < w / 2 { [255; 4] } else { [0; 4] })
                .collect()
        };
        let whole = place.measure(&picture(200, 100), (200, 100), &target);
        assert_eq!(whole, place.measure(&picture(100, 50), (100, 50), &target));
        let row = |i: usize| &whole[i * 23..(i + 1) * 23];
        // Beside and above the picture the terminal shows.
        assert!(row(0).iter().all(|v| *v == 1.0));
        assert_eq!((row(1)[0], row(1)[5], row(1)[15], row(1)[22]), (1.0, 1.0, 0.0, 1.0));
        // A cell the picture covers in part counts as what shows in it.
        assert!(row(2)[15] == 1.0 && row(1)[21] == 1.0);
        // A sparkle is not the brightness of a cell.
        let mut dark = vec![0; 200 * 100 * 4];
        dark[(37 * 200 + 57) * 4..][..4].fill(255);
        assert_eq!(place.measure(&dark, (200, 100), &target)[23 + 6], 0.0);
    }

    #[test]
    fn hidden_controls_measure_seldom() {
        let mut behind = film(|_| 0.5);
        let last = behind.last.unwrap();
        assert!(behind.due(last + Duration::from_millis(40)).is_none());
        assert!(behind.due(last + SELDOM).is_some());
        behind.shown = true;
        assert!(behind.due(last + Duration::from_millis(1)).is_some());
        // What was measured for another place is not taken.
        let count = behind.count;
        behind.put(&Place::default(), Vec::new(), last);
        assert_eq!(behind.count, count);
    }
}
