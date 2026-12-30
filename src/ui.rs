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
    /// A clip's end, by its picture, and the strip around both.
    ClipEnd(usize),
    ClipStrip,
}

/// What a cell of the timeline belongs to.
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
    /// The line between the picture and a panel, and the one under its title.
    Edge,
    /// The timeline: its cells, a spoken line, the one under the cursor, the
    /// letter of a mark and the play head.
    Line(Part),
    Tick(Part),
    Chosen,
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
    /// The cell of the timeline the pointer or a precise seek is at.
    pub cursor: Option<usize>,
    /// What each cell of the timeline is, whatever stands on it.
    line: Vec<Role>,
    /// The state and the time, where the time under the cursor has their place.
    aside: Option<Spans>,
    /// The time over the timeline, and the column it is for.
    pub hover_tip: Option<(Rect, u16)>,
    controls_top: Option<u32>,
    /// Where the picture over that time begins.
    preview_top: Option<u32>,
    pub menu: Option<Rect>,
    /// First visible row of the open panel, and how many it has room for.
    pub menu_first: usize,
    menu_rows: usize,
    pub video_cells: Option<Rect>,
    pub clip: Option<ClipPlace>,
}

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

    /// Topmost item under a cell. Words beside the timeline are not part of it.
    pub fn hit(&self, col: u16, row: u16) -> Option<Hit> {
        let beside = self.bar.is_some_and(|bar| bar.y != row);
        let words = |i: &&Item| beside && i.panel && !i.spans.is_empty();
        let panel = self.menu.is_some_and(|menu| menu.contains((col, row).into()));
        self.items
            .iter()
            .rev()
            .filter(|i| i.hit.is_some() || words(i))
            .find(|i| i.rect.contains((col, row).into()))
            .map(|i| i.hit.clone().unwrap_or(if panel { Hit::Panel } else { Hit::Video }))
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
    fn set_video(&mut self, size: Size, px: (u32, u32, u32, u32)) {
        self.video_px = px;
        let (cw, ch) = (size.cell_w(), size.cell_h());
        let (left, top) = (px.0 / cw, px.1 / ch);
        self.video_cells = Some(Rect::new(
            left as u16,
            top as u16,
            ((px.0 + px.2).div_ceil(cw) - left) as u16,
            ((px.1 + px.3).div_ceil(ch) - top) as u16,
        ));
    }

    /// Whether a picture may lie under some of these cells.
    fn over_picture(&self, rect: Rect) -> bool {
        self.video_cells.is_some_and(|cells| cells.intersects(rect))
    }
}

struct Glyph {
    /// The timeline: what has played, what is buffered and the rest, a loop, a
    /// spoken line, the one under the cursor, the play head, and where a clip
    /// plays.
    parts: [char; 3],
    looped: char,
    tick: char,
    chosen: char,
    head: char,
    stem: &'static str,
    split: &'static str,
    /// The line beside a panel, where the cursor is.
    pip: &'static str,
    rule: &'static str,
    /// Left edge of the row under the cursor.
    edge: &'static str,
    /// An end of a clip.
    post: &'static str,
    /// The cursor on a line without a wave.
    here: &'static str,
    ell: bool,
}

const UNICODE: Glyph = Glyph {
    parts: ['━', '─', '─'],
    looped: '═',
    tick: '┼',
    chosen: '┃',
    head: '╋',
    stem: "│",
    split: "│",
    pip: "┣",
    rule: "─",
    edge: "┃",
    post: "┃",
    here: "●",
    ell: false,
};

const ASCII: Glyph = Glyph {
    parts: ['=', '-', '-'],
    looped: '~',
    tick: '|',
    chosen: 'v',
    head: '#',
    stem: "|",
    split: "|",
    pip: "+",
    rule: "-",
    edge: ">",
    post: "|",
    here: "o",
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

/// The three rows of the controls: the timeline, what hangs on the play head
/// above it, and what stands below it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    /// First column and width of the text and the timeline.
    x: u16,
    w: u16,
    /// The row of the timeline.
    y: u16,
}

/// Lines longer than this pull what belongs together apart.
const MEASURE: u16 = 180;

impl Place {
    /// Under a picture that ends at row `end`, in the columns of `area`. With
    /// too little space there the lowest rows are taken from the picture.
    fn under(area: Rect, end: u16) -> Self {
        let w = if area.width < 40 {
            area.width
        } else {
            (area.width - 4).min(MEASURE)
        };
        let free = area.bottom().saturating_sub(end);
        Place {
            x: area.x + (area.width - w) / 2,
            w,
            // From seven rows on the wave keeps off the picture.
            y: match free {
                7.. => end + 3,
                5.. => end + 2,
                _ => area.bottom() - 2,
            },
        }
    }

    fn right(&self) -> u16 {
        self.x + self.w
    }
}

/// How the screen is shared: the picture's cells, the panel's, and whether
/// they lie side by side.
fn share(app: &App) -> (Rect, Option<Rect>, bool) {
    let s = app.ui.size;
    let whole = Rect::new(0, 0, s.cols, s.rows);
    if app.ui.menus.is_empty() {
        return (whole, None, false);
    }
    // The same for every panel, so the picture keeps its size from one to the next.
    let want = (s.cols / 5).clamp(46, 72);
    if s.cols >= 100 {
        let (video, pane) = split(s.cols, s.rows, want, 0);
        // Air above and below, where there is some to give.
        let air = u16::from(s.rows >= 30);
        let pane = Rect::new(pane.x, air, pane.width.saturating_sub(air), s.rows - 2 * air);
        return (video, Some(pane), true);
    }
    // Above the controls, with air between all three where there is some.
    let air = u16::from(s.rows >= 24);
    let bottom = if s.rows >= 6 { s.rows - 3 - air } else { s.rows - 1 };
    let (mut video, pane) = split(s.cols, bottom, want, s.rows);
    video.height = video.height.saturating_sub(air);
    (video, Some(pane), false)
}

pub fn layout(app: &App, now: Instant) -> Layout {
    let s = app.ui.size;
    let g = glyphs(app);
    let mut l = Layout::default();
    let (cols, rows) = (s.cols, s.rows);
    let aspect = app.media.aspect().unwrap_or(16.0 / 9.0);
    if let Some(clip) = &app.ui.clip {
        layout_clip(app, clip, &mut l, aspect, g);
        return l;
    }
    let (mut area, pane, beside) = share(app);
    let columns = Rect::new(area.x, 0, if beside { area.width } else { cols }, rows);
    // Without colour the cells of the controls cannot cover a picture.
    if app.ui.no_color {
        let (above, below) = match rows {
            12.. => (1, 3),
            6.. => (0, 3),
            _ => (0, 1),
        };
        area.y += above;
        area.height = area.height.min(rows.saturating_sub(below)).saturating_sub(above);
    }
    l.set_video(s, video_rect(s, area, app.ui.full_terminal, aspect));
    if cols < 10 || rows < 2 {
        return l;
    }
    let visible = app.controls_visible(now);
    let t = app.shown_time().unwrap_or(0.0);
    let note = status_note(app, g);
    let end = if pane.is_some() && !beside {
        rows
    } else {
        l.video_cells.map_or(rows, |cells| cells.bottom())
    };
    let c = Place::under(columns, end);
    if rows < 6 {
        layout_one_row(app, &mut l, visible, t, note, g);
    } else if visible {
        // A row of air between a picture that reaches this far and the words.
        let air = u16::from(rows >= 30);
        for y in c.y - 1 - air..=c.y + 1 {
            l.items.push(blank(Rect::new(columns.x, y, columns.width, 1)));
        }
        l.controls_top = Some(u32::from(c.y - 1 - air) * s.cell_h());
        if (app.settings.ui.timeline || app.ui.precision.is_some()) && app.media.can_seek() {
            layout_timeline(app, &mut l, c, columns, t, g);
        }
        layout_state(app, &mut l, c, t);
        // Low windows and stacked panels have no row for the name of the film.
        let plate = rows >= 12 && (beside || pane.is_none());
        layout_foot(app, &mut l, c, t, note, plate, g);
        if plate {
            layout_plate(app, &mut l, columns, c, g);
        }
    } else if let Some(note) = note {
        // Over a playing picture only the words take cells.
        l.controls_top = Some(u32::from(c.y + 1) * s.cell_h());
        let text = format!(" {} ", fit(&note.text, usize::from(c.w).saturating_sub(2), g.ell));
        push(&mut l.items, c.x, c.y + 1, vec![(text, note.role)], None, true);
    }
    if let (Some(menu), Some(pane)) = (app.ui.menus.last(), pane) {
        layout_menu(app, menu, &mut l, pane, beside);
    }
    l
}

/// Whether two pictures and a line have room.
pub fn clip_fits(s: Size) -> bool {
    s.cols >= 40 && s.rows >= 12
}

const ENDS: [&str; 2] = ["Start", "End"];

/// The first and the last picture of a clip side by side with what is said
/// there, and under them the film around it: small pictures, a line from end to
/// end, and the times.
fn layout_clip(app: &App, clip: &crate::clip::Clip, l: &mut Layout, aspect: f64, g: &Glyph) {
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
    layout_clip_times(clip, l, line, [a, b], fits, g);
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
fn layout_clip_times(clip: &crate::clip::Clip, l: &mut Layout, line: Rect, at: [u16; 2], fits: f64, g: &Glyph) {
    let y = line.y + 1;
    let times = clip.ends.map(crate::timeline::timestamp);
    let long = own(g, format!("{:.3} s", clip.length()));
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
    let whole = usize::from(r.width);
    if let Some(note) = status_note(app, g) {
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
        "Enter save",
        "Esc back",
    ];
    let chosen = app.clip_slot().and_then(|slot| app.media.track(slot));
    if chosen.is_none() {
        keys.retain(|key| !key.starts_with("s "));
    }
    // A tall window has a second row for them. In a low one, what it can best
    // do without goes first.
    let mut r = r;
    if width(&keys.join("  ")) > whole && app.ui.size.rows >= 30 {
        let first = (1..keys.len()).rev().find(|n| width(&keys[..*n].join("  ")) <= whole);
        let rest = keys.split_off(first.unwrap_or(keys.len()));
        push(&mut l.items, r.x, r.y, hint_spans(&keys.join("  ")), None, true);
        (keys, r.y) = (rest, r.y + 1);
    }
    for spare in ["s subtitles", "H L second", "Tab other end", "h l frame"] {
        if width(&keys.join("  ")) <= whole {
            break;
        }
        keys.retain(|key| *key != spare);
    }
    let x = push(&mut l.items, r.x, r.y, hint_spans(&keys.join("  ")), None, true);
    let mut facts: Spans = Vec::new();
    if let Some(track) = chosen {
        let name = if clip.captions {
            short_lang(track.id, &track.lang, &track.title, g.ell)
        } else {
            "off".into()
        };
        facts.extend([("subs ".into(), Role::Accent), (name, Role::Text)]);
    }
    let used = facts.iter().map(|(text, _)| width(text)).sum::<usize>() + 3;
    let room = usize::from(r.right().saturating_sub(x + 2));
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

/// What the player does, in a word.
fn state(app: &App) -> (&'static str, Role) {
    if app.ui.waiting {
        ("WAIT", Role::Warning)
    } else if app.media.paused {
        ("PAUSE", Role::Accent)
    } else {
        ("PLAY", Role::Accent)
    }
}

const PAUSE: Option<Hit> = Some(Hit::Button(ActionId::TogglePause));

/// The state and the time, over the play head.
fn layout_state(app: &App, l: &mut Layout, c: Place, t: f64) {
    let (word, tone) = state(app);
    let mut flag = vec![(word.to_string(), tone)];
    let reason = app.ui.waiting.then(|| format!("  {}", waits_for(app)));
    let Some(bar) = l.bar else {
        // Nothing to hang it on: a stream without a length, or no timeline.
        let time = match (app.media.can_seek(), app.media.duration) {
            (true, Some(_)) => {
                let (left, right) = time_label(app, t);
                format!("  {left} / {right}")
            }
            _ if app.media.ready() && app.media.duration.is_none() => "  live".into(),
            _ => format!("  {}", clock(t)),
        };
        flag.push((time, Role::Text));
        flag.extend(reason.map(|text| (text, Role::Warning)));
        push(&mut l.items, c.x, c.y, flag, PAUSE, true);
        return;
    };
    if app.ui.precision.is_some() {
        return;
    }
    let y = c.y - 1;
    let head = bar.x + crate::timeline::column_at(t, bar.width.into(), app.media.duration.unwrap_or(1.0)) as u16;
    let (left, right) = time_label(app, t);
    flag.push((format!("  {left}"), Role::Text));
    flag.extend(reason.map(|text| (text, Role::Warning)));
    let wide = |flag: &Spans| flag.iter().map(|(text, _)| width(text) as u16).sum::<u16>();
    let end = width(&right) as u16;
    // Without a wave the time under the cursor stands in this row.
    let tip = l.hover_tip.map(|(tip, _)| tip).filter(|tip| tip.y == y);
    let clear = |from: u16, w: u16| {
        let away = |at: u16| from + w + CLEAR < at || at + CLEAR < from;
        let apart = |tip: Rect| from + w < tip.x || tip.right() < from;
        tip.is_none_or(|tip| apart(tip) && l.cursor.is_none_or(|at| away(bar.x + at as u16)))
    };
    // From the head on, or up to it where there is no room.
    let places = |w: u16| {
        let after = Some(head).filter(|x| x + w <= c.right());
        let before = (head + 1).checked_sub(w).filter(|x| *x >= c.x);
        [after, before].into_iter().flatten()
    };
    if places(wide(&flag)).next().is_none() {
        flag.truncate(2);
    }
    let w = wide(&flag);
    let first = places(w).next().unwrap_or(c.x);
    let place = places(w).find(|x| clear(*x, w));
    let place = place.or((l.cursor.is_none() && clear(first, w.min(c.w))).then_some(first));
    if place.is_none() {
        l.aside = Some(flag.clone());
    }
    let end_clear = clear(c.right() - end.min(c.w), end);
    let last = place.map_or(0, |x| x + w);
    if let Some(x) = place {
        if l.cursor.is_none() {
            // Coming along the row, the pointer reaches the flag before the time
            // under it takes its place.
            let from = x.saturating_sub(CLEAR + 1).max(bar.x);
            let to = (x + w + CLEAR + 1).min(bar.right());
            l.items.push(Item {
                rect: Rect::new(from, y, to - from, 1),
                spans: Vec::new(),
                hit: Some(Hit::Video),
                panel: false,
            });
        }
        push(&mut l.items, x, y, flag, PAUSE, true);
    }
    if end_clear && last + 2 + end <= c.right() {
        push(&mut l.items, c.right() - end, y, vec![(right, Role::Muted)], None, true);
    }
}

/// How close to the cursor text over the timeline may come.
const CLEAR: u16 = 12;

/// What differs from normal, with what turns it back.
fn differs(app: &App, g: &Glyph) -> Vec<(String, Role, Option<Hit>)> {
    let mut out: Vec<(String, Role, Option<Hit>)> = Vec::new();
    if let Some(start) = app.nav.loop_start {
        let end = app.nav.loop_end.map(clock).unwrap_or_default();
        let text = own(g, format!("loop {}–{end}", clock(start)));
        out.push((text, Role::Accent, Some(Hit::Button(ActionId::Loop))));
    }
    if app.media.mute {
        out.push(("muted".into(), Role::Accent, Some(Hit::Button(ActionId::Mute))));
    } else if (app.volume() - 100.0).abs() > 0.5 {
        out.push((format!("vol {:.0}", app.volume()), Role::Text, None));
    }
    if (app.speed() - 1.0).abs() > 0.001 {
        let text = own(g, format!("{:.2}×", app.speed()));
        out.push((text, Role::Text, Some(Hit::Button(ActionId::SpeedReset))));
    }
    out
}

/// Under the timeline: the command line, a precise seek or a message, else the
/// chapter below the play head. What differs from normal stands at the end.
fn layout_foot(app: &App, l: &mut Layout, c: Place, t: f64, note: Option<Note>, plate: bool, g: &Glyph) {
    let y = c.y + 1;
    if let Some(ed) = &app.ui.prompt {
        return layout_prompt(app, l, ed, c, g);
    }
    if let Some(p) = app.ui.precision.filter(|_| note.is_none()) {
        return layout_precise(l, p, c, g);
    }
    let mut right = differs(app, g);
    let wide = |right: &[(String, Role, Option<Hit>)]| right.iter().map(|(t, ..)| width(t) + 2).sum::<usize>();
    let whole = usize::from(c.w);
    if let Some(note) = note {
        while width(&note.text) + wide(&right) > whole && right.pop().is_some() {}
        let text = match note.short {
            Some(short) if width(&note.text) > whole => short,
            _ => note.text,
        };
        push(
            &mut l.items,
            c.x,
            y,
            vec![(fit(&text, whole, g.ell), note.role)],
            None,
            true,
        );
    } else {
        let head = l.bar.map(|bar| {
            let d = app.media.duration.unwrap_or(1.0);
            bar.x + crate::timeline::column_at(t, bar.width.into(), d) as u16
        });
        while wide(&right) > whole / 2 && right.pop().is_some() {}
        let limit = c.right() - wide(&right) as u16;
        let aside = l.aside.take();
        let chapter = app.current_chapter_title(t).unwrap_or_default();
        let offers: Vec<String> = skip_offer(app).into_iter().flatten().collect();
        // An offer says itself what plays now.
        let name = match plate {
            // The time under the cursor names the chapter it is in.
            _ if aside.is_some() => aside.iter().flatten().map(|(text, _)| text.as_str()).collect(),
            true if offers.is_empty() => chapter,
            true => String::new(),
            false => app.display_title(),
        };
        let gap = |name: &str| if name.is_empty() { 0 } else { 2 };
        // From the head on, or up to it when there is more room.
        let after = head.unwrap_or(c.x);
        let room_after = usize::from(limit.saturating_sub(after));
        let edge = head.map_or(c.x, |head| (head + 1).min(limit));
        let room_before = usize::from(edge.saturating_sub(c.x));
        let need = |offer: &str| width(&name) + if offer.is_empty() { 0 } else { gap(&name) + width(offer) };
        let most = room_after.max(room_before);
        let least = |offer: &str| width(offer) + if name.is_empty() { 0 } else { 2 + width(&name).min(8) };
        let offer = offers
            .iter()
            .find(|offer| need(offer) <= most)
            .or(offers.iter().find(|offer| least(offer) <= most))
            .or(offers.last().filter(|offer| width(offer) <= most))
            .cloned()
            .unwrap_or_default();
        let before = need(&offer) > room_after && room_before > room_after;
        let room = if before { room_before } else { room_after };
        let left = room.saturating_sub(if offer.is_empty() { 0 } else { width(&offer) + 2 });
        let name = if left < 2 {
            String::new()
        } else {
            fit(&name, left, g.ell)
        };
        let all = width(&name)
            + if offer.is_empty() {
                0
            } else {
                gap(&name) + width(&offer)
            };
        let mut x = if before { edge - all as u16 } else { after };
        if !name.is_empty() {
            let whole = |flag: &Spans| flag.iter().map(|(text, _)| width(text)).sum::<usize>() == width(&name);
            let (spans, hit) = match aside.filter(whole) {
                Some(flag) => (flag, PAUSE),
                None => (vec![(name, Role::Muted)], None),
            };
            x = push(&mut l.items, x, y, spans, hit, true) + 2;
        }
        if !offer.is_empty() {
            let mut spans = hint_spans(&offer);
            if let Some((last, _)) = spans.last_mut() {
                last.truncate(last.trim_end().len());
            }
            push(&mut l.items, x, y, spans, Some(Hit::Skip), true);
        }
    }
    let mut x = c.right() + 2 - wide(&right) as u16;
    for (text, role, hit) in right {
        x = push(&mut l.items, x, y, vec![(text, role)], hit, true) + 2;
    }
}

/// A precise seek: the place looked for, and the keys that move it.
fn layout_precise(l: &mut Layout, p: crate::timeline::Precision, c: Place, g: &Glyph) {
    // The timeline has the time over it, where there is one.
    let mut spans: Spans = Vec::new();
    if l.hover_tip.is_none() {
        spans.push((crate::timeline::timestamp(p.cursor) + "   ", Role::Text));
    }
    if p.zoom > 1.0 {
        spans.push((own(g, format!("zoom {}×   ", p.zoom)), Role::Text));
    }
    let used: usize = spans.iter().map(|(text, _)| width(text)).sum();
    let keys = "h l move  j k zoom  , . frame  Enter seek  Esc back";
    let room = usize::from(c.w).saturating_sub(used);
    // Whole hints only: half of one says nothing.
    let mut keys: Vec<&str> = keys.split("  ").collect();
    while !keys.is_empty() && width(&keys.join("  ")) > room {
        keys.pop();
    }
    if !keys.is_empty() {
        spans.extend(hint_spans(&keys.join("  ")));
    }
    push(&mut l.items, c.x, c.y + 1, spans, None, true);
}

/// The film's name and its tracks, centred over the picture.
fn layout_plate(app: &App, l: &mut Layout, columns: Rect, c: Place, g: &Glyph) {
    // As far from the picture as what stands below it.
    let top = l.video_cells.map_or(0, |cells| cells.y);
    let y = top.saturating_sub(3);
    let tracks = Some(Hit::Button(ActionId::Tracks));
    let name = |slot| {
        let track = app.media.track(slot)?;
        Some(short_lang(track.id, &track.lang, &track.title, g.ell))
    };
    let mut facts: Vec<(&str, String)> = Vec::new();
    let mut audio = app.media.tracks.iter().filter(|t| t.kind == TrackKind::Audio);
    if audio.clone().count() > 1 || audio.any(|t| !t.lang.is_empty()) {
        facts.push(("audio", name(Slot::Audio).unwrap_or_else(|| "off".into())));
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
        facts.push(("subs", text));
    }
    let title = app.display_title();
    let dot = own(g, " · ".into());
    let wide = |facts: &[(&str, String)]| {
        facts
            .iter()
            .map(|(what, which)| what.len() + 1 + width(which) + 2)
            .sum::<usize>()
            + usize::from(!facts.is_empty()) * (width(&dot) + 2)
    };
    let whole = usize::from(c.w);
    // The name keeps enough of itself to be known by.
    while width(&title).min(24) + wide(&facts) > whole && facts.pop().is_some() {}
    let title = fit(&title, whole.saturating_sub(wide(&facts)), g.ell);
    let all = (width(&title) + wide(&facts)).saturating_sub(2 * usize::from(!facts.is_empty())) as u16;
    let mut x = columns.x + columns.width.saturating_sub(all) / 2;
    let air = 1 + u16::from(columns.height >= 30);
    l.items.push(blank(Rect::new(columns.x, y, columns.width, air)));
    if !title.is_empty() {
        let mut name = vec![(title, Role::Text)];
        if !facts.is_empty() {
            name.push((format!(" {dot} "), Role::Edge));
        }
        x = push(&mut l.items, x, y, name, None, true);
    }
    for (what, which) in facts {
        let spans = vec![(format!("{what} "), Role::Accent), (which, Role::Text)];
        x = push(&mut l.items, x, y, spans, tracks.clone(), true) + 2;
    }
}

/// A window too low for more: the state, the time, and the film or a message.
fn layout_one_row(app: &App, l: &mut Layout, visible: bool, t: f64, note: Option<Note>, g: &Glyph) {
    let s = app.ui.size;
    let y = s.rows - 1;
    let c = Place {
        x: 0,
        w: s.cols,
        y: y - 1,
    };
    if !visible && app.ui.prompt.is_none() && note.is_none() {
        return;
    }
    l.controls_top = Some(u32::from(y) * s.cell_h());
    l.items.push(blank(Rect::new(0, y, s.cols, 1)));
    if let Some(ed) = &app.ui.prompt {
        return layout_prompt(app, l, ed, c, g);
    }
    if let Some(p) = app.ui.precision.filter(|_| note.is_none()) {
        return layout_precise(l, p, c, g);
    }
    let (word, tone) = state(app);
    let (left, right) = time_label(app, t);
    let time = if app.media.can_seek() && !right.is_empty() {
        format!("  {left} / {right}")
    } else if app.media.ready() && app.media.duration.is_none() {
        "  live".into()
    } else {
        format!("  {left}")
    };
    let mut x = 0;
    let mut end = s.cols;
    if visible {
        let mut flag = vec![(word.into(), tone), (time, Role::Text)];
        if app.ui.waiting {
            flag.push((format!("  {}", waits_for(app)), Role::Warning));
        }
        x = push(&mut l.items, 0, y, flag, PAUSE, true) + 2;
    }
    if visible && note.is_none() {
        // What differs from normal and what can be skipped, as far as the name
        // of the film keeps some room.
        let mut put = |text: String, role: Role, hit: Option<Hit>| {
            let w = width(&text) as u16;
            if x + 12 + w <= end {
                end -= w;
                push(&mut l.items, end, y, vec![(text, role)], hit, true);
                end -= 2;
            }
        };
        if let Some([_, short]) = skip_offer(app) {
            put(short, Role::Accent, Some(Hit::Skip));
        }
        for (text, role, hit) in differs(app, g).into_iter().rev() {
            put(text, role, hit);
        }
    }
    let (text, role) = note.map_or_else(|| (app.display_title(), Role::Muted), |note| (note.text, note.role));
    let room = usize::from(end.saturating_sub(x));
    if room >= 6 {
        push(&mut l.items, x, y, vec![(fit(&text, room, g.ell), role)], None, true);
    }
}

fn layout_prompt(app: &App, l: &mut Layout, ed: &crate::command::Editor, c: Place, g: &Glyph) {
    let y = c.y + 1;
    let spans = prompt_spans(ed, c.w.saturating_sub(1).into(), g.ell, app.ui.searching);
    let x = push(&mut l.items, c.x, y, spans, None, true);
    // Right after what is typed, where the eyes are.
    let x = x + 2;
    let room = usize::from(c.right().saturating_sub(x));
    let mut hint: Spans = Vec::new();
    let wrong = app.ui.message.as_ref().filter(|m| m.tone == Tone::Error);
    if let Some(wrong) = wrong.filter(|_| room >= 6) {
        hint.push((fit(&own(g, wrong.text.clone()), room, g.ell), Role::Danger));
    } else if !app.ui.searching && room >= 6 {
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

/// The timeline, and over it the time where a cursor is.
fn layout_timeline(app: &App, l: &mut Layout, c: Place, columns: Rect, t: f64, g: &Glyph) {
    let bar = Rect::new(c.x, c.y, c.w, 1);
    l.bar = Some(bar);
    let d = app.media.duration.unwrap_or(1.0).max(0.001);
    let waves = !g.ell && !app.ui.no_color;
    // One row is hard to hit, so what is free above and below it counts as
    // well.
    let over = Rect::new(c.x, c.y - c.y.min(1), c.w, c.y.min(1) + 2);
    let at = if let Some(p) = app.ui.precision {
        let (start, span) = p.window(d);
        Some((
            crate::timeline::column_at(p.cursor - start, c.w.into(), span) as u16,
            p.cursor,
        ))
    } else {
        let on = |&(col, row): &(u16, u16)| {
            let hit = app.ui.layout.hit(col, row);
            let button = matches!(hit, Some(Hit::Button(_) | Hit::Skip));
            // The time stays while the pointer is on what it covers.
            let stays = app.ui.layout.cursor.is_some() && over.contains((col, row).into()) && !button;
            app.ui.scrub.is_some() || stays || hit == Some(Hit::Timeline)
        };
        let hover = app
            .ui
            .hover
            .filter(on)
            .filter(|_| app.ui.menus.is_empty() && app.ui.prompt.is_none());
        let col = hover.map(|(col, _)| col.clamp(bar.x, bar.right() - 1) - bar.x);
        col.and_then(|col| {
            let under = l.time_at(bar.x + col, app.media.duration)?;
            Some((col, app.ui.scrub.map_or(under, |s| s.target)))
        })
    };
    l.cursor = at.map(|(col, _)| col.into());
    let reach = if app.ui.prompt.is_some() { bar } else { over };
    l.items.push(Item {
        rect: reach,
        spans: Vec::new(),
        hit: Some(Hit::Timeline),
        panel: false,
    });
    line_items(app, l, bar, t, g);
    let Some((col, at)) = at else { return };
    let col = bar.x + col;
    if let Some(p) = app.ui.precision.filter(|p| p.zoom > 1.0) {
        // A precise seek shows a part of the film; its ends say which.
        let (start, span) = p.window(d);
        let (from, to) = (clock(start), clock(start + span));
        let end = bar.right() - to.len() as u16;
        for (x, text) in [(bar.x, from), (end, to)] {
            if x + text.len() as u16 + CLEAR < col || col + CLEAR < x {
                push(&mut l.items, x, bar.y - 1, vec![(text, Role::Muted)], None, true);
            }
        }
    }
    // The state and the time keep the row between, where a wave marks the place.
    let up = if waves { 2 } else { 1 };
    let Some(y) = bar.y.checked_sub(up) else { return };
    let time = match app.ui.precision {
        Some(_) => crate::timeline::timestamp(at),
        None => clock(at),
    };
    let mut spans = vec![(format!(" {time} "), Role::Heading)];
    if let Some(chapter) = app.current_chapter_title(at) {
        spans.push((format!(" {chapter} "), Role::Muted));
    }
    let w = (spans.iter().map(|(t, _)| width(t) as u16).sum::<u16>()).min(columns.width);
    let x = (col + 1).saturating_sub(w / 2).clamp(columns.x, columns.right() - w);
    let r = Rect::new(x, y, w, 1);
    l.hover_tip = Some((r, col));
    l.controls_top = Some(u32::from(y) * app.ui.size.cell_h());
    if app.ui.thumb_asked.is_some() {
        l.preview_top = preview_y(app.ui.size, r, thumb_size(app).1);
    }
    l.items.push(Item {
        rect: r,
        spans,
        hit: Some(Hit::Timeline),
        panel: true,
    });
}

fn short_lang(id: i64, lang: &str, title: &str, ascii: bool) -> String {
    let lang = crate::text::language(lang);
    if !lang.is_empty() {
        crate::text::clean(lang)
    } else if !title.is_empty() {
        fit(&crate::text::clean(title), 10, ascii)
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

/// The timeline: a line with a gap where a chapter starts, which fills as the
/// film plays. Marks and the ends of a loop show their letter, and with the
/// dialogue open each spoken line has a tick.
fn line_items(app: &App, l: &mut Layout, bar: Rect, t: f64, g: &Glyph) {
    let w = usize::from(bar.width);
    let d = app.media.duration.unwrap_or(1.0).max(0.001);
    let (start, d) = app.ui.precision.map_or((0., d), |p| p.window(d));
    let inside = |x: f64| (start..=start + d).contains(&x);
    let col_of = |x: f64| crate::timeline::column_at(x - start, w, d);
    let time_of = |i: usize| start + crate::timeline::time_at(i, w, d);
    let head = inside(t).then(|| col_of(t));
    let played = |i: usize| {
        if t < start {
            false
        } else {
            head.is_none_or(|head| i < head)
        }
    };
    let looped = app.nav.loop_start.zip(app.nav.loop_end);
    let mut cells: Vec<(char, Role)> = (0..w)
        .map(|i| {
            let at = time_of(i);
            if looped.is_some_and(|(a, b)| at >= a && at <= b) {
                (g.looped, Role::Line(Part::Loop))
            } else if played(i) {
                (g.parts[0], Role::Line(Part::Played))
            } else if app.media.cached.iter().any(|(a, b)| at >= *a && at <= *b) {
                (g.parts[1], Role::Line(Part::Buffered))
            } else {
                (g.parts[2], Role::Line(Part::Rest))
            }
        })
        .collect();
    l.line = cells.iter().map(|(_, role)| *role).collect();
    // Chapters of the file, or the parts a caller marked when it has none.
    let mut parts: Vec<f64> = app.chapters().iter().map(|c| c.time).collect();
    if parts.is_empty() {
        parts = app.skip_ranges().iter().flat_map(|s| [s.start, s.end]).collect();
    }
    let gaps: Vec<usize> = parts
        .into_iter()
        .filter(|at| inside(*at))
        .map(col_of)
        .filter(|i| *i > 0)
        .collect();
    if let Some(menu) = app.ui.menus.last().filter(|m| m.kind == MenuKind::Dialogue) {
        let delay = app.subtitle_delay();
        let line = |i: usize| Some(app.nav.cue(i)?.start + delay).filter(|at| inside(*at)).map(col_of);
        for i in busy((0..app.nav.matches.len()).filter_map(line), w) {
            // The play head stands free of them.
            let beside = head.is_some_and(|head| i.abs_diff(head) < 2);
            if let Role::Line(part) = cells[i].1
                && !beside
            {
                cells[i] = (g.tick, Role::Tick(part));
            }
        }
        for i in &gaps {
            cells[*i] = (' ', Role::Text);
        }
        // Beside the head it would look like a second one.
        if let Some(i) = line(menu.cursor).filter(|i| head.is_none_or(|head| i.abs_diff(head) > 1)) {
            cells[i] = (g.chosen, Role::Chosen);
        }
    }
    for i in &gaps {
        if !matches!(cells[*i].1, Role::Chosen) {
            cells[*i] = (' ', Role::Text);
        }
    }
    let mut spans: Spans = Vec::new();
    for (glyph, role) in cells {
        match spans.last_mut() {
            Some(last) if last.1 == role => last.0.push(glyph),
            _ => spans.push((glyph.into(), role)),
        }
    }
    push(&mut l.items, bar.x, bar.y, spans, None, true);
    let marks = app.nav.marks.iter().map(|(name, time)| (*name, *time));
    let ends = [('A', app.nav.loop_start), ('B', app.nav.loop_end)];
    let ends = ends.into_iter().filter_map(|(name, time)| Some((name, time?)));
    let letters: Vec<(usize, char)> = marks
        .chain(ends)
        .filter(|(_, at)| inside(*at))
        .map(|(n, at)| (col_of(at), n))
        .collect();
    if let Some(head) = head {
        let cross = vec![(g.head.into(), Role::Head)];
        push(&mut l.items, bar.x + head as u16, bar.y, cross, None, true);
    }
    // Where no wave rises, a mark says where the cursor is.
    let flat = g.ell || app.ui.no_color;
    if let Some(at) = l.cursor.filter(|at| flat && Some(*at) != head) {
        push(
            &mut l.items,
            bar.x + at as u16,
            bar.y,
            vec![(g.here.into(), Role::Chosen)],
            None,
            true,
        );
    }
    // A letter at the play head takes its place.
    for (i, name) in &letters {
        push(
            &mut l.items,
            bar.x + *i as u16,
            bar.y,
            vec![(name.to_string(), Role::Mark)],
            None,
            true,
        );
    }
}

/// The columns with the most in them, at most a third of all. A film full of
/// talk would else have a fence for a timeline.
fn busy(columns: impl Iterator<Item = usize>, w: usize) -> Vec<usize> {
    let mut count = vec![0usize; w];
    for i in columns {
        count[i] += 1;
    }
    let most = count.iter().copied().max().unwrap_or(0);
    let from = (1..=most).find(|least| count.iter().filter(|n| *n >= least).count() <= w / 3);
    let from = from.unwrap_or(most.max(1));
    let full: Vec<usize> = (0..w).filter(|i| count[*i] >= from).collect();
    // Where all are alike, some stand for the others.
    let every = full.len().div_ceil((w / 3).max(1)).max(1);
    full.into_iter().step_by(every).collect()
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
                // The name shown with the controls, and the file it belongs to.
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

/// Keys in the accent colour, what they do beside them.
fn hint_spans(hints: &str) -> Spans {
    let key = |word: &str| word.chars().count() == 1 || ["Enter", "Esc", "Tab", "Space"].contains(&word);
    let mut spans = Vec::new();
    for hint in hints.split("  ") {
        let mut words = hint.split(' ').peekable();
        while let Some(word) = words.next_if(|w| key(w)) {
            spans.push((format!("{word} "), Role::Accent));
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

/// The lines a text was wrapped into, with what the search found in it marked,
/// also where a line ends in the middle of that. Letters are marked whole.
fn found_spans(text: &str, lines: &[String], query: &str, role: Role) -> Vec<Spans> {
    let mark = if matches!(role, Role::Row | Role::RowAccent) {
        Role::RowMatch
    } else {
        Role::Match
    };
    let small = |s: &str| s.chars().flat_map(char::to_lowercase).collect::<Vec<_>>();
    let letters_of: Vec<&str> = letters(text).map(|(letter, _)| letter).collect();
    // Every small letter with the place of the one it belongs to.
    let whole: Vec<(char, usize)> = letters_of
        .iter()
        .enumerate()
        .flat_map(|(i, letter)| small(letter).into_iter().map(move |c| (c, i)))
        .collect();
    let query = small(query);
    let mut found = vec![false; letters_of.len()];
    let mut at = 0;
    while !query.is_empty() && at + query.len() <= whole.len() {
        let part = &whole[at..at + query.len()];
        if part.iter().map(|(c, _)| c).eq(&query) {
            part.iter().for_each(|(_, i)| found[*i] = true);
            at += query.len();
        } else {
            at += 1;
        }
    }
    let mut next = 0;
    let mut spans = |line: &String| {
        let mut spans: Spans = Vec::new();
        for (letter, _) in letters(line) {
            // The space a line was broken at is in none.
            while letters_of.get(next).is_some_and(|other| *other != letter) {
                next += 1;
            }
            let role = if found.get(next) == Some(&true) { mark } else { role };
            next += 1;
            match spans.last_mut() {
                Some(last) if last.1 == role => last.0.push_str(letter),
                _ => spans.push((letter.to_owned(), role)),
            }
        }
        spans
    };
    lines.iter().map(&mut spans).collect()
}

/// Break text into lines of at most `w` columns, between words where it can.
fn wrap(text: &str, w: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    // Columns taken in the last one.
    let mut used = 0;
    for word in text.split_whitespace() {
        let line = lines.last_mut().expect("starts with one line");
        let wide = width(word);
        if !line.is_empty() && used + 1 + wide <= w {
            line.push(' ');
            line.push_str(word);
            used += 1 + wide;
            continue;
        }
        if !line.is_empty() {
            lines.push(String::new());
            used = 0;
        }
        // Languages without spaces, and long words, break anywhere.
        for (letter, wide) in letters(word) {
            if used + wide > w && used > 0 {
                lines.push(String::new());
                used = 0;
            }
            lines.last_mut().expect("starts with one line").push_str(letter);
            used += wide;
        }
    }
    lines
}

/// The name of the chapter that a line of dialogue is the first of.
fn chapter_before(app: &App, i: usize) -> Option<String> {
    let title = |i: usize| {
        let cue = app.nav.cue(i)?;
        app.current_chapter_title((cue.start + app.subtitle_delay()).max(0.0))
    };
    let own = title(i)?;
    let before = i.checked_sub(1).and_then(title);
    (before.as_ref() != Some(&own)).then_some(own)
}

/// A line of dialogue as its panel shows it.
struct Spoken {
    /// Starts a chapter of this name, which takes a row and one above it.
    chapter: Option<String>,
    lines: Vec<String>,
}

impl Spoken {
    fn rows(&self) -> usize {
        self.lines.len() + if self.chapter.is_some() { 2 } else { 0 }
    }
}

/// Dialogue rows around the cursor: the first cue shown, and each with its lines.
fn dialogue_window(app: &App, cursor: usize, body: usize, w: usize) -> (usize, Vec<Spoken>) {
    let spoken = |i: usize| {
        let lines = wrap(&app.nav.cue(i)?.text, w);
        let chapter = chapter_before(app, i);
        Some(Spoken { chapter, lines })
    };
    let mut first = cursor;
    let mut above = 0;
    // The line under the cursor shows whole wherever it can.
    let own = spoken(cursor).map_or(1, |line| line.rows());
    let most = (body / 2).min(body.saturating_sub(own));
    while let Some(rows) = first.checked_sub(1).and_then(spoken).map(|l| l.rows()) {
        if above + rows > most {
            break;
        }
        above += rows;
        first -= 1;
    }
    let mut shown: Vec<Spoken> = Vec::new();
    let mut used = 0;
    while used < body
        && let Some(cue) = spoken(first + shown.len())
    {
        used += cue.rows();
        shown.push(cue);
    }
    // Near the end the space below goes to earlier lines.
    while let Some(cue) = first
        .checked_sub(1)
        .and_then(spoken)
        .filter(|c| used + c.rows() <= body)
    {
        used += cue.rows();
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

/// A panel stands on the terminal's own background: a title over a rule, its
/// rows, and the keys at the foot. A line parts it from the picture beside it,
/// with a pip where the cursor is.
fn layout_menu(app: &App, menu: &crate::app::Menu, l: &mut Layout, pane: Rect, beside: bool) {
    let s = app.ui.size;
    let g = glyphs(app);
    let mut rows = menu_rows(app, &menu.kind);
    for r in &mut rows {
        r.label = own(g, std::mem::take(&mut r.label));
        r.value = own(g, std::mem::take(&mut r.value));
    }
    if s.cols < 16 || pane.height < 3 {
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
    if beside {
        for y in pane.y..pane.bottom() {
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
    // The rule, then the keys, go first where rows are few.
    let hints = pane.height >= 6 || usize::from(pane.height) >= rows.len() + 3;
    let ruled = pane.height >= 8;
    let head = 1 + u16::from(ruled) + u16::from(pane.height >= 30);
    let mut body = usize::from(pane.height - head) - usize::from(hints);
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
        (format!("{}{count} ", " ".repeat(gap)), Role::Muted),
    ];
    push(&mut l.items, x, pane.y, heading, Some(Hit::MenuBack), true);
    if ruled {
        let rule = g.rule.repeat(w.saturating_sub(2).into());
        push(&mut l.items, x + 1, pane.y + 1, vec![(rule, Role::Edge)], None, true);
    }
    if !selectable && rows.len() <= body {
        keys = "h close";
    }
    if hints {
        let keys = hint_spans(&fit(keys, w.saturating_sub(2).into(), g.ell));
        push(&mut l.items, x + 1, pane.bottom() - 1, keys, None, true);
    }
    l.menu_rows = body;
    let y = pane.y + head;
    // The row under the cursor has its sign on the line beside the panel, or
    // where there is none at its own left end.
    let edge = if beside { " " } else { g.edge };
    let pip = |items: &mut Vec<Item>, y: u16| {
        if beside {
            push(items, pane.x - 1, y, vec![(g.pip.into(), Role::Accent)], None, false);
        }
    };
    let group = |name: &str, room: usize| fit(&format!("{} {name}", g.rule.repeat(2)), room, g.ell);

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
        let now = app
            .nav
            .cue(spoken)
            .map(|cue| (cue.start + app.subtitle_delay()).max(0.0));
        let now = now.and_then(|t| app.current_chapter_title(t));
        let mut line = 0;
        for (i, shown) in shown.into_iter().enumerate().map(|(k, shown)| (first + k, shown)) {
            let Some(cue) = app.nav.cue(i) else { break };
            if let Some(chapter) = shown.chapter {
                line += usize::from(line > 0);
                // Not without the first of its lines.
                if line + 1 >= body {
                    break;
                }
                let role = if now.as_ref() == Some(&chapter) {
                    Role::Accent
                } else {
                    Role::Muted
                };
                let name = group(&chapter, text_w);
                push(
                    &mut l.items,
                    x + clock_w as u16 + 3,
                    y + line as u16,
                    vec![(name, role)],
                    None,
                    true,
                );
                line += 1;
            }
            let at = clock((cue.start + app.subtitle_delay()).max(0.0));
            let (edge, time_role, role) = match i {
                i if i == menu.cursor && i == spoken => (edge, Role::RowAccent, Role::RowAccent),
                i if i == menu.cursor => (edge, Role::RowAccent, Role::Row),
                i if i == spoken => (" ", Role::Accent, Role::Accent),
                _ => (" ", Role::Muted, Role::Text),
            };
            let marked = found_spans(&cue.text, &shown.lines, &app.nav.query, role);
            for (n, (text, marked)) in shown.lines.iter().zip(marked).enumerate() {
                if line >= body {
                    break;
                }
                let time = if n == 0 { at.as_str() } else { "" };
                let pad = " ".repeat(text_w.saturating_sub(width(text)));
                let mut spans = vec![(format!("{edge}{time:>clock_w$}  "), time_role)];
                spans.extend(marked);
                spans.push((format!("{pad} "), role));
                let yy = y + line as u16;
                push(&mut l.items, x, yy, spans, Some(Hit::MenuRow(i)), true);
                if i == menu.cursor {
                    pip(&mut l.items, yy);
                }
                line += 1;
            }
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
            if !r.label.is_empty() {
                push(
                    &mut l.items,
                    x + 1,
                    yy,
                    vec![(group(&r.label, inner + 2), Role::Muted)],
                    None,
                    true,
                );
            }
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
                vec![(key + &pad, Role::Accent), (does, Role::Text)],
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
            (true, true) => ((edge, Role::RowAccent), Role::RowAccent),
            (true, false) => ((edge, Role::RowAccent), Role::Row),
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
        if focused {
            pip(&mut l.items, yy);
        }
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

/// Where a preview goes: centred over its place on the timeline, above the time.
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

/// The colour of each cell of the timeline.
pub fn line_colours(app: &App) -> Vec<Rgb> {
    let palette = app.palette();
    let colour = |role: &Role| match style(&palette, false, *role, false).fg {
        Some(TColor::Rgb(r, g, b)) => [r, g, b],
        _ => palette.accent,
    };
    app.ui.layout.line.iter().map(colour).collect()
}

fn style(p: &Palette, nc: bool, role: Role, panel: bool) -> Style {
    if nc {
        let plain = Style::default();
        return match role {
            Role::Row | Role::RowAccent | Role::RowSwatch(_) | Role::Mark => plain.add_modifier(Modifier::REVERSED),
            Role::RowMatch => plain.add_modifier(Modifier::REVERSED | Modifier::BOLD | Modifier::UNDERLINED),
            Role::Match => plain.add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            Role::Title
            | Role::Accent
            | Role::Warning
            | Role::Heading
            | Role::Head
            | Role::Chosen
            | Role::Line(Part::Played | Part::Loop)
            | Role::Tick(Part::Played | Part::Loop) => plain.add_modifier(Modifier::BOLD),
            Role::Danger => plain.add_modifier(Modifier::BOLD | Modifier::REVERSED),
            Role::RowDanger => plain.add_modifier(Modifier::REVERSED | Modifier::UNDERLINED),
            Role::Line(Part::Rest) => plain.add_modifier(Modifier::DIM),
            Role::Text | Role::Muted | Role::Edge | Role::Line(_) | Role::Tick(_) | Role::Swatch(_) => plain,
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
    let bold = |fg: Rgb| base(fg).add_modifier(Modifier::BOLD);
    match role {
        Role::Swatch(Color::Rgb(r, g, b)) => base([r, g, b]),
        Role::RowSwatch(Color::Rgb(r, g, b)) => on([r, g, b], p.row),
        Role::Swatch(Color::Terminal) | Role::Text => base(p.text),
        Role::Muted => base(p.muted),
        Role::Accent => base(p.accent),
        Role::Title => bold(p.accent),
        Role::Heading | Role::Chosen => bold(p.text),
        Role::Head => bold(p.accent),
        Role::Match => base(p.accent).add_modifier(Modifier::UNDERLINED),
        Role::Warning => base(p.warning),
        Role::Danger => base(p.danger),
        Role::Edge => base(mix(p.muted, p.panel, 2, 5)),
        Role::Row | Role::RowSwatch(Color::Terminal) => on(p.text, p.row),
        Role::RowAccent => on(p.accent, p.row),
        Role::RowDanger => on(p.danger, p.row),
        Role::RowMatch => on(p.accent, p.row).add_modifier(Modifier::UNDERLINED),
        Role::Line(Part::Played | Part::Loop) | Role::Tick(Part::Played | Part::Loop) => base(p.accent),
        Role::Line(Part::Buffered) => base(mix(p.accent, p.panel, 4, 5)),
        Role::Line(Part::Rest) => base(mix(mix(p.accent, p.muted, 1, 2), p.panel, 5, 8)),
        Role::Tick(_) => base(p.muted),
        Role::Mark => on(p.panel, p.accent).add_modifier(Modifier::BOLD),
    }
}

pub fn draw(f: &mut Frame, app: &App, l: &Layout) {
    let area = f.area();
    let (palette, nc) = (app.palette(), app.ui.no_color);
    let style = |role, panel| style(&palette, nc, role, panel);
    // Blank everything first: cells over the video must stay empty so the
    // picture shows through.
    f.render_widget(Clear, area);
    for item in &l.items {
        let r = item.rect.intersection(area);
        if r.width == 0 || r.height == 0 {
            continue;
        }
        // Text stands on the terminal itself, except where a picture is.
        let panel = item.panel && (!palette.own || l.over_picture(r));
        if item.spans.is_empty() {
            if panel {
                f.render_widget(Block::default().style(style(Role::Text, true)), r);
            }
            continue;
        }
        let spans: Vec<Span> = item
            .spans
            .iter()
            .map(|(t, role)| Span::styled(t.clone(), style(*role, panel)))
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
                .map(|(text, role)| (text.trim().to_owned(), role == Role::Accent))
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
            let spans = found_spans(text, &[text.to_owned()], query, Role::Text)
                .remove(0)
                .into_iter();
            spans
                .map(|(t, role)| if role == Role::Match { format!("[{t}]") } else { t })
                .collect()
        };
        assert_eq!(marked("The tide turns the TIDE", "tide"), "The [tide] turns the [TIDE]");
        assert_eq!(marked("葬送のフリーレン", "フリー"), "葬送の[フリー]レン");
        assert_eq!(marked("tide", ""), "tide");
        assert_eq!(marked("ti", "tide"), "ti");
        assert_eq!(
            found_spans("tide", &["tide".into()], "tide", Role::Row)[0][0].1,
            Role::RowMatch
        );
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

    #[test]
    fn a_click_on_the_words_of_a_panel_stays_in_the_panel() {
        let pane = Rect::new(60, 0, 40, 30);
        let mut l = Layout {
            menu: Some(pane),
            video_cells: Some(Rect::new(0, 0, 59, 30)),
            bar: Some(Rect::new(0, 32, 100, 1)),
            ..Layout::default()
        };
        l.items.push(Item {
            hit: Some(Hit::Panel),
            ..blank(pane)
        });
        push(&mut l.items, 61, 5, vec![("Seek".into(), Role::Text)], None, true);
        push(
            &mut l.items,
            61,
            6,
            vec![("Volume".into(), Role::Text)],
            Some(Hit::MenuRow(1)),
            true,
        );
        push(&mut l.items, 10, 20, vec![("Film".into(), Role::Text)], None, true);
        assert!(matches!(l.hit(62, 5), Some(Hit::Panel)));
        assert!(matches!(l.hit(62, 6), Some(Hit::MenuRow(1))));
        assert!(matches!(l.hit(62, 9), Some(Hit::Panel)));
        assert!(matches!(l.hit(11, 20), Some(Hit::Video)));
    }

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

    #[test]
    fn without_colour_what_differs_still_looks_different() {
        let p = crate::config::Theme::default().palette(None, None);
        let look = |role| style(&p, true, role, false);
        assert_ne!(look(Role::Line(Part::Buffered)), look(Role::Line(Part::Rest)));
        for other in [Role::Accent, Role::Warning, Role::Text, Role::Match, Role::Row] {
            assert_ne!(look(Role::Danger), look(other));
        }
        for other in [Role::Row, Role::RowMatch, Role::RowAccent] {
            assert_ne!(look(Role::RowDanger), look(other));
        }
    }

    #[test]
    fn a_search_marks_whole_letters_and_goes_on_in_the_next_line() {
        let marked = |text: &str, w: usize, query: &str| {
            let lines = wrap(text, w);
            let spans = found_spans(text, &lines, query, Role::Text);
            for (line, spans) in lines.iter().zip(&spans) {
                assert_eq!(*line, spans.iter().map(|(t, _)| t.as_str()).collect::<String>());
            }
            let found = spans.into_iter().flatten().filter(|(_, role)| *role == Role::Match);
            found.map(|(t, _)| t).collect::<Vec<_>>()
        };
        assert_eq!(marked("The Quick brown fox", 9, "quick BROWN"), ["Quick", "brown"]);
        assert_eq!(marked("cafe\u{301} noir", 20, "e"), ["e\u{301}"]);
        assert_eq!(marked("cafe\u{301} noir", 20, "e\u{301} n"), ["e\u{301} n"]);
        assert_eq!(marked("葬送のフリーレン", 6, "のフ"), ["の", "フ"]);
        assert_eq!(marked("nothing", 20, ""), Vec::<String>::new());
        assert_eq!(short_lang(1, "", "A long name of a track", true), "A long ...");
    }

    #[test]
    fn long_lines_are_wrapped_in_no_time() {
        let start = std::time::Instant::now();
        let lines = wrap(&"é".repeat(300_000), 60);
        assert_eq!(lines.len(), 5000);
        assert_eq!(
            wrap(&"a b ".repeat(50_000), 199_999),
            [("a b ".repeat(50_000)).trim_end()]
        );
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
    }
}
