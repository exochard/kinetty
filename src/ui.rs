//! Layout and drawing. [`layout`] turns state into a list of positioned
//! items; [`draw`] paints exactly that list and [`Layout::hit`] answers mouse
//! clicks from it, so what is drawn is what is clickable.

use std::sync::atomic::Ordering;
use std::time::Instant;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Widget};

use self::clip::layout_clip;
use self::controls::{
    layout_foot, layout_one_row, layout_plate, layout_state, layout_timeline, plate_top, status_note,
};
use self::menu::layout_menu;
use self::palette::{Role, on_film, style};
use crate::actions::ActionId;
use crate::app::App;
use crate::config::{Glyphs, TimeFormat};
use crate::halo::Stand;
use crate::kitty::Placement;
use crate::term::Size;
use crate::text::{clock, letters, width};

pub use self::clip::{ClipPlace, clip_fits};
pub use self::controls::skip_offer;
pub use self::menu::{RowAction, menu_rows};
pub use self::palette::line_colours;

mod clip;
mod controls;
mod menu;
mod palette;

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
    /// The rows where controls stand on the film, or would.
    pub rows_on_film: Vec<u16>,
    /// A film was on the screen when this was laid out.
    has_film: bool,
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

    /// The cells of the film that controls can stand on. The pictures of a
    /// clip have none.
    fn film(&self) -> Option<Rect> {
        self.video_cells.filter(|_| self.has_film && self.clip.is_none())
    }

    /// The letters on the film.
    pub fn stand(&self) -> Stand {
        let film = self
            .film()
            .filter(|_| !self.rows_on_film.is_empty())
            .unwrap_or_default();
        let mut stand = Stand {
            film,
            ..Stand::default()
        };
        let clip = |r: Rect| {
            let r = r.intersection(film);
            (r.x, r.right(), r.y)
        };
        stand.line = self.bar.filter(|bar| bar.intersects(film)).map(clip);
        let mut cells = std::collections::BTreeSet::new();
        for item in self.items.iter().filter(|i| i.panel && i.rect.intersects(film)) {
            let mut x = item.rect.x;
            if self.bar.is_some_and(|bar| bar.y == item.rect.y) {
                for (text, role) in &item.spans {
                    for (sign, wide) in letters(text) {
                        // What comes later in the list stands on what came before.
                        stand.gaps.retain(|gap| *gap != x);
                        if sign == " " {
                            stand.gaps.push(x);
                        }
                        if matches!(role, Role::Head | Role::Tick(_) | Role::Chosen | Role::Mark) {
                            stand.signs.push(x);
                        }
                        x += wide as u16;
                    }
                }
                continue;
            }
            for (letter, wide) in item.spans.iter().flat_map(|(text, _)| letters(text)) {
                let next = x + wide as u16;
                if !letter.trim().is_empty() {
                    cells.extend(
                        (x..next)
                            .filter(|x| film.contains((*x, item.rect.y).into()))
                            .map(|x| (item.rect.y, x)),
                    );
                }
                x = next;
            }
        }
        for (row, x) in cells {
            match stand.words.last_mut() {
                // Words with one space between them are one.
                Some((_, end, last)) if *last == row && x <= *end + 1 => *end = x + 1,
                _ => stand.words.push((x, x + 1, row)),
            }
        }
        stand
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
    // Without colour nothing darkens the picture behind the controls.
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
    // Sound alone, or a film that has yet to begin, leaves the screen empty.
    l.has_film = app.renderer_stats.frames.load(Ordering::Relaxed) > 0;
    if !app.ui.no_color {
        let title = plate_top(&l);
        let rows = (title..title + 1).chain(c.y.saturating_sub(2)..rows);
        l.rows_on_film = rows.filter(|y| l.over_picture(Rect::new(0, *y, cols, 1))).collect();
    }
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
        let mut whole = usize::from(c.w).saturating_sub(2);
        if let Some(text) = app.saving_badge() {
            let w = width(&text) + 2;
            whole = whole.saturating_sub(w + 1);
            let x = c.right().saturating_sub(w as u16);
            push(
                &mut l.items,
                x,
                c.y + 1,
                vec![(format!(" {text} "), Role::Accent)],
                None,
                true,
            );
        }
        let text = format!(" {} ", note.fit(whole, g.ell));
        push(&mut l.items, c.x, c.y + 1, vec![(text, note.role)], None, true);
    }
    if let (Some(menu), Some(pane)) = (app.ui.menus.last(), pane) {
        layout_menu(app, menu, &mut l, pane, beside);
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
        // Text stands on the terminal itself, except where the pictures of a
        // clip are. What of it is on the film gets no paint either.
        let panel = item.panel && (!palette.own || l.clip.is_some() && l.over_picture(r));
        let film = l
            .film()
            .map(|film| film.intersection(r))
            .filter(|film| item.panel && !nc && !film.is_empty());
        if panel && item.spans.is_empty() {
            f.render_widget(Block::default().style(style(Role::Text, true)), r);
        }
        let line = |look: &dyn Fn(Role) -> Style| {
            let spans = item.spans.iter().map(|(t, role)| Span::styled(t.clone(), look(*role)));
            Paragraph::new(Line::from(spans.collect::<Vec<_>>()))
        };
        if !item.spans.is_empty() {
            f.render_widget(line(&|role| style(role, panel)), r);
        }
        if let Some(film) = film {
            let mut cells = Buffer::empty(r);
            line(&|role| on_film(&palette, role)).render(r, &mut cells);
            for at in film.positions() {
                f.buffer_mut()[at] = cells[at].clone();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::palette::Role;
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
    fn a_preview_has_a_size_that_fits_whatever_the_film_claims() {
        assert_eq!(preview_size(2560, 1440, 16.0 / 9.0), (360, 203));
        assert_eq!(preview_size(810, 1440, 9.0 / 16.0), (160, 288));
        for aspect in [1e-7, 1e-3, 0.2, 5.0, 1e3, 1e7] {
            let (w, h) = preview_size(2560, 1440, aspect);
            assert!((4..=360).contains(&w) && (2..=720).contains(&h), "{aspect}: {w}x{h}");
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
}
