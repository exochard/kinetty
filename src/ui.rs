//! Layout and drawing. [`layout`] turns state into a list of positioned
//! items; [`draw`] paints exactly that list and [`Layout::hit`] answers mouse
//! clicks from it, so what is drawn is what is clickable.

use std::time::Instant;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color as TColor, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};

use crate::actions::{ACTIONS, ActionId};
use crate::app::{App, MenuKind, Tone};
use crate::config::{Color, Controls, Glyphs, Palette, Rgb, TimeFormat, mix};
use crate::engine::{Slot, TrackKind};
use crate::kitty::Placement;
use crate::term::Size;
use crate::text::{clock, fit, letters, width};

#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    Button(ActionId),
    Timeline,
    Skip,
    MenuRow(usize),
    MenuBack,
    Panel,
    Video,
}

/// What a cell of the ruler belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Played,
    Buffered,
    Rest,
    Loop,
}

/// Colour roles; the theme maps them to colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// The colour of a theme, on the panel and on the row under the cursor.
    Swatch(Color),
    RowSwatch(Color),
    /// The cells beside the picture.
    Matte,
    Text,
    Muted,
    Accent,
    /// The first row of a panel, the name of a group of rows, and what a
    /// search found in a line.
    Title,
    Heading,
    Match,
    /// The row under the cursor, and the edge and words that stand out on it.
    Row,
    RowAccent,
    RowDanger,
    RowMatch,
    /// Waiting for data, or a doubtful state.
    Warning,
    Danger,
    /// The state at the left end of the status line. A pause looks like a mark.
    Plays,
    Waits,
    /// The line between the picture and a panel.
    Edge,
    /// The ruler: its cells, a line a search found, the same under a letter,
    /// the line under the cursor, the letter of a mark, and the play head.
    Ruler(Part),
    Found(Part),
    FoundUnder(Part),
    Chosen(Part),
    Mark,
    Head,
}

type Spans = Vec<(String, Role)>;

#[derive(Clone, Debug)]
pub struct Item {
    pub rect: Rect,
    pub spans: Vec<(String, Role)>,
    pub hit: Option<Hit>,
    /// Paint the panel colour under this item.
    pub panel: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub items: Vec<Item>,
    /// Video rectangle in pixels: x, y, width, height.
    pub video_px: (u32, u32, u32, u32),
    pub bar: Option<Rect>,
    /// The time over the ruler, and the column it is for.
    pub hover_tip: Option<(Rect, u16)>,
    controls_top: Option<u32>,
    /// Where the picture over that time begins.
    preview_top: Option<u32>,
    pub menu: Option<Rect>,
    /// First visible row of the open panel, and how many it has room for.
    pub menu_first: usize,
    menu_rows: usize,
    pub video_cells: Option<Rect>,
    /// Cells around the picture that it leaves free, wholly or in part.
    matte: Vec<Rect>,
}

impl Layout {
    /// mpv positions text relative to the picture, with 100 at the bottom.
    /// `free` is what it leaves below the text by itself, in the same measure.
    pub fn subtitle_position(&self, free: u32) -> u32 {
        let (_, y, _, height) = self.video_px;
        let Some(top) = self.preview_top.or(self.controls_top) else {
            return 100;
        };
        if height == 0 {
            return 100;
        }
        (top.saturating_sub(y).min(height) * 100 / height + free).min(100)
    }

    pub fn menu_body(&self) -> usize {
        self.menu_rows.max(1)
    }

    /// Topmost item under a cell.
    pub fn hit(&self, col: u16, row: u16) -> Option<Hit> {
        self.items
            .iter()
            .rev()
            .filter(|i| i.hit.is_some())
            .find(|i| {
                col >= i.rect.x && col < i.rect.x + i.rect.width && row >= i.rect.y && row < i.rect.y + i.rect.height
            })
            .and_then(|i| i.hit.clone())
            .or_else(|| {
                let v = self.video_cells?;
                (col >= v.x && col < v.x + v.width && row >= v.y && row < v.y + v.height).then_some(Hit::Video)
            })
    }

    /// Media time under a column of the timeline bar.
    pub fn time_at(&self, col: u16, duration: Option<f64>) -> Option<f64> {
        let bar = self.bar?;
        let d = duration?;
        if bar.width < 2 {
            return None;
        }
        let x = col.clamp(bar.x, bar.x + bar.width - 1) - bar.x;
        Some(crate::timeline::time_at(x.into(), bar.width.into(), d))
    }
}

// The cell rectangle of the video, kept beside the pixel one for hit tests.
impl Layout {
    fn set_video(&mut self, size: Size, area: Rect, px: (u32, u32, u32, u32)) {
        self.video_px = px;
        let (cw, ch) = (size.cell_w(), size.cell_h());
        // The cells the picture covers whole, and what is left on each side.
        let left = (px.0.div_ceil(cw) as u16).clamp(area.x, area.right());
        let right = (((px.0 + px.2) / cw) as u16).clamp(left, area.right());
        let top = (px.1.div_ceil(ch) as u16).clamp(area.y, area.bottom());
        let bottom = (((px.1 + px.3) / ch) as u16).clamp(top, area.bottom());
        self.matte = vec![
            Rect::new(area.x, area.y, area.width, top - area.y),
            Rect::new(area.x, bottom, area.width, area.bottom() - bottom),
            Rect::new(area.x, top, left - area.x, bottom - top),
            Rect::new(right, top, area.right() - right, bottom - top),
        ];
        self.video_cells = Some(Rect::new(
            (px.0 / cw) as u16,
            (px.1 / ch) as u16,
            px.2.div_ceil(cw) as u16,
            px.3.div_ceil(ch) as u16,
        ));
    }
}

struct Glyph {
    /// On the ruler: the start of a chapter, a line that was found, and the
    /// line under the cursor. Where no colour tells them apart, also the play
    /// head, and what has played, what is buffered and the rest.
    chapter: char,
    head: char,
    parts: [char; 3],
    line: char,
    chosen: char,
    split: &'static str,
    /// Left edge of the row under the cursor.
    edge: &'static str,
    ell: bool,
}

const UNICODE: Glyph = Glyph {
    chapter: '▏',
    head: '█',
    parts: ['━', '─', '┄'],
    line: '•',
    chosen: '▾',
    split: "│",
    edge: "▎",
    ell: false,
};

const ASCII: Glyph = Glyph {
    chapter: '|',
    head: '#',
    parts: ['=', '-', '.'],
    line: '*',
    chosen: 'v',
    split: "|",
    edge: ">",
    ell: true,
};

/// Interface text in the characters the viewer chose. Titles and dialogue
/// keep their own.
fn own(g: &Glyph, text: String) -> String {
    if !g.ell || text.is_ascii() {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '·' | '–' | '—' => out.push('-'),
            '×' => out.push('x'),
            '…' => out.push_str("..."),
            '←' => out.push_str("<-"),
            '→' => out.push_str("->"),
            '↑' => out.push_str("Up"),
            '↓' => out.push_str("Down"),
            '‹' => out.push('<'),
            '›' => out.push('>'),
            c => out.push(c),
        }
    }
    out
}

fn glyphs(app: &App) -> &'static Glyph {
    match app.settings.ui.glyphs {
        Glyphs::Unicode => &UNICODE,
        Glyphs::Ascii => &ASCII,
    }
}

/// The picture in a rectangle of cells. Reaching the last column or row, it
/// also takes the pixels left over there.
fn video_rect(s: Size, area: Rect, fill: bool, aspect: f64) -> (u32, u32, u32, u32) {
    let (cw, ch) = (s.cell_w(), s.cell_h());
    let (left, top) = (u32::from(area.x) * cw, u32::from(area.y) * ch);
    let edge = |end: u16, last: u16, cell: u32, all: u32| if end >= last { all } else { u32::from(end) * cell };
    let avail_w = edge(area.right(), s.cols, cw, s.px_w).saturating_sub(left);
    let avail_h = edge(area.bottom(), s.rows, ch, s.px_h).saturating_sub(top);
    if fill || avail_w == 0 || avail_h == 0 {
        return (left, top, avail_w, avail_h);
    }
    let (mut w, mut h) = (avail_w, (f64::from(avail_w) / aspect).round() as u32);
    if h > avail_h {
        h = avail_h;
        w = ((f64::from(h) * aspect).round() as u32).min(avail_w);
    }
    (left + (avail_w - w) / 2, top + (avail_h - h) / 2, w, h)
}

/// Share the screen between the picture and an open panel: side by side where
/// there is room for both, else one above the other.
fn split(cols: u16, rows: u16, want: u16, tall: u16) -> (Rect, Rect) {
    if cols >= 100 {
        let w = want.min(cols / 2);
        return (Rect::new(0, 0, cols - w - 1, rows), Rect::new(cols - w, 0, w, rows));
    }
    // A picture of a few rows says nothing; the panel takes them.
    let h = tall.min(if rows < 12 { rows } else { rows * 2 / 3 });
    let top = if rows - h < 3 { 0 } else { rows - h };
    (Rect::new(0, 0, cols, top), Rect::new(0, top, cols, rows - top))
}

pub fn pixel_place(size: Size, x: u32, y: u32) -> Placement {
    let (cw, ch) = (size.cell_w(), size.cell_h());
    Placement {
        col: (x / cw) as u16,
        row: (y / ch) as u16,
        x_off: x % cw,
        y_off: y % ch,
    }
}

fn push(items: &mut Vec<Item>, x: u16, y: u16, spans: Vec<(String, Role)>, hit: Option<Hit>, panel: bool) -> u16 {
    let w: usize = spans.iter().map(|(s, _)| width(s)).sum();
    items.push(Item {
        rect: Rect::new(x, y, w as u16, 1),
        spans,
        hit,
        panel,
    });
    x + w as u16
}

fn time_label(app: &App, t: f64) -> (String, String) {
    let dur = app.media.duration;
    let left = clock(t);
    let right = match (app.settings.ui.time, dur) {
        (TimeFormat::ElapsedRemaining, Some(d)) => format!("-{}", clock((d - t).max(0.0))),
        (_, Some(d)) => clock(d),
        (_, None) => String::new(),
    };
    (left, right)
}

fn prompt_spans(ed: &crate::command::Editor, cols: usize, ascii: bool, searching: bool) -> Spans {
    let split = ed.text.char_indices().nth(ed.cursor).map_or(ed.text.len(), |(i, _)| i);
    let (before, after) = ed.text.split_at(split);
    // Keep the insertion point visible, including after double-width text.
    let mut room = cols.saturating_sub(2);
    let mut start = before.len();
    for (letter, wide) in letters(before).rev() {
        if wide > room {
            break;
        }
        room -= wide;
        start -= letter.len();
    }
    vec![
        ((if searching { "/" } else { ":" }).into(), Role::Accent),
        (before[start..].into(), Role::Text),
        (if ascii { "|" } else { "█" }.into(), Role::Accent),
        (fit(after, room, ascii), Role::Text),
    ]
}

pub fn layout(app: &App, now: Instant) -> Layout {
    let s = app.ui.size;
    let g = glyphs(app);
    let mut l = Layout::default();
    let (cols, rows) = (s.cols, s.rows);
    let aspect = app.media.aspect().unwrap_or(16.0 / 9.0);
    // Without colour the cells of the status rows cannot cover a picture.
    let under = if app.ui.no_color && rows >= 6 { 2 } else { 0 };
    let whole = Rect::new(0, 0, cols, rows - under);
    l.set_video(s, whole, video_rect(s, whole, app.ui.full_terminal, aspect));
    if cols < 10 || rows < 2 {
        return l;
    }
    let visible = app.controls_visible(now);
    let t = app.shown_time().unwrap_or(0.0);
    let status_y = rows - 1;
    let ruler =
        (visible && rows >= 6 && (app.settings.ui.timeline || app.ui.precision.is_some()) && app.media.can_seek())
            .then_some(rows - 2);
    let body = ruler.unwrap_or(status_y);
    if let Some(y) = ruler {
        let bar = Rect::new(0, y, cols, 1);
        l.bar = Some(bar);
        l.items.push(Item {
            rect: bar,
            spans: ruler_spans(app, cols.into(), t, g),
            hit: Some(Hit::Timeline),
            panel: true,
        });
        layout_tip(app, &mut l, bar);
    }

    let note = status_note(app, g);
    if visible || app.ui.prompt.is_some() || note.is_some() {
        l.controls_top = Some(u32::from(body) * s.cell_h());
    }
    if let Some(ed) = &app.ui.prompt {
        l.items.push(blank(Rect::new(0, status_y, cols, 1)));
        layout_prompt(app, &mut l, ed, status_y, g);
    } else if visible {
        l.items.push(blank(Rect::new(0, status_y, cols, 1)));
        layout_status(app, &mut l, t, status_y, note, g);
    } else if let Some(note) = note {
        // Over a playing picture only the words take cells.
        let text = format!(" {} ", fit(&note.text, (cols - 2).into(), g.ell));
        push(&mut l.items, 0, status_y, vec![(text, note.role)], None, true);
    }
    if let Some(menu) = app.ui.menus.last() {
        layout_menu(app, menu, &mut l, body);
    }
    l
}

fn blank(rect: Rect) -> Item {
    Item {
        rect,
        spans: Vec::new(),
        hit: None,
        panel: true,
    }
}

/// What stands beside the title for a moment, or in its place: a pending
/// prefix or a message.
struct Note {
    text: String,
    /// What is left of it in a narrow row, so that the title keeps a part.
    short: Option<String>,
    role: Role,
}

impl Note {
    fn new(text: String, role: Role) -> Self {
        Self {
            text,
            short: None,
            role,
        }
    }
}

fn status_note(app: &App, g: &Glyph) -> Option<Note> {
    use crate::navigation::Prefix;
    if let Some(prefix) = &app.nav.prefix {
        let text = match prefix {
            Prefix::Count(n) => n.to_string(),
            Prefix::Beginning => "g".into(),
            Prefix::Repeat => "@".into(),
        };
        return Some(Note::new(text, Role::Accent));
    }
    let m = app.ui.message.as_ref()?;
    let role = match m.tone {
        // Without its colour an error stands out like a row under the cursor.
        Tone::Error if app.ui.no_color => Role::RowDanger,
        Tone::Error => Role::Danger,
        _ => Role::Text,
    };
    Some(Note {
        text: own(g, m.text.clone()),
        short: m.short.clone().map(|text| own(g, text)),
        role,
    })
}

/// Why nothing moves.
fn waits_for(app: &App) -> &'static str {
    if !app.media.ready() {
        "opening"
    } else if app.media.seeking.is_some() {
        "seeking"
    } else {
        "buffering"
    }
}

/// The key that skips the part that plays, and what it skips.
pub fn skip_offer(app: &App) -> Option<[String; 2]> {
    let skip = app.active_skip().filter(|_| app.media.can_seek())?;
    let keys = app.settings.keys.keys_for(ActionId::Skip);
    let key = keys.first().map(|k| own(glyphs(app), key_label(k)) + " ");
    let key = key.unwrap_or_default();
    Some([format!("{key}{}", skip.label.to_lowercase()), format!("{key}skip")])
}

/// One row: the state, the clock, what plays, and what differs from normal.
fn layout_status(app: &App, l: &mut Layout, t: f64, y: u16, note: Option<Note>, g: &Glyph) {
    let cols = app.ui.size.cols;
    if let Some(p) = app.ui.precision.filter(|_| note.is_none()) {
        // The status line belongs to the place that is looked for.
        let mut spans: Vec<(String, Role)> = vec![(" SEEK  ".into(), Role::Mark)];
        let at = crate::timeline::timestamp(p.cursor);
        let of = format!("/{}", clock(app.media.duration.unwrap_or(0.0)));
        let zoom = own(g, format!("{}×", p.zoom));
        let room = usize::from(cols).saturating_sub(7);
        // The zoom says more here than the length, which the timeline shows.
        let place = [&of, ""].map(|of| format!(" {at}{of}  zoom {zoom}  "));
        let place = place.iter().find(|place| width(place.trim_end()) <= room);
        spans.push((place.map_or_else(|| format!(" {at}  "), String::clone), Role::Text));
        let used: usize = spans.iter().map(|(text, _)| width(text)).sum();
        let keys = "h l move  j k zoom  , . frame  Enter seek  Esc back";
        spans.extend(hint_spans(&fit(
            keys,
            usize::from(cols).saturating_sub(used + 1),
            g.ell,
        )));
        push(&mut l.items, 0, y, spans, None, true);
        return;
    }
    let (state, tone) = if app.ui.waiting {
        ("WAIT", Role::Waits)
    } else if app.media.paused {
        ("PAUSE", Role::Mark)
    } else {
        ("PLAY", Role::Plays)
    };
    let pause = Some(Hit::Button(ActionId::TogglePause));
    let mut x = push(&mut l.items, 0, y, vec![(format!(" {state:<5} "), tone)], pause, true);
    let time = match (app.media.can_seek(), app.media.duration) {
        (true, Some(d)) => {
            let (left, right) = time_label(app, t);
            // Of the seconds beside it, so that the two agree.
            let part = (t.floor() / d.floor().max(1.0) * 100.0).clamp(0.0, 100.0);
            let whole = format!(" {left}/{right} {part:.0}%");
            let both = format!(" {left}/{right}");
            [whole, both]
                .into_iter()
                .find(|text| usize::from(x) + width(text) < cols.into())
                .unwrap_or_else(|| format!(" {left}"))
        }
        _ if app.media.ready() && app.media.duration.is_none() => " live".into(),
        _ => format!(" {}", clock(t)),
    };
    x = push(&mut l.items, x, y, vec![(time, Role::Text)], None, true) + 2;

    let mut right: Vec<(String, Role, Option<Hit>)> = Vec::new();
    if app.nav.loop_start.is_some() {
        let text = if app.nav.loop_end.is_some() { "loop" } else { "loop A" };
        right.push((text.into(), Role::Accent, Some(Hit::Button(ActionId::Loop))));
    }
    if app.media.mute {
        right.push(("muted".into(), Role::Accent, Some(Hit::Button(ActionId::Mute))));
    } else if (app.volume() - 100.0).abs() > 0.5 {
        right.push((format!("vol {:.0}", app.volume()), Role::Text, None));
    }
    if (app.speed() - 1.0).abs() > 0.001 {
        let text = own(g, format!("{:.2}×", app.speed()));
        right.push((text, Role::Text, Some(Hit::Button(ActionId::SpeedReset))));
    }
    let states = right.len();
    let tracks = Some(Hit::Button(ActionId::Tracks));
    let name = |slot| {
        let track = app.media.track(slot)?;
        Some(short_lang(track.id, &track.lang, &track.title))
    };
    let audio = app.media.tracks.iter().filter(|t| t.kind == TrackKind::Audio);
    if audio.clone().count() > 1 || audio.clone().any(|t| !t.lang.is_empty()) {
        let text = name(Slot::Audio).unwrap_or_else(|| "off".into());
        right.push((format!("audio {text}"), Role::Muted, tracks.clone()));
    }
    if app.media.tracks.iter().any(|t| t.kind == TrackKind::Sub) {
        let shown: Vec<String> = [Slot::Subtitles, Slot::Second].into_iter().filter_map(name).collect();
        let mut text = if shown.is_empty() {
            "off".into()
        } else {
            shown.join("+")
        };
        let delay = app.subtitle_delay();
        if delay != 0.0 {
            text += &format!(" {}", crate::text::seconds(delay));
        }
        right.push((format!("subs {text}"), Role::Muted, tracks));
    }
    // The time comes first, then the title, a part to skip and a message. What
    // does not fit goes: the languages, words of the offer, and for a message
    // the rest. A long title makes do with half of the row.
    let title = app.display_title();
    let want = match &note {
        Some(note) => width(&note.text),
        None => width(&title).min(usize::from(cols / 2)),
    };
    let wide = |right: &[(String, Role, Option<Hit>)]| right.iter().map(|(t, ..)| width(t) + 2).sum::<usize>();
    let chip = |offer: &str| if offer.is_empty() { 0 } else { width(offer) + 2 };
    let [mut offer, short] = skip_offer(app).map_or([String::new(), String::new()], |words| {
        words.map(|text| format!(" {text} "))
    });
    // Two cells before what stands at the right.
    let apart = |right: &[_]| if right.is_empty() { 0 } else { 2 };
    let fits = |right: &[_], offer: &str, more: usize| {
        usize::from(x) + more + chip(offer) + apart(right) + wide(right) <= usize::from(cols)
    };
    // One that has no room even alone takes none from the others.
    if !fits(&[], &short, if note.is_some() { want } else { 0 }) {
        offer.clear();
    }
    while right.len() > states && !fits(&right, &offer, want) {
        right.pop();
    }
    if !offer.is_empty() && !fits(&right, &offer, want) {
        offer = short;
    }
    let must = if note.is_some() { want } else { 0 };
    while !fits(&right, &offer, must) && right.pop().is_some() {}
    let mut rx = cols - wide(&right) as u16;
    let room = usize::from(rx.saturating_sub(x)).saturating_sub(apart(&right) + chip(&offer));
    let waits = || Note {
        short: Some(waits_for(app).into()),
        ..Note::new(waits_for(app).into(), Role::Warning)
    };
    let note = note.or_else(|| app.ui.waiting.then(waits));
    // The title keeps enough of itself to be known by.
    const SOME: usize = 8;
    let (name, note) = match note {
        Some(note) => {
            let beside = |text: &str| room.checked_sub(width(text) + 3).filter(|_| !title.is_empty());
            let whole = beside(&note.text).filter(|left| *left >= width(&title));
            let short = note.short.as_ref().and_then(|text| Some((text, beside(text)?)));
            match (whole, short.filter(|(_, left)| *left >= SOME)) {
                (Some(_), _) => (title, Some((note.text, note.role))),
                (None, Some((text, left))) => (fit(&title, left, g.ell), Some((text.clone(), note.role))),
                _ => (String::new(), Some((fit(&note.text, room, g.ell), note.role))),
            }
        }
        None => {
            let chapter = app.current_chapter_title(t);
            let chapter = chapter.filter(|c| l.bar.is_none() && room > width(&title) + width(c) + 3);
            let title = chapter.map_or(title.clone(), |c| format!("{title}  {c}"));
            (
                if room < 6 {
                    String::new()
                } else {
                    fit(&title, room, g.ell)
                },
                None,
            )
        }
    };
    if !name.is_empty() {
        let role = if note.is_some() { Role::Muted } else { Role::Text };
        let gap = if note.is_some() && offer.is_empty() { 3 } else { 2 };
        x = push(&mut l.items, x, y, vec![(name, role)], None, true) + gap;
    }
    if !offer.is_empty() {
        x = push(
            &mut l.items,
            x,
            y,
            vec![(offer, Role::RowAccent)],
            Some(Hit::Skip),
            true,
        ) + 2;
    }
    if let Some(note) = note.filter(|(text, _)| !text.is_empty()) {
        push(&mut l.items, x, y, vec![note], None, true);
    }
    for (text, role, hit) in right {
        rx = push(&mut l.items, rx, y, vec![(text, role)], hit, true) + 2;
    }
}

fn layout_prompt(app: &App, l: &mut Layout, ed: &crate::command::Editor, y: u16, g: &Glyph) {
    let cols = app.ui.size.cols;
    let spans = prompt_spans(ed, (cols - 1).into(), g.ell, app.ui.searching);
    let x = push(&mut l.items, 0, y, spans, None, true);
    // Right after what is typed, where the eyes are.
    let x = x + 2;
    let room = usize::from(cols.saturating_sub(x + 1));
    let mut hint: Spans = Vec::new();
    if !app.ui.searching && room >= 6 {
        match app.preview(&ed.text) {
            // The end of a long path says more than its beginning.
            Ok((text, _)) if !text.is_empty() => {
                hint.push((crate::text::fit_end(&own(g, text), room, g.ell), Role::Accent));
            }
            Ok(_) => {}
            Err(_) if !ed.text.contains(' ') => {
                let names: Vec<&str> = crate::command::names(&ed.text, &app.settings.aliases);
                let found = crate::command::complete(&ed.text);
                let text = match (names.as_slice(), found.as_slice()) {
                    ([_], [one]) => format!("{}{}", one.usage, app.now_at(one.name)),
                    _ => names.join("  "),
                };
                let tab = [("   Tab ".into(), Role::Text), ("complete".into(), Role::Muted)];
                let more = tab.iter().map(|(t, _): &(String, _)| width(t)).sum::<usize>();
                let some = !names.is_empty() && room > more + 6;
                let left = if some { room - more } else { room };
                hint.push((fit(&own(g, text), left, g.ell), Role::Muted));
                hint.extend(tab.into_iter().filter(|_| some));
            }
            Err(e) => {
                let found = crate::command::complete(&ed.text);
                let usage = found.first().map(|c| c.usage).unwrap_or("");
                let short = ed.text.split_whitespace().count() < 2;
                let msg = if short { usage.to_string() } else { e };
                hint.push((fit(&own(g, msg), room, g.ell), Role::Muted));
            }
        }
    }
    if !hint.is_empty() {
        push(&mut l.items, x, y, hint, None, true);
    }
}

/// Time and chapter above the ruler, for the pointer or a precise seek.
fn layout_tip(app: &App, l: &mut Layout, bar: Rect) {
    if bar.y == 0 {
        return;
    }
    let (col, at) = if let Some((p, d)) = app.ui.precision.zip(app.media.duration) {
        let (start, span) = p.window(d);
        let col = crate::timeline::column_at(p.cursor - start, bar.width.into(), span);
        (col as u16, p.cursor)
    } else {
        let Some((col, _)) = app.ui.hover.filter(|(_, row)| *row == bar.y) else {
            return;
        };
        let Some(under) = l.time_at(col, app.media.duration) else {
            return;
        };
        (col, app.ui.scrub.map_or(under, |s| s.target))
    };
    let mut spans = vec![(format!(" {} ", clock(at)), Role::RowAccent)];
    if let Some(ch) = app.current_chapter_title(at) {
        spans.push((format!("{ch} "), Role::Row));
    }
    let w = (spans.iter().map(|(t, _)| width(t) as u16).sum::<u16>()).min(bar.width);
    let r = Rect::new(col.saturating_sub(w / 2).min(bar.width - w), bar.y - 1, w, 1);
    l.hover_tip = Some((r, col));
    if app.ui.thumb_asked.is_some() {
        l.preview_top = preview_y(app.ui.size, r, thumb_size(app).1);
    }
    l.items.push(Item {
        rect: r,
        spans,
        hit: None,
        panel: true,
    });
}

fn short_lang(id: i64, lang: &str, title: &str) -> String {
    let lang = crate::text::language(lang);
    if !lang.is_empty() {
        crate::text::clean(lang)
    } else if !title.is_empty() {
        fit(&crate::text::clean(title), 10, false)
    } else {
        format!("#{id}")
    }
}

pub fn key_label(k: &str) -> String {
    match k {
        "tab" => "Tab".into(),
        "space" => "Space".into(),
        "esc" => "Esc".into(),
        "enter" => "Enter".into(),
        "backspace" => "Bksp".into(),
        "left" => "←".into(),
        "right" => "→".into(),
        "up" => "↑".into(),
        "down" => "↓".into(),
        other => {
            let words = [("shift-", "Shift-"), ("alt-", "Alt-"), ("ctrl-", "Ctrl-")];
            let arrows = [("left", "←"), ("right", "→"), ("up", "↑"), ("down", "↓")];
            let (mut held, mut key) = (String::new(), other);
            while let Some((rest, word)) = words
                .iter()
                .find_map(|(name, word)| Some((key.strip_prefix(name)?, word)))
            {
                held.push_str(word);
                key = rest;
            }
            let key = arrows
                .iter()
                .find(|(name, _)| *name == key)
                .map_or(key, |(_, arrow)| arrow);
            held + key
        }
    }
}

/// The timeline as a row of text. The cells fill as the file plays, chapter
/// names stand where chapters start, marks and loop ends show their letter.
fn ruler_spans(app: &App, w: usize, t: f64, g: &Glyph) -> Spans {
    let d = app.media.duration.unwrap_or(1.0).max(0.001);
    let (start, d) = app.ui.precision.map_or((0., d), |p| p.window(d));
    let inside = |x: f64| (start..=start + d).contains(&x);
    let col_of = |x: f64| crate::timeline::column_at(x - start, w, d);
    let head = col_of(app.ui.precision.map_or(t, |p| p.cursor));
    // Without colour the letters at its ends tell of a loop.
    let looped = app.nav.loop_start.zip(app.nav.loop_end).filter(|_| !app.ui.no_color);
    let mut cells: Vec<(String, Role)> = (0..w)
        .map(|i| {
            let at = start + crate::timeline::time_at(i, w, d);
            let (part, line) = if looped.is_some_and(|(a, b)| at >= a && at <= b) {
                (Part::Loop, ' ')
            } else if i < head {
                (Part::Played, g.parts[0])
            } else if app.media.cached.iter().any(|(a, b)| at >= *a && at <= *b) {
                (Part::Buffered, g.parts[1])
            } else {
                (Part::Rest, g.parts[2])
            };
            (if app.ui.no_color { line } else { ' ' }.into(), Role::Ruler(part))
        })
        .collect();
    let ends = [('A', app.nav.loop_start), ('B', app.nav.loop_end)];
    let ends = ends.into_iter().filter_map(|(name, time)| Some((name, time?)));
    let marks = app.nav.marks.iter().map(|(name, time)| (*name, *time)).chain(ends);
    let marks: Vec<(usize, char)> = marks
        .filter(|(_, time)| inside(*time))
        .map(|(name, time)| (col_of(time), name))
        .collect();
    // Names from the file, or the parts a caller marked when it has none.
    let mut parts: Vec<(f64, String)> = app.chapters().iter().map(|c| (c.time, c.title.clone())).collect();
    if parts.is_empty() {
        parts = app.skip_ranges().iter().map(|s| (s.start, s.kind.clone())).collect();
    }
    let list = app.ui.menus.last().filter(|m| m.kind == MenuKind::Dialogue);
    let delay = app.subtitle_delay();
    let line = |i: usize| Some(app.nav.cue(i)?.start + delay).filter(|at| inside(*at));
    let chosen = list.and_then(|m| line(m.cursor)).map(col_of);
    // What has a cell of its own: the play head pushes a name ahead of it.
    let mut taken: Vec<usize> = marks.iter().map(|(at, _)| *at).chain([head]).chain(chosen).collect();
    let mut named = vec![false; w];
    // A precise seek shows a part of the film; its ends say which.
    if app.ui.precision.is_some_and(|p| p.zoom > 1.0) {
        let (from, to) = (clock(start), clock(start + d));
        for (at, text) in [(1, &from), (w.saturating_sub(to.len() + 1), &to)] {
            let own = at..at + text.len();
            if own.end >= w || taken.iter().any(|i| own.contains(i)) {
                continue;
            }
            for (i, c) in own.clone().zip(text.chars()) {
                cells[i].0 = c.into();
            }
            named[own.clone()].fill(true);
            taken.extend(own);
        }
    }
    for (i, (from, title)) in parts.iter().enumerate() {
        if !inside(*from) && parts.get(i + 1).is_none_or(|(next, _)| *next <= start) {
            continue;
        }
        let first = col_of(from.max(start));
        let end = parts.get(i + 1).map_or(w, |(next, _)| col_of(*next));
        if first > 0 && !named[first] {
            cells[first].0 = g.chapter.into();
        }
        let title = crate::text::clean(title);
        // Less than a few letters says nothing.
        let name = width(&title);
        if name == 0 {
            continue;
        }
        let gap = gap(first + 1, end, &taken, name).filter(|(_, room)| *room >= name.clamp(1, 5));
        let Some((mut at, room)) = gap else { continue };
        // A line comes no closer than a space.
        if at != first + 1 || first == 0 {
            cells[at - 1].0 = " ".into();
        }
        for (letter, wide) in letters(&fit(&title, room, g.ell)).filter(|(_, wide)| *wide > 0) {
            cells[at].0 = letter.into();
            // The second cell of a wide letter belongs to the first.
            for cell in &mut cells[at + 1..at + wide] {
                cell.0.clear();
            }
            named[at..at + wide].fill(true);
            at += wide;
        }
        if app.ui.no_color && named[at - 1] {
            cells[at].0 = " ".into();
        }
    }
    if list.is_some() && !app.nav.query.is_empty() {
        for i in (0..app.nav.matches.len()).filter_map(line).map(col_of) {
            match cells[i].1 {
                Role::Ruler(part) if named[i] => cells[i].1 = Role::FoundUnder(part),
                Role::Ruler(part) => cells[i] = (g.line.into(), Role::Found(part)),
                _ => {}
            }
        }
    }
    if let Some(i) = chosen
        && let Role::Ruler(part) | Role::Found(part) = cells[i].1
    {
        cells[i] = (g.chosen.into(), Role::Chosen(part));
    }
    for (i, sign) in marks {
        cells[i] = (sign.into(), Role::Mark);
    }
    // A mark keeps its letter under the play head.
    let marked = cells[head].1 == Role::Mark;
    cells[head] = match (marked, app.ui.no_color) {
        (true, true) => cells[head].clone(),
        (true, false) => (cells[head].0.clone(), Role::Head),
        (false, true) => (g.head.into(), Role::Head),
        (false, false) => (" ".into(), Role::Head),
    };
    // Merge equal neighbours into spans.
    let mut out: Vec<(String, Role)> = Vec::new();
    for (text, role) in cells {
        match out.last_mut() {
            Some(last) if last.1 == role => last.0.push_str(&text),
            _ => out.push((text, role)),
        }
    }
    out
}

/// Where a name goes between two columns, and the room there: before, between
/// or after the cells already taken. The first place that holds all of it, or
/// the widest.
fn gap(first: usize, end: usize, taken: &[usize], name: usize) -> Option<(usize, usize)> {
    let mut stops: Vec<usize> = taken.iter().copied().filter(|at| (first..end).contains(at)).collect();
    stops.sort_unstable();
    let mut from = first;
    let mut gaps: Vec<(usize, usize)> = Vec::new();
    for stop in stops.into_iter().chain([end]) {
        gaps.push((from, stop.saturating_sub(from + 1)));
        from = stop + 2;
    }
    let whole = gaps.iter().find(|(_, room)| *room >= name);
    whole.or(gaps.iter().rev().max_by_key(|(_, room)| *room)).copied()
}

/// A row of a menu: label on the left, value on the right.
#[derive(Clone, Debug)]
pub struct Row {
    pub label: String,
    pub value: String,
    pub action: RowAction,
    pub adjustable: bool,
    pub active: bool,
    /// Its value tells of an error.
    pub failed: bool,
    pub heading: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RowAction {
    None,
    Track(Slot, Option<i64>),
    Second,
    SubScale,
    SubPos,
    SubDelay,
    SubStyle,
    Speed,
    Language(Slot),
    Quality,
    PickQuality(String),
    AutoSkip(String),
    Theme,
    PickTheme,
    Episode(String),
    PlayItem,
    Glyphs,
    Controls,
    Thumbnails,
    FullTerminal,
    Stats,
}

fn row(label: impl Into<String>, value: impl Into<String>, action: RowAction, adjustable: bool) -> Row {
    Row {
        label: label.into(),
        value: value.into(),
        action,
        adjustable,
        active: false,
        failed: false,
        heading: false,
    }
}

fn heading(label: &str) -> Row {
    Row {
        label: label.into(),
        value: String::new(),
        action: RowAction::None,
        adjustable: false,
        active: false,
        failed: false,
        heading: true,
    }
}

/// Start a group of rows, apart from the one above.
fn section(rows: &mut Vec<Row>, label: &str) {
    if !rows.is_empty() {
        rows.push(heading(""));
    }
    rows.push(heading(label));
}

/// The keys as somebody presses them for one action.
fn pressed(app: &App, id: ActionId) -> String {
    let keys = app.settings.keys.keys_for(id);
    let after = |k: &str| match id {
        ActionId::Beginning => k.to_owned() + k,
        ActionId::Repeat => {
            let command = app.settings.keys.keys_for(ActionId::Command);
            k.to_owned() + command.first().map_or("", |c| c)
        }
        ActionId::Percent => format!("35{k}"),
        ActionId::Mark | ActionId::Jump => format!("{k} a-z"),
        _ => key_label(k),
    };
    let keys: Vec<String> = keys.iter().map(|k| after(k)).collect();
    keys.join(" / ")
}

/// A track, and what tells it from another in the same language.
fn from_where(t: &crate::engine::Track) -> String {
    match (t.pictures(), t.file.as_str()) {
        (true, _) => t.label() + " · pictures",
        (_, file) if file.is_empty() || file == t.title => t.label(),
        (_, file) => format!("{} · {file}", t.label()),
    }
}

pub fn menu_rows(app: &App, kind: &MenuKind) -> Vec<Row> {
    let on = |b: bool| if b { "on" } else { "off" }.to_string();
    match kind {
        MenuKind::Dialogue => vec![],
        MenuKind::Tracks => {
            let mut rows = Vec::new();
            section(&mut rows, "Audio");
            for t in app.media.tracks.iter().filter(|t| t.kind == TrackKind::Audio) {
                let mut r = row(from_where(t), "", RowAction::Track(Slot::Audio, Some(t.id)), false);
                r.active = t.slot.is_some();
                rows.push(r);
            }
            section(&mut rows, "Subtitles");
            let mut off = row("Off", "", RowAction::Track(Slot::Subtitles, None), false);
            off.active = app.media.track(Slot::Subtitles).is_none();
            rows.push(off);
            for t in app.media.tracks.iter().filter(|t| t.kind == TrackKind::Sub) {
                let action = RowAction::Track(Slot::Subtitles, Some(t.id));
                let mut r = row(from_where(t), "", action, false);
                r.active = t.slot == Some(Slot::Subtitles);
                rows.push(r);
            }
            if app.media.tracks.iter().filter(|t| t.kind == TrackKind::Sub).count() > 1 {
                let second = app.media.track(Slot::Second).map_or("off".into(), |t| t.label());
                rows.push(row("Second (top)", second, RowAction::Second, true));
            }
            rows
        }
        MenuKind::Playlist(items) => items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let active = Some(i) == app.media.playlist_pos;
                let failed = app.media.failed.get(&item.id).filter(|_| !active);
                // The name on the status line, and the file it belongs to.
                let title = active.then(|| app.display_title()).or(item.title.clone());
                let title = title.filter(|t| !t.is_empty() && *t != item.label);
                let value = match (failed, &title) {
                    (Some(why), _) => format!("did not play: {why}"),
                    (None, Some(_)) => item.label.clone(),
                    _ => String::new(),
                };
                let name = title.as_ref().filter(|_| failed.is_none()).unwrap_or(&item.label);
                let mut r = row(format!("{}  {name}", i + 1), value, RowAction::PlayItem, false);
                r.active = active;
                r.failed = failed.is_some();
                r
            })
            .collect(),
        MenuKind::Episodes => app
            .ctx
            .episodes
            .iter()
            .map(|(ep, title)| {
                let active = Some(ep) == app.ctx.episode.as_ref();
                let mut r = row(format!("{ep}  {title}"), "", RowAction::Episode(ep.clone()), false);
                r.active = active;
                r
            })
            .collect(),
        MenuKind::Themes => std::iter::once(None)
            .chain(app.ui.themes.iter().map(Some))
            .map(|name| {
                let active = name == app.settings.theme.name.as_ref();
                let mut r = row(name.map_or("default", String::as_str), "", RowAction::PickTheme, false);
                r.active = active;
                r
            })
            .collect(),
        MenuKind::Settings => {
            let s = &app.settings;
            let mut rows = vec![
                heading("Subtitles"),
                row("Size", format!("{:.2}×", s.subtitles.scale), RowAction::SubScale, true),
                row(
                    "Position",
                    format!("{:.0}%", s.subtitles.position.unwrap_or(100.0)),
                    RowAction::SubPos,
                    true,
                ),
                row(
                    "Delay",
                    crate::text::seconds(app.subtitle_delay()),
                    RowAction::SubDelay,
                    true,
                ),
                row(
                    "Style from the file",
                    on(s.subtitles.keep_ass_style),
                    RowAction::SubStyle,
                    true,
                ),
                row(
                    "Language",
                    if s.playback.sub_lang.is_empty() {
                        "auto".into()
                    } else {
                        s.playback.sub_lang.clone()
                    },
                    RowAction::Language(Slot::Subtitles),
                    true,
                ),
                heading(""),
                heading("Playback"),
                row("Speed", format!("{:.2}×", app.speed()), RowAction::Speed, true),
                row(
                    "Audio language",
                    if s.playback.audio_lang.is_empty() {
                        "auto".into()
                    } else {
                        s.playback.audio_lang.clone()
                    },
                    RowAction::Language(Slot::Audio),
                    true,
                ),
            ];
            if !app.ctx.qualities.is_empty() {
                let cur = app
                    .ctx
                    .qualities
                    .iter()
                    .find(|q| q.1)
                    .map(|q| q.0.clone())
                    .unwrap_or_else(|| "auto".into());
                rows.push(row("Quality", cur + " ›", RowAction::Quality, false));
            }
            rows.push(row("Playback inspector", "›", RowAction::Stats, false));
            for kind in ["opening", "ending"] {
                let label = if kind == "opening" {
                    "Skip openings"
                } else {
                    "Skip endings"
                };
                rows.push(row(
                    label,
                    if app.auto_skips(kind) { "auto" } else { "ask" },
                    RowAction::AutoSkip(kind.into()),
                    true,
                ));
            }
            section(&mut rows, "Appearance");
            rows.push(row(
                "Theme",
                format!("{} ›", s.theme.name.as_deref().unwrap_or("default")),
                RowAction::Theme,
                false,
            ));
            rows.push(row(
                "Drawing characters",
                if s.ui.glyphs == Glyphs::Unicode {
                    "unicode"
                } else {
                    "ascii"
                },
                RowAction::Glyphs,
                true,
            ));
            rows.push(row(
                "Show controls",
                match s.ui.controls {
                    Controls::OnInput => "on key or mouse",
                    Controls::Always => "always",
                    Controls::Hidden => "hidden",
                },
                RowAction::Controls,
                true,
            ));
            rows.push(row(
                "Timeline previews",
                on(s.ui.thumbnails),
                RowAction::Thumbnails,
                true,
            ));
            rows.push(row(
                "Fill the terminal",
                on(app.ui.full_terminal),
                RowAction::FullTerminal,
                true,
            ));
            rows
        }
        MenuKind::Quality => app
            .ctx
            .qualities
            .iter()
            .map(|(label, cur)| {
                let mut r = row(label.clone(), "", RowAction::PickQuality(label.clone()), false);
                r.active = *cur;
                r
            })
            .collect(),
        MenuKind::Help => {
            let mut rows = Vec::new();
            for group in crate::actions::GROUPS {
                section(&mut rows, group);
                for spec in ACTIONS.iter().filter(|spec| spec.id.group() == *group) {
                    let keys = pressed(app, spec.id);
                    if !keys.is_empty() {
                        rows.push(row(keys, spec.help, RowAction::None, false));
                    }
                }
                if *group == ActionId::SeekBack.group() {
                    rows.push(row("0-9", "Count for the next step", RowAction::None, false));
                }
                if *group == ActionId::Dialogue.group() {
                    rows.push(row("=", "Sync subtitles to the chosen line", RowAction::None, false));
                }
                if *group == ActionId::ChapterNext.group() {
                    rows.push(row("J / K", "Reorder the open playlist", RowAction::None, false));
                    rows.push(row("d", "Remove from the open playlist", RowAction::None, false));
                }
                if *group == ActionId::Command.group() {
                    rows.push(row("Ctrl-R", "Search command history", RowAction::None, false));
                }
            }
            section(&mut rows, "Commands");
            for c in crate::command::COMMANDS {
                let usage = if app.settings.aliases.contains_key(c.short) {
                    c.usage.replacen(c.short, c.name, 1)
                } else {
                    c.usage.to_owned()
                };
                rows.push(row(format!(":{usage}"), c.help, RowAction::None, false));
            }
            if !app.settings.aliases.is_empty() {
                section(&mut rows, "Aliases");
                for (name, target) in &app.settings.aliases {
                    rows.push(row(format!(":{name}"), target, RowAction::None, false));
                }
            }
            section(&mut rows, "Mouse");
            rows.push(row("Click the picture", "Play or pause", RowAction::None, false));
            rows.push(row("Double-click", "Fill or fit", RowAction::None, false));
            rows.push(row("Drag the timeline", "Seek", RowAction::None, false));
            rows.push(row("Scroll", "Volume", RowAction::None, false));
            rows
        }
        MenuKind::Stats => {
            let (_, _, w, h) = app.ui.layout.video_px;
            let mut rows = vec![heading("Source")];
            for (label, value) in &app.inspector.rows {
                if let Some(value) = value {
                    rows.push(row(*label, value, RowAction::None, false));
                } else {
                    section(&mut rows, label);
                    if *label == "Output" {
                        rows.push(row("Viewport", format!("{w}×{h} px"), RowAction::None, false));
                    }
                }
            }
            rows
        }
    }
}

/// The heading of a panel, a count or position beside it, and its keys.
fn menu_words(app: &App, menu: &crate::app::Menu) -> (&'static str, String, &'static str) {
    match menu.kind {
        MenuKind::Dialogue => {
            let count = match (menu.shift, app.nav.matches.len()) {
                (Some(shift), _) => format!("sync {}?", crate::text::seconds(shift)),
                (None, 0) => String::new(),
                (None, n) => format!("{} of {n}", menu.cursor + 1),
            };
            let keys = if app.ui.searching && app.ui.prompt.is_some() {
                "Enter keep  Esc back"
            } else if menu.shift.is_some() {
                "= apply  Esc cancel"
            } else {
                "= sync subtitles  / search  l play  h close"
            };
            ("Dialogue", count, keys)
        }
        MenuKind::Tracks => ("Audio and subtitles", String::new(), "l select  h close"),
        MenuKind::Episodes => ("Episodes", String::new(), "l play  h close"),
        MenuKind::Playlist(_) => ("Playlist", String::new(), "l play  J K reorder  d remove  h close"),
        MenuKind::Themes => ("Theme", String::new(), "l select  h back"),
        MenuKind::Settings => ("Settings", String::new(), "h l change  Esc close"),
        MenuKind::Quality => ("Quality", String::new(), "l select  h back"),
        MenuKind::Help => ("Keys and commands", String::new(), "j k scroll  l page  h close"),
        MenuKind::Stats => ("Playback inspector", String::new(), "j k scroll  l page  h close"),
    }
}

/// Keys in the text colour, what they do beside them.
fn hint_spans(hints: &str) -> Spans {
    let key = |word: &str| word.chars().count() == 1 || ["Enter", "Esc", "Tab"].contains(&word);
    let mut spans = Vec::new();
    for hint in hints.split("  ") {
        let mut words = hint.split(' ').peekable();
        while let Some(word) = words.next_if(|w| key(w)) {
            spans.push((format!("{word} "), Role::Text));
        }
        spans.push((words.collect::<Vec<_>>().join(" ") + "  ", Role::Muted));
    }
    spans
}

/// Width of the first column in the list of keys: one for all the keys, one for
/// the commands and one for the mouse.
fn key_columns(rows: &[Row]) -> Vec<usize> {
    let groups = rows.chunk_by(|_, next| !(next.heading && ["Commands", "Mouse"].contains(&next.label.as_str())));
    let widest = |g: &[Row]| g.iter().filter(|r| !r.heading).map(|r| width(&r.label)).max();
    groups
        .flat_map(|g| std::iter::repeat_n(widest(g).unwrap_or(0), g.len()))
        .collect()
}

/// A line of dialogue with what the search found in it marked.
fn found_spans(text: &str, query: &str, role: Role) -> Spans {
    let mark = if matches!(role, Role::Row | Role::RowAccent) {
        Role::RowMatch
    } else {
        Role::Match
    };
    let same = |a: char, b: char| a.to_lowercase().eq(b.to_lowercase());
    let query: Vec<char> = query.chars().collect();
    let chars: Vec<char> = text.chars().collect();
    let mut spans: Spans = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let end = i + query.len();
        let hit =
            !query.is_empty() && end <= chars.len() && chars[i..end].iter().zip(&query).all(|(a, b)| same(*a, *b));
        let (piece, role) = if hit {
            (&chars[i..end], mark)
        } else {
            (&chars[i..=i], role)
        };
        match spans.last_mut() {
            Some(last) if last.1 == role => last.0.extend(piece),
            _ => spans.push((piece.iter().collect(), role)),
        }
        i += piece.len();
    }
    spans
}

/// Break text into lines of at most `w` columns, between words where it can.
fn wrap(text: &str, w: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split_whitespace() {
        let line = lines.last_mut().expect("starts with one line");
        if !line.is_empty() && width(line) + 1 + width(word) <= w {
            line.push(' ');
            line.push_str(word);
            continue;
        }
        if !line.is_empty() {
            lines.push(String::new());
        }
        // Languages without spaces, and long words, break anywhere.
        for (letter, wide) in letters(word) {
            let line = lines.last_mut().expect("starts with one line");
            if width(line) + wide > w && !line.is_empty() {
                lines.push(letter.into());
            } else {
                line.push_str(letter);
            }
        }
    }
    lines
}

/// Dialogue rows around the cursor: the first cue shown, and the lines of each.
fn dialogue_window(app: &App, cursor: usize, body: usize, w: usize) -> (usize, Vec<Vec<String>>) {
    let lines = |i: usize| app.nav.cue(i).map(|cue| wrap(&cue.text, w));
    let mut first = cursor;
    let mut above = 0;
    while let Some(rows) = first.checked_sub(1).and_then(lines).map(|l| l.len()) {
        if above + rows > body / 2 {
            break;
        }
        above += rows;
        first -= 1;
    }
    let mut shown: Vec<Vec<String>> = Vec::new();
    let mut used = 0;
    while used < body
        && let Some(cue) = lines(first + shown.len())
    {
        used += cue.len();
        shown.push(cue);
    }
    // Near the end the space below goes to earlier lines.
    while let Some(cue) = first.checked_sub(1).and_then(lines).filter(|c| used + c.len() <= body) {
        used += cue.len();
        first -= 1;
        shown.insert(0, cue);
    }
    (first, shown)
}

/// The first row on the screen, so that the cursor stays in view.
fn first_row(rows: &[Row], menu: &crate::app::Menu, body: usize, selectable: bool) -> usize {
    let first = menu.scroll.min(rows.len().saturating_sub(body));
    if !selectable {
        return first;
    }
    let first = first.min(menu.cursor).max((menu.cursor + 1).saturating_sub(body));
    // The heading above the first row belongs with it.
    if first == 1 && menu.cursor < body && rows[0].heading {
        return 0;
    }
    first
}

fn layout_menu(app: &App, menu: &crate::app::Menu, l: &mut Layout, bottom: u16) {
    let s = app.ui.size;
    let g = glyphs(app);
    let mut rows = menu_rows(app, &menu.kind);
    for r in &mut rows {
        r.label = own(g, std::mem::take(&mut r.label));
        r.value = own(g, std::mem::take(&mut r.value));
    }
    if s.cols < 16 || bottom < 3 {
        // Keys still reach the open panel, so say why it cannot be seen.
        let note = fit("Too small - Esc", s.cols.saturating_sub(1).into(), g.ell);
        push(
            &mut l.items,
            0,
            0,
            vec![(note, Role::Accent)],
            Some(Hit::MenuBack),
            true,
        );
        return;
    }
    let dialogue = menu.kind == MenuKind::Dialogue;
    // The same for every panel, so the picture keeps its size from one to the next.
    let want = (s.cols / 5).clamp(46, 60);
    let tall = if dialogue { s.rows } else { rows.len() as u16 + 3 };
    let (video, pane) = split(s.cols, bottom, want, tall);
    let aspect = app.media.aspect().unwrap_or(16.0 / 9.0);
    l.set_video(s, video, video_rect(s, video, app.ui.full_terminal, aspect));
    if pane.x > 0 {
        for y in 0..bottom {
            push(
                &mut l.items,
                pane.x - 1,
                y,
                vec![(g.split.into(), Role::Edge)],
                None,
                false,
            );
        }
    }
    l.menu = Some(pane);
    // One hit region catches clicks between rows.
    l.items.push(Item {
        hit: Some(Hit::Panel),
        ..blank(pane)
    });
    let (x, w) = (pane.x, pane.width);
    let (title, count, mut keys) = menu_words(app, menu);
    let title = fit(title, w.saturating_sub(2).into(), g.ell);
    let hints = pane.height >= 6 || usize::from(pane.height) >= rows.len() + 3;
    let mut body = usize::from(pane.height) - 1 - usize::from(hints);
    // The keys at the foot keep a row apart from a list that goes on.
    if pane.height >= 12 && (dialogue || rows.len() > body) {
        body -= 1;
    }
    let selectable = !matches!(menu.kind, MenuKind::Help | MenuKind::Stats);
    let first = first_row(&rows, menu, body, selectable);
    let count = if rows.len() <= body {
        count
    } else if selectable {
        let real = |rows: &[Row]| rows.iter().filter(|r| !r.heading).count();
        format!("{} of {}", real(&rows[..=menu.cursor.min(rows.len() - 1)]), real(&rows))
    } else {
        own(g, format!("{}–{} of {}", first + 1, first + body, rows.len()))
    };
    let gap = usize::from(w).saturating_sub(width(&title) + width(&count) + 2);
    let count = if gap > 0 { count } else { String::new() };
    let heading = vec![
        (format!(" {title}"), Role::Title),
        (format!("{}{count} ", " ".repeat(gap)), Role::Title),
    ];
    push(&mut l.items, x, pane.y, heading, Some(Hit::MenuBack), true);
    if !selectable && rows.len() <= body {
        keys = "h close";
    }
    if hints {
        let keys = hint_spans(&fit(keys, w.saturating_sub(2).into(), g.ell));
        push(&mut l.items, x + 1, pane.bottom() - 1, keys, None, true);
    }
    l.menu_rows = body;
    let y = pane.y + 1;

    if dialogue {
        if app.nav.matches.is_empty() {
            push(
                &mut l.items,
                x + 1,
                y,
                vec![("No lines match".into(), Role::Muted)],
                None,
                true,
            );
            return;
        }
        let clock_w = width(&clock(app.media.duration.unwrap_or(0.0))).max(4);
        let text_w = usize::from(w).saturating_sub(clock_w + 4).max(1);
        let (first, shown) = dialogue_window(app, menu.cursor, body, text_w);
        l.menu_first = first;
        let spoken = app.nav.nearest(app.cue_time());
        let mut line = 0;
        for (i, lines) in shown.into_iter().enumerate().map(|(k, lines)| (first + k, lines)) {
            let Some(cue) = app.nav.cue(i) else { break };
            let at = clock((cue.start + app.subtitle_delay()).max(0.0));
            let (edge, time_role, role) = match i {
                i if i == menu.cursor && i == spoken => (g.edge, Role::RowAccent, Role::RowAccent),
                i if i == menu.cursor => (g.edge, Role::RowAccent, Role::Row),
                i if i == spoken => (" ", Role::Accent, Role::Accent),
                _ => (" ", Role::Muted, Role::Text),
            };
            for (n, text) in lines.into_iter().enumerate().take_while(|(n, _)| line + n < body) {
                let time = if n == 0 { at.as_str() } else { "" };
                let pad = " ".repeat(text_w.saturating_sub(width(&text)));
                let mut spans = vec![(format!("{edge}{time:>clock_w$}  "), time_role)];
                spans.extend(found_spans(&text, &app.nav.query, role));
                spans.push((format!("{pad} "), role));
                push(
                    &mut l.items,
                    x,
                    y + (line + n) as u16,
                    spans,
                    Some(Hit::MenuRow(i)),
                    true,
                );
            }
            line += app.nav.cue(i).map_or(1, |cue| wrap(&cue.text, text_w).len());
        }
        return;
    }

    l.menu_first = first;
    let help = menu.kind == MenuKind::Help;
    let columns = if help { key_columns(&rows) } else { Vec::new() };
    for (i, r) in rows.iter().enumerate().skip(first).take(body) {
        let yy = y + (i - first) as u16;
        // Themes have a square of their colour before the name.
        let squares = menu.kind == MenuKind::Themes && !app.ui.no_color;
        let inner = usize::from(w) - if squares { 6 } else { 4 };
        let focused = selectable && i == menu.cursor && !r.heading;
        if r.heading {
            let label = fit(&r.label, inner + 2, g.ell);
            push(&mut l.items, x + 1, yy, vec![(label, Role::Heading)], None, true);
            continue;
        }
        if help {
            // What to press, then what it does, in two columns.
            let room = inner + 2;
            let first = columns[i].min(room * 3 / 5);
            let key = fit(&r.label, first, g.ell);
            let pad = " ".repeat(first - width(&key) + 2);
            let does = fit(&r.value, room.saturating_sub(first + 2), g.ell);
            push(
                &mut l.items,
                x + 1,
                yy,
                vec![(key + &pad, Role::Heading), (does, Role::Text)],
                None,
                true,
            );
            continue;
        }
        // In a narrow panel the words come before the arrows around them.
        let arrows = r.adjustable && focused && inner >= width(&r.label) + width(&r.value) + 6;
        let value = if arrows {
            format!("< {} >", r.value)
        } else {
            r.value.clone()
        };
        let value = fit(&value, inner.saturating_sub(width(&r.label).min(inner / 2) + 1), g.ell);
        let label = fit(&r.label, inner.saturating_sub(width(&value) + 1), g.ell);
        let pad = " ".repeat(inner.saturating_sub(width(&label) + width(&value)));
        let (edge, role) = match (focused, r.active) {
            (true, true) => ((g.edge, Role::RowAccent), Role::RowAccent),
            (true, false) => ((g.edge, Role::RowAccent), Role::Row),
            (_, true) => ((" ", Role::Accent), Role::Accent),
            _ => ((" ", Role::Text), Role::Text),
        };
        let mark = (if r.active { "* " } else { "  " }.to_string(), role);
        let square = squares.then(|| {
            let named = crate::config::THEMES.get(&r.label);
            let accent = named
                .and_then(|t| t.get("accent")?.as_str())
                .and_then(crate::config::parse_color);
            // The first one follows the terminal.
            let own = || {
                let plain = crate::config::Theme::default();
                let [r, g, b] = plain.palette(app.ui.screen.ink, app.ui.screen.paper).accent;
                Color::Rgb(r, g, b)
            };
            let accent = accent.or((i == 0).then(own));
            let role = |c| if focused { Role::RowSwatch(c) } else { Role::Swatch(c) };
            let sign = if g.ell { "# " } else { "■ " };
            accent.map_or(("  ".to_string(), edge.1), |c| (sign.to_string(), role(c)))
        });
        let value_role = match r.failed {
            true if focused => Role::RowDanger,
            true => Role::Danger,
            false if focused || !matches!(menu.kind, MenuKind::Playlist(_)) => role,
            false => Role::Muted,
        };
        l.items.push(Item {
            rect: Rect::new(x, yy, w, 1),
            spans: [(edge.0.into(), edge.1), mark]
                .into_iter()
                .chain(square)
                .chain([(format!("{label}{pad}"), role), (format!("{value} "), value_role)])
                .collect(),
            hit: selectable.then_some(Hit::MenuRow(i)),
            panel: true,
        });
    }
}

pub fn thumb_size(app: &App) -> (u32, u32) {
    let (_, _, vw, vh) = app.ui.layout.video_px;
    preview_size(vw, vh, app.media.aspect().unwrap_or(16.0 / 9.0))
}

/// A fifth of the picture's width, and at most half its height: a file can
/// claim any shape.
fn preview_size(width: u32, height: u32, aspect: f64) -> (u32, u32) {
    let w = f64::from((width / 5).clamp(160, 360));
    let h = (w / aspect).min(f64::from(height.max(180)) / 2.0);
    let w = (h * aspect).min(w).round() as u32 / 4 * 4;
    (w.max(4), h.round().max(2.0) as u32)
}

/// Where a preview goes: centred over its place on the ruler, above the time.
pub fn thumb_place(app: &App, w: u32, h: u32) -> Option<Placement> {
    let s = app.ui.size;
    let (tip, col) = app.ui.layout.hover_tip?;
    let cw = s.cell_w();
    let center = u32::from(col) * cw + cw / 2;
    let x = center.saturating_sub(w / 2).min(s.px_w.saturating_sub(w));
    Some(pixel_place(s, x, preview_y(s, tip, h)?))
}

fn preview_y(s: Size, tip: Rect, h: u32) -> Option<u32> {
    (u32::from(tip.y) * s.cell_h()).checked_sub(h + s.cell_h() / 3)
}

fn style(p: &Palette, nc: bool, role: Role, panel: bool) -> Style {
    if nc {
        let plain = Style::default();
        return match role {
            Role::Row | Role::RowAccent | Role::RowDanger | Role::RowSwatch(_) | Role::Waits | Role::Mark => {
                plain.add_modifier(Modifier::REVERSED)
            }
            Role::RowMatch => plain.add_modifier(Modifier::REVERSED | Modifier::BOLD | Modifier::UNDERLINED),
            Role::Title | Role::Match => plain.add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            Role::Accent
            | Role::Warning
            | Role::Danger
            | Role::Heading
            | Role::Head
            | Role::Found(_)
            | Role::Chosen(_)
            | Role::Ruler(Part::Played) => plain.add_modifier(Modifier::BOLD),
            Role::FoundUnder(_) => plain.add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            Role::Text | Role::Muted | Role::Plays | Role::Edge | Role::Ruler(_) | Role::Swatch(_) | Role::Matte => {
                plain
            }
        };
    }
    let rgb = |[r, g, b]: Rgb| TColor::Rgb(r, g, b);
    let on = |fg: Rgb, bg: Rgb| Style::default().fg(rgb(fg)).bg(rgb(bg));
    let base = |fg: Rgb| {
        if panel {
            on(fg, p.panel)
        } else {
            Style::default().fg(rgb(fg))
        }
    };
    let ruler = |part| match part {
        Part::Played => mix(p.accent, p.panel, 3, 8),
        Part::Buffered => mix(p.muted, p.panel, 1, 4),
        Part::Rest => mix(p.muted, p.panel, 1, 9),
        Part::Loop => mix(p.accent, p.panel, 5, 8),
    };
    match role {
        Role::Swatch(Color::Rgb(r, g, b)) => base([r, g, b]),
        Role::RowSwatch(Color::Rgb(r, g, b)) => on([r, g, b], p.row),
        Role::Swatch(Color::Terminal) | Role::Text => base(p.text),
        Role::Matte => Style::default().bg(rgb([0, 0, 0])),
        Role::Muted => base(p.muted),
        Role::Accent => base(p.accent),
        Role::Title => on(p.text, mix(p.muted, p.panel, 1, 4)).add_modifier(Modifier::BOLD),
        Role::Heading => base(p.text).add_modifier(Modifier::BOLD),
        Role::Match => base(p.accent).add_modifier(Modifier::UNDERLINED),
        Role::Warning | Role::Waits => base(p.warning),
        Role::Danger => base(p.danger),
        Role::Edge => base(mix(p.muted, p.panel, 1, 3)),
        Role::Row | Role::RowSwatch(Color::Terminal) => on(p.text, p.row),
        Role::RowAccent | Role::Plays => on(p.accent, p.row),
        Role::RowDanger => on(p.danger, p.row),
        Role::RowMatch => on(p.accent, p.row).add_modifier(Modifier::UNDERLINED),
        Role::Ruler(Part::Rest) => on(p.muted, ruler(Part::Rest)),
        Role::Ruler(part) | Role::Found(part) => on(p.text, ruler(part)),
        Role::FoundUnder(part) => on(p.text, ruler(part)).add_modifier(Modifier::UNDERLINED),
        Role::Chosen(part) => on(p.accent, ruler(part)).add_modifier(Modifier::BOLD),
        Role::Mark => on(p.panel, p.accent).add_modifier(Modifier::BOLD),
        Role::Head => on(p.panel, p.text),
    }
}

pub fn draw(f: &mut Frame, app: &App, l: &Layout) {
    let area = f.area();
    let (palette, nc) = (app.palette(), app.ui.no_color);
    let style = |role, panel| style(&palette, nc, role, panel);
    // Blank everything first: cells over the video must stay empty so the
    // picture shows through.
    f.render_widget(Clear, area);
    if app.media.width.is_some() && !nc {
        for rect in &l.matte {
            let black = Block::default().style(style(Role::Matte, true));
            f.render_widget(black, rect.intersection(area));
        }
    }
    for item in &l.items {
        let r = item.rect.intersection(area);
        if r.width == 0 || r.height == 0 {
            continue;
        }
        if item.spans.is_empty() {
            if item.panel {
                f.render_widget(Block::default().style(style(Role::Text, true)), r);
            }
            continue;
        }
        let spans: Vec<Span> = item
            .spans
            .iter()
            .map(|(t, role)| Span::styled(t.clone(), style(*role, item.panel)))
            .collect();
        f.render_widget(Paragraph::new(Line::from(spans)), r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captions_use_letterbox_space_before_moving_up() {
        let mut layout = Layout {
            video_px: (0, 100, 1600, 800),
            ..Layout::default()
        };
        assert_eq!(layout.subtitle_position(0), 100);
        layout.controls_top = Some(920);
        assert_eq!(layout.subtitle_position(0), 100);
        layout.controls_top = Some(820);
        assert_eq!(layout.subtitle_position(0), 90);
        // The space below the text covers a part of the way, or all of it.
        assert_eq!(layout.subtitle_position(4), 94);
        layout.controls_top = Some(872);
        assert_eq!(layout.subtitle_position(4), 100);
        layout.controls_top = None;
        assert_eq!(layout.subtitle_position(4), 100);
    }

    #[test]
    fn prompt_follows_cursor_in_a_narrow_terminal() {
        let mut ed = crate::command::Editor::default();
        ed.insert("seek 日本2");
        ed.left();
        let text = |cols| {
            prompt_spans(&ed, cols, false, false)
                .into_iter()
                .map(|(s, _)| s)
                .collect::<String>()
        };
        assert_eq!(text(20), ":seek 日本█2");
        assert_eq!(text(5), ":本█2");
    }

    #[test]
    fn overlay_reserves_no_pixels_even_with_partial_cells() {
        let mut s = Size {
            cols: 205,
            rows: 57,
            px_w: 2460,
            px_h: 1440,
        };
        let whole = Rect::new(0, 0, 205, 57);
        assert_eq!(video_rect(s, whole, true, 16.0 / 9.0), (0, 0, 2460, 1440));
        assert_eq!(video_rect(s, whole, false, 16.0 / 9.0), (0, 28, 2460, 1384));
        s.px_w = 2560;
        assert_eq!(video_rect(s, whole, false, 16.0 / 9.0), (0, 0, 2560, 1440));
        // Beside a panel the picture stays inside its own cells.
        let (video, pane) = split(205, 55, 60, 20);
        assert_eq!((video.right() + 1, pane.right()), (pane.x, 205));
        let (x, y, w, h) = video_rect(s, video, false, 16.0 / 9.0);
        assert!(x + w <= u32::from(video.right()) * s.cell_w() && y + h <= 55 * s.cell_h());
        // Narrow terminals put it above, or give it up when little is left.
        assert_eq!(
            split(80, 22, 46, 12),
            (Rect::new(0, 0, 80, 10), Rect::new(0, 10, 80, 12))
        );
        assert_eq!(split(40, 6, 46, 20).0.height, 0);
    }

    #[test]
    fn dialogue_wraps_between_words_and_anywhere_without_spaces() {
        assert_eq!(wrap("so completely unprepared", 13), ["so completely", "unprepared"]);
        assert_eq!(wrap("葬送のフリーレン", 6), ["葬送の", "フリー", "レン"]);
        assert_eq!(wrap("a verylongword", 5), ["a", "veryl", "ongwo", "rd"]);
        assert_eq!(wrap("", 5), [""]);
    }

    #[test]
    fn a_preview_has_a_size_that_fits_whatever_the_film_claims() {
        assert_eq!(preview_size(2560, 1440, 16.0 / 9.0), (360, 203));
        assert_eq!(preview_size(810, 1440, 9.0 / 16.0), (160, 288));
        for aspect in [1e-7, 1e-3, 0.2, 5.0, 1e3, 1e7] {
            let (w, h) = preview_size(2560, 1440, aspect);
            assert!((4..=360).contains(&w) && (2..=720).contains(&h), "{aspect}: {w}x{h}");
        }
    }

    #[test]
    fn hints_tell_keys_from_what_they_do() {
        let words = |hints: &str| -> Vec<(String, bool)> {
            let spans = hint_spans(hints).into_iter();
            spans
                .map(|(text, role)| (text.trim().to_owned(), role == Role::Text))
                .collect()
        };
        let pair = |text: &str, key: bool| (text.to_owned(), key);
        assert_eq!(
            words("h l change  Esc close  = sync subtitles"),
            [
                pair("h", true),
                pair("l", true),
                pair("change", false),
                pair("Esc", true),
                pair("close", false),
                pair("=", true),
                pair("sync subtitles", false)
            ]
        );
    }

    #[test]
    fn what_a_search_found_is_marked_in_any_case() {
        let marked = |text: &str, query: &str| -> String {
            let spans = found_spans(text, query, Role::Text).into_iter();
            spans
                .map(|(t, role)| if role == Role::Match { format!("[{t}]") } else { t })
                .collect()
        };
        assert_eq!(marked("The tide turns the TIDE", "tide"), "The [tide] turns the [TIDE]");
        assert_eq!(marked("葬送のフリーレン", "フリー"), "葬送の[フリー]レン");
        assert_eq!(marked("tide", ""), "tide");
        assert_eq!(marked("ti", "tide"), "ti");
        assert_eq!(found_spans("tide", "tide", Role::Row)[0].1, Role::RowMatch);
    }

    #[test]
    fn all_keys_share_one_width_for_their_first_column() {
        let keys = |k: &str| row(k, "", RowAction::None, false);
        let rows = [
            heading("Move"),
            keys("h / ←"),
            heading(""),
            heading("Dialogue"),
            keys("r"),
            heading(""),
            heading("Commands"),
            keys(":vol 80"),
            heading("Mouse"),
            keys("Scroll"),
        ];
        assert_eq!(key_columns(&rows), [5, 5, 5, 5, 5, 5, 7, 7, 6, 6]);
    }

    #[test]
    fn keys_are_written_as_somebody_presses_them() {
        for (key, label) in [
            ("shift-left", "Shift-←"),
            ("ctrl-alt-up", "Ctrl-Alt-↑"),
            ("alt-h", "Alt-h"),
            ("esc", "Esc"),
            ("G", "G"),
        ] {
            assert_eq!(key_label(key), label);
        }
    }

    #[test]
    fn time_at_maps_both_ends() {
        let l = Layout {
            bar: Some(Rect::new(10, 5, 101, 1)),
            ..Layout::default()
        };
        assert_eq!(l.time_at(10, Some(100.0)), Some(0.0));
        assert_eq!(l.time_at(110, Some(100.0)), Some(100.0));
        assert_eq!(l.time_at(60, Some(100.0)), Some(50.0));
        assert_eq!(l.time_at(500, Some(100.0)), Some(100.0));
        assert_eq!(l.time_at(60, None), None);
    }

    #[test]
    fn hit_prefers_the_topmost_item() {
        let mut l = Layout::default();
        l.items.push(Item {
            rect: Rect::new(0, 0, 20, 1),
            spans: vec![],
            hit: Some(Hit::Panel),
            panel: true,
        });
        l.items.push(Item {
            rect: Rect::new(2, 0, 3, 1),
            spans: vec![],
            hit: Some(Hit::Button(ActionId::Mute)),
            panel: true,
        });
        assert_eq!(l.hit(3, 0), Some(Hit::Button(ActionId::Mute)));
        assert_eq!(l.hit(10, 0), Some(Hit::Panel));
        assert_eq!(l.hit(10, 3), None);
    }
}
