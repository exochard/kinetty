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
use crate::config::{Color, Controls, Glyphs, TimeFormat};
use crate::engine::TrackKind;
use crate::kitty::Placement;
use crate::term::Size;
use crate::text::{clock, fit, width};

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

/// Colour roles; the theme maps them to colours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Swatch(Color),
    Text,
    Muted,
    Accent,
    /// Selected or focused: accent background in colour, reverse otherwise.
    Selected,
    Danger,
    Played,
    Buffered,
    Rest,
    Marker,
    SkipZone,
    Handle,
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
    pub hover_tip: Option<Rect>,
    pub fade_y: Option<u32>,
    controls_top: Option<u32>,
    pub menu: Option<Rect>,
    /// First visible row of the open panel.
    pub menu_first: usize,
    pub video_cells: Option<Rect>,
}

impl Layout {
    /// mpv positions text relative to the picture, with 100 at the bottom.
    pub fn subtitle_position(&self) -> u32 {
        let (_, y, _, height) = self.video_px;
        let Some(top) = self.controls_top else { return 100 };
        if height == 0 {
            return 100;
        }
        top.saturating_sub(y).min(height) * 100 / height
    }

    /// Rows of the open panel that fit below its title.
    pub fn menu_body(&self) -> usize {
        self.menu.map_or(1, |rect| rect.height.saturating_sub(2).into())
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
    fn set_video(&mut self, size: Size, px: (u32, u32, u32, u32)) {
        self.video_px = px;
        let (cw, ch) = (size.cell_w(), size.cell_h());
        self.video_cells = Some(Rect::new(
            (px.0 / cw) as u16,
            (px.1 / ch) as u16,
            px.2.div_ceil(cw) as u16,
            px.3.div_ceil(ch) as u16,
        ));
    }
}

struct Glyph {
    played: char,
    rest: char,
    handle: char,
    marker: char,
    focus: &'static str,
    sep: &'static str,
    ell: bool,
}

const UNICODE: Glyph = Glyph {
    played: '━',
    rest: '─',
    handle: '╋',
    marker: ' ',
    focus: "›",
    sep: "·",
    ell: false,
};

const ASCII: Glyph = Glyph {
    played: '=',
    rest: '-',
    handle: '+',
    marker: ' ',
    focus: ">",
    sep: "-",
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

// Use the exact pixel extent, including any remainder below the last cell.
fn video_rect(s: Size, fill: bool, aspect: f64) -> (u32, u32, u32, u32) {
    let (avail_w, avail_h) = (s.px_w, s.px_h);
    if fill {
        return (0, 0, avail_w, avail_h);
    }
    let (mut w, mut h) = (avail_w, (f64::from(avail_w) / aspect).round() as u32);
    if h > avail_h {
        h = avail_h;
        w = ((f64::from(h) * aspect).round() as u32).min(avail_w);
    }
    let x = (avail_w - w) / 2;
    let y = (avail_h - h) / 2;
    (x, y, w, h)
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
    for (i, c) in before.char_indices().rev() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if w > room {
            break;
        }
        room -= w;
        start = i;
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
    l.set_video(
        s,
        video_rect(s, app.ui.full_terminal, app.media.aspect().unwrap_or(16.0 / 9.0)),
    );
    let (cols, rows) = (s.cols, s.rows);
    if cols < 10 || rows < 2 {
        return l;
    }
    let visible = app.controls_visible(now);
    let compact = rows < 8;
    let (timeline_y, status_y, prompt_y) = if compact {
        (rows - 2, rows - 2, rows - 1)
    } else {
        (rows - 3, rows - 2, rows - 1)
    };
    let t = app.shown_time().unwrap_or(0.0);

    if visible {
        // A fine rule for the timeline, split at chapters.
        if !compact && (app.settings.ui.timeline || app.ui.precision.is_some()) && app.media.can_seek() && cols >= 12 {
            let bar = Rect::new(1, timeline_y, cols - 2, 1);
            l.bar = Some(bar);
            let spans = timeline_spans(app, bar.width as usize, t, g);
            l.items.push(Item {
                rect: bar,
                spans,
                hit: Some(Hit::Timeline),
                panel: false,
            });
        }

        // Status: state, time, title on the left; languages on the right.
        let state = if app.media.buffering || !app.media.ready() {
            ("WAIT", Role::Muted)
        } else if app.media.paused {
            ("PAUSE", Role::Accent)
        } else {
            ("PLAY", Role::Accent)
        };
        let mut x = push(
            &mut l.items,
            1,
            status_y,
            vec![(format!(" {} ", state.0), state.1)],
            Some(Hit::Button(ActionId::TogglePause)),
            false,
        );
        let time = match (app.media.can_seek(), app.media.duration) {
            (true, Some(_)) => {
                let (left, right) = time_label(app, t);
                let both = format!("{left} / {right}");
                if usize::from(x) + width(&both) < cols.into() {
                    both
                } else {
                    left
                }
            }
            _ if app.media.ready() && app.media.duration.is_none() => "LIVE".into(),
            _ => clock(t),
        };
        let time_role = if app.ui.scrub.is_some() || app.ui.pending_seek.is_some() {
            Role::Accent
        } else {
            Role::Text
        };
        x = push(
            &mut l.items,
            x,
            status_y,
            vec![(format!("{time} "), time_role)],
            Some(Hit::Button(ActionId::Command)),
            false,
        );
        x += 2;

        let mut right: Vec<(Spans, Option<Hit>)> = Vec::new();
        if app.nav.loop_start.is_some() {
            right.push((
                vec![(
                    own(g, if app.nav.loop_end.is_some() { "A–B" } else { "A…" }.into()),
                    Role::Accent,
                )],
                Some(Hit::Button(ActionId::Loop)),
            ));
        }
        if app.media.mute {
            right.push((vec![("muted".into(), Role::Muted)], Some(Hit::Button(ActionId::Mute))));
        } else if (app.volume() - 100.0).abs() > 0.5 || app.ui.hover.is_some() && cols >= 80 {
            right.push((
                vec![
                    ("vol ".into(), Role::Muted),
                    (format!("{:.0}", app.volume()), Role::Text),
                ],
                Some(Hit::Button(ActionId::Mute)),
            ));
        }
        if (app.speed() - 1.0).abs() > 0.001 {
            right.push((
                vec![(own(g, format!("{:.2}×", app.speed())), Role::Text)],
                Some(Hit::Button(ActionId::SpeedReset)),
            ));
        }
        let audio = app.media.track(TrackKind::Audio);
        let sub = app
            .media
            .track(TrackKind::Sub)
            .map(|t| short_lang(t.id, &t.lang, &t.title));
        let audio_count = app.media.tracks.iter().filter(|t| t.kind == TrackKind::Audio).count();
        let has_subs = app.media.tracks.iter().any(|t| t.kind == TrackKind::Sub);
        let mut langs = Vec::new();
        if audio_count > 1 || (audio_count == 1 && audio.is_none_or(|t| !t.lang.is_empty() || !t.title.is_empty())) {
            let name = audio.map_or_else(|| "off".into(), |t| short_lang(t.id, &t.lang, &t.title));
            langs.push(("audio ".to_string(), Role::Accent));
            langs.push((name.to_uppercase(), Role::Accent));
        }
        if has_subs {
            if !langs.is_empty() {
                langs.push(("  ".into(), Role::Accent));
            }
            langs.push(("subs ".to_string(), Role::Accent));
            langs.push((sub.unwrap_or_else(|| "off".into()).to_uppercase(), Role::Accent));
        }
        if !langs.is_empty() {
            right.push((langs, Some(Hit::Button(ActionId::Tracks))));
        }
        let wide = |right: &[(Spans, Option<Hit>)]| -> u16 {
            let item = |sp: &Spans| sp.iter().map(|(t, _)| width(t) as u16).sum::<u16>() + 2;
            right.iter().map(|(sp, _)| item(sp)).sum()
        };
        // The time comes first; what does not fit beside it goes, languages before the rest.
        while x + wide(&right) > cols && right.pop().is_some() {}
        let right_w = wide(&right);
        let mut rx = cols.saturating_sub(right_w + 1);
        let title_room = rx.saturating_sub(x + 2) as usize;
        if title_room >= 6 {
            let mut title = app.display_title();
            if let Some(ch) = app.current_chapter_title(t)
                && title_room > width(&title) + width(&ch) + 4
            {
                title = format!("{title}  {} {ch}", g.sep);
            }
            push(
                &mut l.items,
                x,
                status_y,
                vec![(fit(&title, title_room, g.ell), Role::Text)],
                None,
                false,
            );
        }
        for (spans, hit) in right {
            rx = push(&mut l.items, rx + 2, status_y, spans, hit, false);
        }

        // Hover tip over the timeline: time and chapter under the pointer.
        if let (Some((hc, hr)), Some(bar)) = (app.ui.hover, l.bar)
            && hr == bar.y
            && hc >= bar.x
            && hc < bar.x + bar.width
            && let Some(ht) = l.time_at(hc, app.media.duration)
            && timeline_y > 0
        {
            let ht = app
                .ui
                .precision
                .map(|p| p.cursor)
                .or_else(|| app.ui.scrub.map(|s| s.target))
                .unwrap_or(ht);
            let mut spans = vec![(format!(" {} ", clock(ht)), Role::Text)];
            if let Some(ch) = app.current_chapter_title(ht) {
                spans.push((format!("{ch} "), Role::Muted));
            }
            let w: u16 = spans.iter().map(|(t, _)| width(t) as u16).sum();
            let w = w.min(cols);
            let tx = hc.saturating_sub(w / 2).min(cols - w);
            let r = Rect::new(tx, timeline_y - 1, w, 1);
            l.hover_tip = Some(r);
            l.items.push(Item {
                rect: r,
                spans,
                hit: None,
                panel: true,
            });
        }
    }

    // Bottom row: the command line, or a message and the current skip action.
    let skip = if app.media.can_seek() { app.active_skip() } else { None };
    if let Some(ed) = &app.ui.prompt {
        let x = push(
            &mut l.items,
            1,
            prompt_y,
            prompt_spans(ed, (cols - 2) as usize, g.ell, app.ui.searching),
            None,
            false,
        );
        let mut hint: Vec<(String, Role)> = Vec::new();
        if app.ui.searching {
            hint.push(("Find dialogue".into(), Role::Muted));
        } else {
            match app.preview(&ed.text) {
                Ok((text, _)) if !text.is_empty() => {
                    hint.push((own(g, text), Role::Accent));
                }
                Ok(_) => {}
                Err(_) if !ed.text.contains(' ') => {
                    let names: Vec<&str> = crate::command::names(&ed.text, &app.settings.aliases);
                    hint.push((fit(&names.join("  "), (cols / 2) as usize, g.ell), Role::Muted));
                    if !names.is_empty() {
                        hint.push(("   Tab ".into(), Role::Text));
                        hint.push(("complete".into(), Role::Muted));
                    }
                }
                Err(e) => {
                    let usage = crate::command::complete(&ed.text)
                        .first()
                        .map(|c| c.usage)
                        .unwrap_or("");
                    let msg = if ed.text.split_whitespace().count() < 2 {
                        usage.to_string()
                    } else {
                        e
                    };
                    hint.push((fit(&msg, (cols / 2) as usize, g.ell), Role::Muted));
                }
            }
        }
        let w: u16 = hint.iter().map(|(t, _)| width(t) as u16).sum();
        let hx = cols.saturating_sub(w + 1);
        if hx > x + 2 {
            push(&mut l.items, hx, prompt_y, hint, None, false);
        }
    } else if let Some(p) = app.ui.precision
        && app.ui.message.is_none()
    {
        let label = own(g, format!("{}  {}×", crate::timeline::timestamp(p.cursor), p.zoom));
        let hint = if cols >= 80 {
            "  h/l move  j/k zoom  ,/. frame  Enter seek  Esc back"
        } else {
            "  h/l  j/k  ,/.  Enter  Esc"
        };
        push(
            &mut l.items,
            1,
            prompt_y,
            vec![(label, Role::Accent), (hint.into(), Role::Muted)],
            None,
            false,
        );
    } else if visible || skip.is_some() || app.ui.message.is_some() {
        let row = if visible { prompt_y } else { rows - 1 };
        let mut left_end = 1;
        if let Some(prefix) = &app.nav.prefix {
            use crate::navigation::Prefix;
            let text = match prefix {
                Prefix::Count(n) => n.to_string(),
                Prefix::Beginning => "Beginning · press again".into(),
                Prefix::Repeat => "Repeat · :".into(),
            };
            left_end = push(&mut l.items, 1, row, vec![(own(g, text), Role::Text)], None, false) + 2;
        } else if let Some(m) = &app.ui.message {
            let role = if m.tone == Tone::Error {
                Role::Danger
            } else {
                Role::Text
            };
            let text = fit(&own(g, m.text.clone()), (cols as usize).saturating_sub(2), g.ell);
            left_end = push(&mut l.items, 1, row, vec![(text, role)], None, false) + 2;
        }
        let mut rx = cols.saturating_sub(1);
        if let Some(sk) = &skip {
            let key = app
                .settings
                .keys
                .keys_for(ActionId::Skip)
                .first()
                .cloned()
                .unwrap_or_default();
            let action = if key.is_empty() {
                sk.label.clone()
            } else {
                format!("{}  {}", own(g, key_label(&key)), sk.label)
            };
            let text = fit(&action, rx.saturating_sub(left_end + 2) as usize, g.ell);
            if !text.is_empty() {
                rx -= width(&text) as u16 + 2;
                push(
                    &mut l.items,
                    rx,
                    row,
                    vec![(format!(" {text} "), Role::Accent)],
                    Some(Hit::Skip),
                    false,
                );
            }
        }
    }

    if visible || app.ui.prompt.is_some() || skip.is_some() || app.ui.message.is_some() {
        let first = if visible { timeline_y } else { prompt_y };
        let top = l.bar.map_or(if visible { status_y } else { prompt_y }, |r| r.y);
        l.controls_top = Some(u32::from(top) * s.cell_h());
        l.fade_y = Some(u32::from(first.saturating_sub(2)) * s.cell_h());
    }
    if let Some(menu) = app.ui.menus.last() {
        layout_menu(app, menu, &mut l, timeline_y);
    }
    l
}

fn short_lang(id: i64, lang: &str, title: &str) -> String {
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
        other => other.replace("shift-left", "Shift ←").replace("shift-right", "Shift →"),
    }
}

/// One cell per character: played, buffered, rest, with markers.
fn timeline_spans(app: &App, w: usize, t: f64, g: &Glyph) -> Vec<(String, Role)> {
    let d = app.media.duration.unwrap_or(1.0).max(0.001);
    let (start, d) = app.ui.precision.map_or((0., d), |p| p.window(d));
    let inside = |x: f64| (start..=start + d).contains(&x);
    let col_of = |x: f64| crate::timeline::column_at(x - start, w, d);
    let mut cells: Vec<(char, Role)> = Vec::with_capacity(w);
    let head = col_of(app.ui.precision.map_or(t, |p| p.cursor));
    for i in 0..w {
        let at = start + crate::timeline::time_at(i, w, d);
        let buffered = app.media.cached.iter().any(|(a, b)| at >= *a && at <= *b);
        let role = if app
            .nav
            .loop_start
            .zip(app.nav.loop_end)
            .is_some_and(|(a, b)| at >= a && at <= b)
        {
            Role::Accent
        } else if i < head {
            Role::Played
        } else if buffered {
            Role::Buffered
        } else {
            Role::Rest
        };
        let glyph = if i < head || buffered { g.played } else { g.rest };
        cells.push((glyph, role));
    }
    for s in app.skip_ranges() {
        if s.end < start || s.start > start + d {
            continue;
        }
        let (a, b) = (col_of(s.start), col_of(s.end));
        for c in cells.iter_mut().take(b + 1).skip(a) {
            if c.1 == Role::Rest || c.1 == Role::Buffered {
                c.1 = Role::SkipZone;
            }
        }
    }
    for c in app.chapters().iter().skip(1) {
        let i = col_of(c.time);
        if i != head && inside(c.time) {
            cells[i] = (g.marker, Role::Marker);
        }
    }
    if app.ui.menus.last().is_some_and(|m| m.kind == MenuKind::Dialogue) {
        let delay = app.subtitle_delay();
        for cue in (0..app.nav.matches.len()).filter_map(|i| app.nav.cue(i)) {
            if inside(cue.start + delay) {
                cells[col_of(cue.start + delay)] = (if g.ell { '|' } else { '│' }, Role::Accent);
            }
        }
    }
    for (&name, &time) in &app.nav.marks {
        if inside(time) {
            cells[col_of(time)] = (name, Role::Marker);
        }
    }
    for (name, time) in [('A', app.nav.loop_start), ('B', app.nav.loop_end)] {
        if let Some(time) = time.filter(|t| inside(*t)) {
            cells[col_of(time)] = (name, Role::Accent);
        }
    }
    cells[head] = (g.handle, Role::Handle);
    // Merge equal neighbours into spans.
    let mut out: Vec<(String, Role)> = Vec::new();
    for (text, role) in cells {
        match out.last_mut() {
            Some(last) if last.1 == role => last.0.push(text),
            _ => out.push((text.to_string(), role)),
        }
    }
    out
}

/// A row of a menu: label on the left, value on the right.
#[derive(Clone, Debug)]
pub struct Row {
    pub label: String,
    pub value: String,
    pub action: RowAction,
    pub adjustable: bool,
    pub active: bool,
    pub heading: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RowAction {
    None,
    Track(TrackKind, Option<i64>),
    SubScale,
    SubPos,
    SubDelay,
    SubStyle,
    Speed,
    Language(TrackKind),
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
        heading: true,
    }
}

pub fn menu_rows(app: &App, kind: &MenuKind) -> Vec<Row> {
    let on = |b: bool| if b { "on" } else { "off" }.to_string();
    match kind {
        MenuKind::Dialogue => vec![],
        MenuKind::Tracks => {
            let mut rows = vec![heading("Audio")];
            for t in app.media.tracks.iter().filter(|t| t.kind == TrackKind::Audio) {
                let mut r = row(
                    t.label(),
                    if t.external { "file" } else { "" },
                    RowAction::Track(TrackKind::Audio, Some(t.id)),
                    false,
                );
                r.active = t.selected;
                rows.push(r);
            }
            rows.push(heading("Subtitles"));
            let mut off = row("Off", "", RowAction::Track(TrackKind::Sub, None), false);
            off.active = app.media.track(TrackKind::Sub).is_none();
            rows.push(off);
            for t in app.media.tracks.iter().filter(|t| t.kind == TrackKind::Sub) {
                let mut r = row(
                    t.label(),
                    t.codec.clone(),
                    RowAction::Track(TrackKind::Sub, Some(t.id)),
                    false,
                );
                r.active = t.selected;
                rows.push(r);
            }
            rows
        }
        MenuKind::Playlist(items) => items
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let active = Some(i) == app.media.playlist_pos;
                let mut r = row(
                    format!("{}  {}", i + 1, item.label),
                    if active { "playing" } else { "" },
                    RowAction::PlayItem,
                    false,
                );
                r.active = active;
                r
            })
            .collect(),
        MenuKind::Episodes => app
            .ctx
            .episodes
            .iter()
            .map(|(ep, title)| {
                let active = Some(ep) == app.ctx.episode.as_ref();
                let mut r = row(
                    format!("{ep}  {title}"),
                    if active { "playing" } else { "" },
                    RowAction::Episode(ep.clone()),
                    false,
                );
                r.active = active;
                r
            })
            .collect(),
        MenuKind::Themes => std::iter::once(None)
            .chain(app.ui.themes.iter().map(Some))
            .map(|name| {
                let active = name == app.settings.theme.name.as_ref();
                let mut r = row(
                    name.map_or("default", String::as_str),
                    if active { "active" } else { "" },
                    RowAction::PickTheme,
                    false,
                );
                r.active = active;
                r
            })
            .collect(),
        MenuKind::Settings => {
            let s = &app.settings;
            let mut rows = vec![
                heading("Subtitles"),
                row("Size", format!("{:.1}×", s.subtitles.scale), RowAction::SubScale, true),
                row(
                    "Position",
                    format!("{:.0}", s.subtitles.position.unwrap_or(100.0)),
                    RowAction::SubPos,
                    true,
                ),
                row(
                    "Delay",
                    format!("{:+.3} s", app.subtitle_delay()),
                    RowAction::SubDelay,
                    true,
                ),
                row(
                    "Authored style",
                    on(s.subtitles.keep_ass_style),
                    RowAction::SubStyle,
                    false,
                ),
                row(
                    "Language",
                    if s.playback.sub_lang.is_empty() {
                        "auto".into()
                    } else {
                        s.playback.sub_lang.clone()
                    },
                    RowAction::Language(TrackKind::Sub),
                    false,
                ),
                heading("Playback"),
                row("Speed", format!("{:.2}×", app.speed()), RowAction::Speed, true),
                row(
                    "Audio language",
                    if s.playback.audio_lang.is_empty() {
                        "auto".into()
                    } else {
                        s.playback.audio_lang.clone()
                    },
                    RowAction::Language(TrackKind::Audio),
                    false,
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
                rows.push(row("Quality", cur, RowAction::Quality, false));
            }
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
                    false,
                ));
            }
            rows.push(heading("Appearance"));
            rows.push(row(
                "Theme",
                s.theme.name.clone().unwrap_or_else(|| "default".into()),
                RowAction::Theme,
                false,
            ));
            rows.push(row(
                "Symbols",
                if s.ui.glyphs == Glyphs::Unicode {
                    "unicode"
                } else {
                    "ascii"
                },
                RowAction::Glyphs,
                false,
            ));
            rows.push(row(
                "Controls",
                match s.ui.controls {
                    Controls::OnInput => "on input",
                    Controls::Always => "always",
                    Controls::Hidden => "hidden",
                },
                RowAction::Controls,
                false,
            ));
            rows.push(row("Previews", on(s.ui.thumbnails), RowAction::Thumbnails, false));
            rows.push(row(
                "Fill terminal",
                on(app.ui.full_terminal),
                RowAction::FullTerminal,
                false,
            ));
            rows.push(row("Playback inspector", "", RowAction::Stats, false));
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
            let mut rows = vec![heading(""), heading("Keys")];
            for spec in ACTIONS {
                let keys = app.settings.keys.keys_for(spec.id);
                if keys.is_empty() {
                    continue;
                }
                let k: Vec<String> = keys.iter().map(|k| key_label(k)).collect();
                rows.push(row(spec.help, k.join(" "), RowAction::None, false));
            }
            rows.push(heading(""));
            rows.push(row("Count before a step", "digits", RowAction::None, false));
            rows.push(row("Search command history", "Ctrl-R", RowAction::None, false));
            rows.push(heading("Commands"));
            for c in crate::command::COMMANDS {
                let usage = if app.settings.aliases.contains_key(c.short) {
                    c.usage.replacen(c.short, c.name, 1)
                } else {
                    c.usage.to_owned()
                };
                rows.push(row(format!(":{usage}"), c.help, RowAction::None, false));
            }
            if !app.settings.aliases.is_empty() {
                rows.push(heading(""));
                rows.push(heading("Aliases"));
                for (name, target) in &app.settings.aliases {
                    rows.push(row(format!(":{name}"), target, RowAction::None, false));
                }
            }
            rows.push(heading(""));
            rows.push(heading("Mouse"));
            rows.push(row("Click the picture", "pause", RowAction::None, false));
            rows.push(row("Double-click", "fill or fit", RowAction::None, false));
            rows.push(row("Drag the timeline", "seek", RowAction::None, false));
            rows.push(row("Scroll", "volume", RowAction::None, false));
            rows
        }
        MenuKind::Stats => {
            let (_, _, w, h) = app.ui.layout.video_px;
            let mut rows = vec![heading("Source")];
            for (label, value) in &app.inspector.rows {
                if let Some(value) = value {
                    rows.push(row(*label, value, RowAction::None, false));
                } else {
                    rows.push(heading(label));
                    if *label == "Output" {
                        rows.push(row("Viewport", format!("{w}×{h} px"), RowAction::None, false));
                    }
                }
            }
            rows
        }
    }
}

fn dialogue_title(app: &App, menu: &crate::app::Menu) -> String {
    if let Some(shift) = menu.shift {
        return format!("Delay {shift:+.3} s   = apply");
    }
    if app.nav.query.is_empty() && app.ui.prompt.is_none() {
        return "Dialogue   / filter   = sync here".into();
    }
    match app.nav.matches.len() {
        0 => "Dialogue".into(),
        n => format!("Dialogue   {} of {n}", menu.cursor + 1),
    }
}

fn menu_title(kind: &MenuKind) -> &'static str {
    match kind {
        MenuKind::Dialogue => "Dialogue",
        MenuKind::Tracks => "Audio and subtitles",
        MenuKind::Episodes => "Episodes",
        MenuKind::Playlist(_) => "Playlist   J K move   d remove",
        MenuKind::Themes => "Theme",
        MenuKind::Settings => "Settings",
        MenuKind::Quality => "Quality",
        MenuKind::Help => "Keys and commands",
        MenuKind::Stats => "Playback inspector",
    }
}

fn layout_menu(app: &App, menu: &crate::app::Menu, l: &mut Layout, bottom: u16) {
    let s = app.ui.size;
    let g = glyphs(app);
    let mut rows = menu_rows(app, &menu.kind);
    for r in &mut rows {
        r.label = own(g, std::mem::take(&mut r.label));
        r.value = own(g, std::mem::take(&mut r.value));
    }
    let margin = if s.cols < 30 { 1 } else { 2 };
    let w = (s.cols.saturating_sub(2 * margin)).min(if menu.kind == MenuKind::Help { 56 } else { 46 });
    if w < 16 || bottom < 4 {
        // Keys still reach the open panel, so say why it cannot be seen.
        let note = fit(
            &own(g, "Too small · Esc".into()),
            s.cols.saturating_sub(1).into(),
            g.ell,
        );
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
    let max_body = bottom.saturating_sub(4) as usize;
    let total = if menu.kind == MenuKind::Dialogue {
        // An empty result still takes a row to say so.
        app.nav.matches.len().max(1)
    } else {
        rows.len()
    };
    let body = total.min(max_body);
    let h = body as u16 + 2;
    let x = s.cols - w - margin;
    let y = bottom.saturating_sub(h + 1).max(1);
    let rect = Rect::new(x, y, w, h);
    l.menu = Some(rect);
    // A single hit region catches clicks between rows without painting cells.
    l.items.push(Item {
        rect,
        spans: Vec::new(),
        hit: Some(Hit::Panel),
        panel: false,
    });
    let title = if menu.kind == MenuKind::Dialogue {
        dialogue_title(app, menu)
    } else {
        menu_title(&menu.kind).into()
    };
    let title = fit(&own(g, title), (w - 8) as usize, g.ell);
    let fill = (w as usize).saturating_sub(width(&title) + 7);
    l.items.push(Item {
        rect: Rect::new(x, y, w, 1),
        spans: vec![
            (format!("  {title}"), Role::Accent),
            (format!("{}Esc  ", " ".repeat(fill)), Role::Text),
        ],
        hit: Some(Hit::MenuBack),
        panel: false,
    });
    // Keep the cursor in view.
    let selectable = !matches!(menu.kind, MenuKind::Help | MenuKind::Stats);
    let mut first = menu.scroll.min(total.saturating_sub(body));
    if selectable {
        if menu.cursor < first {
            first = menu.cursor;
        } else if menu.cursor >= first + body {
            first = menu.cursor + 1 - body;
        }
    }
    l.menu_first = first;
    if menu.kind == MenuKind::Dialogue {
        first = menu.cursor.saturating_sub(body / 2).min(total.saturating_sub(body));
        if app.nav.matches.is_empty() {
            let none = vec![("No lines match".into(), Role::Muted)];
            push(&mut l.items, x + 3, y + 1, none, None, false);
            return;
        }
        for i in first..first + body {
            let Some(cue) = app.nav.cue(i) else { break };
            let focused = i == menu.cursor;
            let time = clock((cue.start + app.subtitle_delay()).max(0.0));
            let prefix = format!("{} {time}  ", if focused { g.focus } else { " " });
            let room = (w as usize).saturating_sub(width(&prefix) + 2);
            let text = fit(&cue.text, room, g.ell);
            let role = if focused { Role::Selected } else { Role::Text };
            push(
                &mut l.items,
                x + 1,
                y + 1 + (i - first) as u16,
                vec![
                    (prefix, if focused { role } else { Role::Accent }),
                    (text.clone(), role),
                    (" ".repeat(room.saturating_sub(width(&text))), role),
                ],
                Some(Hit::MenuRow(i)),
                false,
            );
        }
        return;
    }
    for (i, r) in rows.iter().enumerate().skip(first).take(body) {
        let yy = y + 1 + (i - first) as u16;
        let inner = (w - 4) as usize;
        let focused = selectable && i == menu.cursor && !r.heading;
        if r.heading {
            push(
                &mut l.items,
                x + 2,
                yy,
                vec![(fit(&r.label.to_uppercase(), inner, g.ell), Role::Accent)],
                None,
                false,
            );
            continue;
        }
        let swatch = if menu.kind == MenuKind::Themes && !app.ui.no_color && !focused {
            crate::config::THEMES
                .get(&r.label)
                .and_then(|t| t.get("accent")?.as_str())
                .and_then(crate::config::parse_color)
        } else {
            None
        };
        let marked = r.active && !matches!(menu.kind, MenuKind::Playlist(_));
        let mark = if focused || marked { g.focus } else { " " };
        // In a narrow panel the words come before the arrows around them.
        let arrows = inner >= width(&r.label) + width(&r.value) + 7;
        let value = if r.adjustable && focused && arrows {
            if g.ell {
                format!("< {} >", r.value)
            } else {
                format!("‹ {} ›", r.value)
            }
        } else {
            r.value.clone()
        };
        let value = fit(&value, inner.saturating_sub(width(&r.label).min(inner / 2) + 3), g.ell);
        let vw = width(&value);
        let label = fit(&r.label, inner.saturating_sub(vw + 3), g.ell);
        let pad = inner.saturating_sub(width(&label) + vw + 2);
        let left = format!(" {label}{}", " ".repeat(pad));
        let role = if focused {
            Role::Selected
        } else if r.active {
            Role::Accent
        } else {
            Role::Text
        };
        let hit = selectable.then_some(Hit::MenuRow(i));
        l.items.push(Item {
            rect: Rect::new(x + 1, yy, w - 2, 1),
            spans: vec![
                match swatch {
                    Some(c) => ((if g.ell { "*" } else { "■" }).into(), Role::Swatch(c)),
                    None => (mark.into(), role),
                },
                (left, role),
                (
                    format!("{value} "),
                    if !selectable && !r.label.starts_with(':') {
                        Role::Accent
                    } else {
                        role
                    },
                ),
            ],
            hit,
            panel: false,
        });
    }
}

pub fn thumb_size(app: &App) -> (u32, u32) {
    let (_, _, vw, _) = app.ui.layout.video_px;
    let w = (vw / 5).clamp(160, 360) / 4 * 4;
    let aspect = app.media.aspect().unwrap_or(16.0 / 9.0);
    (w, (f64::from(w) / aspect).round() as u32)
}

/// Where a preview goes: centred over the pointer, above the hover tip.
pub fn thumb_place(app: &App, w: u32, h: u32) -> Option<Placement> {
    let s = app.ui.size;
    let tip = app.ui.layout.hover_tip?;
    let (hc, _) = app.ui.hover?;
    let (cw, ch) = (s.cell_w(), s.cell_h());
    let center = u32::from(hc) * cw + cw / 2;
    let x = center.saturating_sub(w / 2).min(s.px_w.saturating_sub(w));
    let bottom = u32::from(tip.y) * ch;
    let y = bottom.checked_sub(h + ch / 3)?;
    Some(pixel_place(s, x, y))
}

fn color(c: Color, no_color: bool) -> TColor {
    match (c, no_color) {
        (_, true) | (Color::Terminal, _) => TColor::Reset,
        (Color::Rgb(r, g, b), false) => TColor::Rgb(r, g, b),
    }
}

fn style(app: &App, role: Role, panel: bool) -> Style {
    let t = app.display_theme();
    let nc = app.ui.no_color;
    let bg = if panel { color(t.panel, nc) } else { TColor::Reset };
    let fg = |c: Color| color(c, nc);
    let base = Style::default().bg(bg);
    match role {
        Role::Swatch(c) => base.fg(fg(c)),
        Role::Text => base.fg(fg(t.text)),
        Role::Muted | Role::Rest => base.fg(fg(t.muted)),
        Role::Accent | Role::Played | Role::Handle => {
            let s = base.fg(fg(t.accent));
            if nc { s.add_modifier(Modifier::BOLD) } else { s }
        }
        Role::Selected => {
            if nc {
                base.add_modifier(Modifier::REVERSED)
            } else {
                base.fg(fg(t.panel)).bg(fg(t.accent))
            }
        }
        Role::Danger => {
            let s = base.fg(fg(t.danger));
            if nc { s.add_modifier(Modifier::BOLD) } else { s }
        }
        Role::Buffered => base.fg(fg(t.text)),
        Role::Marker => base.fg(fg(t.text)),
        Role::SkipZone => {
            if nc {
                base.add_modifier(Modifier::UNDERLINED)
            } else {
                base.fg(mix(t.accent, t.panel, nc))
            }
        }
    }
}

/// Halfway between two colours, for the skip zones on the timeline.
fn mix(a: Color, b: Color, nc: bool) -> TColor {
    match (a, b) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) if !nc => TColor::Rgb(
            ((r1 as u16 + r2 as u16) / 2) as u8,
            ((g1 as u16 + g2 as u16) / 2) as u8,
            ((b1 as u16 + b2 as u16) / 2) as u8,
        ),
        _ => color(a, nc),
    }
}

pub fn draw(f: &mut Frame, app: &App, l: &Layout) {
    let area = f.area();
    // Blank everything first: cells over the video must stay empty so the
    // picture shows through.
    f.render_widget(Clear, area);
    for item in &l.items {
        let r = item.rect.intersection(area);
        if r.width == 0 || r.height == 0 {
            continue;
        }
        if item.spans.is_empty() {
            if item.panel {
                f.render_widget(Block::default().style(style(app, Role::Text, true)), r);
            }
            continue;
        }
        let button = matches!(item.hit, Some(Hit::Button(_) | Hit::Skip));
        let spans: Vec<Span> = item
            .spans
            .iter()
            .map(|(t, role)| {
                let base = style(app, *role, item.panel);
                Span::styled(
                    t.clone(),
                    if button {
                        base.add_modifier(Modifier::BOLD)
                    } else {
                        base
                    },
                )
            })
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
        assert_eq!(layout.subtitle_position(), 100);
        layout.controls_top = Some(920);
        assert_eq!(layout.subtitle_position(), 100);
        layout.controls_top = Some(820);
        assert_eq!(layout.subtitle_position(), 90);
        layout.controls_top = None;
        assert_eq!(layout.subtitle_position(), 100);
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
        assert_eq!(video_rect(s, true, 16.0 / 9.0), (0, 0, 2460, 1440));
        assert_eq!(video_rect(s, false, 16.0 / 9.0), (0, 28, 2460, 1384));
        s.px_w = 2560;
        assert_eq!(video_rect(s, false, 16.0 / 9.0), (0, 0, 2560, 1440));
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
