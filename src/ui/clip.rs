//! The view a clip is cut in: its two ends, the strip under them and its keys.

use ratatui::layout::Rect;

use super::controls::{short_lang, status_note};
use super::menu::hint_spans;
use super::palette::Role;
use super::{Glyph, Hit, Item, Layout, MEASURE, Part, Spans, blank, push};
use crate::app::App;
use crate::term::Size;
use crate::text::{clock, fit, width};

/// Where the pictures of a clip go, in pixels: x, y, width, height.
#[derive(Clone, Debug, Default)]
pub struct ClipPlace {
    pub ends: [(u32, u32, u32, u32); 2],
    pub strip: (u32, u32, u32, u32),
    /// One of the small pictures in the strip.
    pub small: (u32, u32),
    /// The line under the strip, in cells.
    pub line: Rect,
}

impl ClipPlace {
    /// How many small pictures the strip holds.
    pub fn fits(&self) -> f64 {
        f64::from(self.strip.2) / f64::from(self.small.0.max(1))
    }
}

/// Whether two pictures and a line have room.
pub fn clip_fits(s: Size) -> bool {
    s.cols >= 40 && s.rows >= 12
}

const ENDS: [&str; 2] = ["Start", "End"];

/// The first and the last picture of a clip side by side with what is said
/// there, and under them the film around it: small pictures, a line from end to
/// end, and the times.
pub(super) fn layout_clip(app: &App, clip: &crate::clip::Clip, l: &mut Layout, aspect: f64, g: &Glyph) {
    let s = app.ui.size;
    let (cols, rows, cw, ch) = (s.cols, s.rows, s.cell_w(), s.cell_h());
    if !clip_fits(s) {
        let text = fit("Esc back", usize::from(cols), g.ell);
        push(&mut l.items, 0, 0, hint_spans(&text), None, true);
        return;
    }
    let half = (cols - 7) / 2;
    let w = (cols - 4).min(MEASURE);
    // Five small pictures and more, as far as their height stays of use.
    let tall = f64::from(u32::from(w) * cw) / 5.0 / aspect / f64::from(ch);
    let roomy = rows >= 30;
    let strip = (tall as u16).clamp(2, if roomy { 7 } else { 3 });
    let (air, more) = (u16::from(roomy), 1 + u16::from(roomy));
    let text = 5 + 4 * air + 2 * more;
    let width_px = u32::from(half) * cw;
    let most = u32::from(rows.saturating_sub(text + strip + 2 * air).max(1)) * ch;
    let (mut pw, mut ph) = (width_px, (f64::from(width_px) / aspect).round() as u32);
    if ph > most {
        (pw, ph) = ((f64::from(most) * aspect).round() as u32, most);
    }
    // Whole cells across, so that text and pictures share their left edges.
    // An end the clip plays over runs through the times between the two.
    let times = clip.ends.map(|time| crate::timeline::timestamp(time).len());
    let (named, least, gap) = clip_heads(times[0].max(times[1]), cols);
    let wide = (pw.div_ceil(cw) as u16).min(half).max(least);
    let picture = ph.div_ceil(ch) as u16;
    let top = (rows - (text + picture + strip).min(rows)) / 2;
    let left = (cols - (2 * wide + gap).min(cols)) / 2;
    let x = (cols - w) / 2;
    let mut place = ClipPlace::default();
    let under = top + 1 + air;
    let delay = app.subtitle_delay();
    for end in 0..2 {
        let at = left + end as u16 * (wide + gap);
        let chosen = clip.end == end;
        let (name, time) = match chosen {
            true => (Role::Title, Role::Heading),
            false => (Role::Muted, Role::Muted),
        };
        // An end the clip plays over gives its place to the time that runs.
        let running = app.media.time.filter(|_| clip.playing && chosen);
        let title = if running.is_some() { "Play" } else { ENDS[end] };
        let shown = running.map_or(clip.ends[end], |now| now.clamp(clip.ends[0], clip.ends[1]));
        let title = if named { format!("{title}  ") } else { String::new() };
        let mut head = vec![(title, name), (crate::timeline::timestamp(shown), time)];
        head.insert(0, (if chosen { g.edge } else { " " }.into(), Role::Accent));
        head.insert(1, (" ".into(), Role::Text));
        push(&mut l.items, at, top, head, Some(Hit::ClipEnd(end)), true);
        place.ends[end] = (u32::from(at) * cw, u32::from(under) * ch, pw.max(2), ph.max(2));
        l.items.push(Item {
            rect: Rect::new(at, under, wide, picture),
            spans: Vec::new(),
            hit: Some(Hit::ClipEnd(end)),
            panel: false,
        });
        // A picture that plays has its captions in it.
        let lines = app.clip_has_lines().then_some(&app.nav.transcript);
        let said = lines.map_or(Vec::new(), |lines| lines.spoken(clip.moment(end) - delay));
        let said = said.iter().map(|cue| cue.text.as_str()).collect::<Vec<_>>().join("  ");
        if !said.is_empty() && clip.captions && !(clip.playing && chosen) {
            let role = if chosen { Role::Text } else { Role::Muted };
            let y = under + picture + air;
            push(
                &mut l.items,
                at,
                y,
                vec![(fit(&said, wide.into(), g.ell), role)],
                None,
                true,
            );
        }
    }
    if clip.playing {
        l.set_video(s, place.ends[clip.end]);
    }
    // The strip, and the line from one end to the other.
    let y = under + picture + air + 1 + more;
    let line = Rect::new(x, y + strip + air, w, 1);
    place.strip = (
        u32::from(x) * cw,
        u32::from(y) * ch,
        u32::from(w) * cw,
        u32::from(strip) * ch,
    );
    place.small = (
        ((f64::from(place.strip.3) * aspect) as u32).clamp(4, place.strip.2),
        place.strip.3,
    );
    place.line = line;
    let (window, fits) = (clip.window, place.fits());
    let column = |time: f64| x + window.column(time, w.into(), fits) as u16;
    let (a, b) = (
        column(clip.ends[0]),
        column(clip.ends[1]).max(column(clip.ends[0]) + 1).min(x + w - 1),
    );
    let run = |from: u16, to: u16, glyph: char, role: Role| (glyph.to_string().repeat((to - from).into()), role);
    let line_spans = vec![
        run(x, a, g.parts[2], Role::Line(Part::Rest)),
        run(a, b, g.parts[0], Role::Line(Part::Played)),
        run(b, x + w, g.parts[2], Role::Line(Part::Rest)),
    ];
    push(&mut l.items, x, line.y, line_spans, None, true);
    l.items.push(Item {
        rect: Rect::new(x, y, w, strip + air + 1),
        spans: Vec::new(),
        hit: Some(Hit::ClipStrip),
        panel: false,
    });
    for (end, at) in [(1 - clip.end, [a, b][1 - clip.end]), (clip.end, [a, b][clip.end])] {
        let role = if clip.end == end { Role::Head } else { Role::Muted };
        for row in y..=line.y {
            push(&mut l.items, at, row, vec![(g.post.into(), role)], None, false);
        }
    }
    if let Some(now) = app.media.time.filter(|_| clip.playing) {
        let at = column(now).clamp(a, b);
        for row in y..=line.y {
            push(&mut l.items, at, row, vec![(g.stem.into(), Role::Chosen)], None, false);
        }
    }
    layout_clip_times(clip, l, line, [a, b], fits);
    layout_clip_foot(app, clip, l, Rect::new(x, line.y + 1 + more + air, w, 1), g);
    if !app.palette().own {
        ground(l, &place, s);
    }
    l.clip = Some(place);
}

/// How the times over the two pictures of a clip fit side by side, `time` of
/// them wide: whether each has its name, the least width of a column, and the
/// gap between the two.
fn clip_heads(time: usize, cols: u16) -> (bool, u16, u16) {
    let bare = 2 + time as u16;
    let named = (bare + "Start  ".len() as u16).max(18);
    match 2 * named + 3 <= cols {
        true => (true, named, 3),
        false => (false, bare, 3),
    }
}

/// Under the line: the times of both ends with the length between them, and
/// those of the strip at its edges.
fn layout_clip_times(clip: &crate::clip::Clip, l: &mut Layout, line: Rect, at: [u16; 2], fits: f64) {
    let y = line.y + 1;
    let times = clip.ends.map(crate::timeline::timestamp);
    let long = match clip.length() {
        long if long < 60.0 => format!("{long:.3} s"),
        long => crate::timeline::timestamp(long),
    };
    let wide = |text: &str| text.len() as u16;
    let role = |end: usize| if clip.end == end { Role::Heading } else { Role::Muted };
    let inside = at[1] - at[0] + 1;
    let both = wide(&times[0]) + wide(&times[1]) + 2;
    let mut taken: Vec<(u16, u16)> = Vec::new();
    let mut put = |l: &mut Layout, x: u16, text: String, role: Role| {
        let x = x.clamp(line.x, line.right().saturating_sub(wide(&text)));
        let end = x + wide(&text);
        if taken.iter().any(|(from, to)| x < to + 2 && *from < end + 2) {
            return false;
        }
        taken.push((x, end));
        push(&mut l.items, x, y, vec![(text, role)], None, true);
        true
    };
    // Within the clip, or on both sides of a short one.
    let (first, second) = if inside >= both {
        (at[0], at[1] + 1 - wide(&times[1]))
    } else {
        (at[0].saturating_sub(wide(&times[0]) + 1), at[1] + 2)
    };
    let after = second + wide(&times[1]) + 2;
    let [start, end] = times;
    // The chosen end comes first where there is no room for both.
    let ends = [(first, start, role(0)), (second, end, role(1))];
    let order = if clip.end == 0 { [0, 1] } else { [1, 0] };
    for i in order {
        let (x, text, role) = ends[i].clone();
        put(l, x, text, role);
    }
    // The length between them, or after them.
    let middle = at[0] + inside.saturating_sub(wide(&long)) / 2;
    let fits_between = inside >= wide(&long) + 2 && put(l, middle, long.clone(), Role::Text);
    if !fits_between {
        put(l, after, long, Role::Text);
    }
    let edges = (clip.window.start, clip.window.start + clip.window.span(fits));
    put(l, line.x, clock(edges.0), Role::Muted);
    put(l, line.right(), clock(edges.1.min(clip.film)), Role::Muted);
}

/// The keys, and what becomes of the clip. A message takes their place.
fn layout_clip_foot(app: &App, clip: &crate::clip::Clip, l: &mut Layout, r: Rect, g: &Glyph) {
    let mut whole = usize::from(r.width);
    if let Some(note) = status_note(app, g) {
        // A file on its way stays in sight beside a message, too.
        if let Some(text) = app.saving_badge() {
            let w = width(&text);
            whole = whole.saturating_sub(w + 2);
            push(
                &mut l.items,
                r.right() - w as u16,
                r.y,
                vec![(text, Role::Accent)],
                None,
                true,
            );
        }
        push(
            &mut l.items,
            r.x,
            r.y,
            vec![(fit(&note.text, whole, g.ell), note.role)],
            None,
            true,
        );
        return;
    }
    let play = if clip.playing { "Space stop" } else { "Space play" };
    let mut keys = vec![
        "h l frame",
        "H L second",
        "Tab other end",
        play,
        "s subtitles",
        "y Y copy times",
        "Enter save",
        "Esc back",
    ];
    let chosen = app.clip_slot().and_then(|slot| app.media.track(slot));
    if chosen.is_none() {
        keys.retain(|key| !key.starts_with("s "));
    }
    // A file on its way stays in sight, whatever keys that takes.
    let badge = app.saving_badge();
    // A tall window has a second row for them. In a low one, what it can best
    // do without goes first.
    let mut r = r;
    if width(&keys.join("  ")) > whole && app.ui.size.rows >= 30 {
        let first = (1..keys.len()).rev().find(|n| width(&keys[..*n].join("  ")) <= whole);
        let rest = keys.split_off(first.unwrap_or(keys.len()));
        push(&mut l.items, r.x, r.y, hint_spans(&keys.join("  ")), None, true);
        (keys, r.y) = (rest, r.y + 1);
    }
    for spare in [
        "y Y copy times",
        "s subtitles",
        "H L second",
        "Tab other end",
        "h l frame",
        play,
    ] {
        let kept = badge.as_ref().map_or(0, |text| width(text) + 5);
        if width(&keys.join("  ")) + kept <= whole {
            break;
        }
        keys.retain(|key| *key != spare);
    }
    let x = push(&mut l.items, r.x, r.y, hint_spans(&keys.join("  ")), None, true);
    let mut facts: Spans = Vec::new();
    if let Some(text) = badge {
        facts.push((text, Role::Accent));
    }
    // The keys end in the two spaces that keep the facts apart from them.
    let room = usize::from(r.right().saturating_sub(x));
    if let Some(track) = chosen {
        let name = if clip.captions {
            short_lang(track.id, &track.lang, &track.title, g.ell)
        } else {
            "off".into()
        };
        let gap = if facts.is_empty() { "" } else { "   " };
        let subs = [(format!("{gap}subs "), Role::Accent), (name, Role::Text)];
        let wide = |spans: &[(String, Role)]| spans.iter().map(|(text, _)| width(text)).sum::<usize>();
        if wide(&facts) + wide(&subs) + 3 <= room {
            facts.extend(subs);
        }
    }
    let used = facts.iter().map(|(text, _)| width(text)).sum::<usize>() + 3;
    if room < used {
        return;
    }
    // The name it gets by itself is told when it is saved.
    let named = !clip.typed.0.is_empty() && room >= used + 16;
    if let Some(file) = app.clip_file().filter(|_| named) {
        let name = crate::save::shown(&file, room - used, g.ell);
        facts.push((format!("   {name}"), Role::Muted));
    }
    let wide = facts.iter().map(|(text, _)| width(text) as u16).sum::<u16>();
    push(&mut l.items, r.right() - wide, r.y, facts, None, true);
}

/// A theme's own background behind everything but the pictures.
fn ground(l: &mut Layout, place: &ClipPlace, s: Size) {
    let (cw, ch) = (s.cell_w(), s.cell_h());
    let cells = |(x, y, w, h): (u32, u32, u32, u32)| {
        let (left, top) = (x / cw, y / ch);
        let (right, bottom) = ((x + w).div_ceil(cw), (y + h).div_ceil(ch));
        Rect::new(left as u16, top as u16, (right - left) as u16, (bottom - top) as u16)
    };
    let free = [place.ends[0], place.ends[1], place.strip].map(cells);
    let mut rows = Vec::new();
    for y in 0..s.rows {
        let mut x = 0;
        for rect in free.iter().filter(|rect| (rect.y..rect.bottom()).contains(&y)) {
            rows.push(blank(Rect::new(x, y, rect.x.saturating_sub(x), 1)));
            x = rect.right();
        }
        rows.push(blank(Rect::new(x, y, s.cols.saturating_sub(x), 1)));
    }
    rows.append(&mut l.items);
    l.items = rows;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_times_of_a_clip_fit_the_smallest_window() {
        for time in ["0:10.000", "1:23:45.678", "10:23:45.678"] {
            for cols in 40..60 {
                let (named, least, gap) = clip_heads(time.len(), cols);
                assert!(2 * least + gap <= cols, "{time} in {cols}");
                let head = 2 + time.len() + if named { 7 } else { 0 };
                assert!(head <= least.into(), "{time} in {cols}");
            }
        }
        assert_eq!(clip_heads(8, 40), (true, 18, 3));
    }
}
