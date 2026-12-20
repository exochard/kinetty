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
    pub controls_row: Option<u16>,
    pub menu: Option<Rect>,
    pub video_cells: Option<Rect>,
}

impl Layout {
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
        Some(d * f64::from(x) / f64::from(bar.width - 1))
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
    playing: &'static str,
    paused: &'static str,
    played: &'static str,
    rest: &'static str,
    handle: &'static str,
    marker: &'static str,
    focus: &'static str,
    sep: &'static str,
    ell: bool,
}

const UNICODE: Glyph = Glyph {
    playing: "▶",
    paused: "⏸",
    played: "━",
    rest: "─",
    handle: "╋",
    marker: " ",
    focus: "›",
    sep: "·",
    ell: false,
};

const ASCII: Glyph = Glyph {
    playing: ">",
    paused: "||",
    played: "=",
    rest: "-",
    handle: "+",
    marker: " ",
    focus: ">",
    sep: "-",
    ell: true,
};

fn glyphs(app: &App) -> &'static Glyph {
    match app.settings.ui.glyphs {
        Glyphs::Unicode => &UNICODE,
        Glyphs::Ascii => &ASCII,
    }
}

/// Rows kept for controls under the video.
pub const CONTROL_ROWS: u16 = 3;

fn reserved_rows(app: &App) -> u16 {
    let s = app.ui.size;
    if app.ui.full_terminal {
        0
    } else if s.rows < 8 {
        1
    } else {
        CONTROL_ROWS
    }
}

/// Fit the video into the area above the reserved rows, keeping its aspect.
fn video_rect(app: &App) -> (u32, u32, u32, u32) {
    let s = app.ui.size;
    if s.px_w == 0 || s.px_h == 0 {
        return (0, 0, 0, 0);
    }
    let rows = s.rows.saturating_sub(reserved_rows(app));
    let avail_w = s.px_w;
    let avail_h = u32::from(rows) * s.cell_h();
    let aspect = app.media.aspect().unwrap_or(16.0 / 9.0);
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

pub fn layout(app: &App, now: Instant) -> Layout {
    let s = app.ui.size;
    let g = glyphs(app);
    let mut l = Layout::default();
    l.set_video(s, video_rect(app));
    let (cols, rows) = (s.cols, s.rows);
    if cols < 10 || rows < 2 {
        return l;
    }
    let visible = app.controls_visible(now);
    // Under the picture the rows are plain terminal; over it (whole
    // terminal mode) they need a background so the video does not show through.
    let over = app.ui.full_terminal;
    let compact = rows < 8;
    let (timeline_y, status_y, prompt_y) = if compact {
        (rows - 1, rows - 1, rows - 1)
    } else {
        (rows - 3, rows - 2, rows - 1)
    };
    if over && (visible || app.ui.prompt.is_some()) {
        for y in timeline_y..rows {
            l.items.push(Item {
                rect: Rect::new(0, y, cols, 1),
                spans: vec![],
                hit: Some(Hit::Panel),
                panel: true,
            });
        }
    }
    let t = app.shown_time().unwrap_or(0.0);

    if visible {
        l.controls_row = Some(status_y);
        // A fine rule for the timeline, split at chapters.
        if !compact && app.settings.ui.timeline && app.media.can_seek() && cols >= 12 {
            let bar = Rect::new(1, timeline_y, cols - 2, 1);
            l.bar = Some(bar);
            let spans = timeline_spans(app, bar.width as usize, t, g);
            l.items.push(Item {
                rect: bar,
                spans,
                hit: Some(Hit::Timeline),
                panel: over,
            });
        }

        // Status: state, time, title on the left; languages on the right.
        let state = if app.media.buffering || !app.media.loaded {
            ("…", Role::Muted)
        } else if app.media.paused {
            (g.paused, Role::Accent)
        } else {
            (g.playing, Role::Text)
        };
        let mut x = push(
            &mut l.items,
            1,
            status_y,
            vec![(state.0.to_string(), state.1)],
            Some(Hit::Button(ActionId::TogglePause)),
            over,
        );
        x += 1;
        let time = match (app.media.can_seek(), app.media.duration) {
            (true, Some(_)) => {
                let (left, right) = time_label(app, t);
                format!("{left} / {right}")
            }
            _ if app.media.loaded && app.media.duration.is_none() => "LIVE".into(),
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
            vec![(time, time_role)],
            Some(Hit::Button(ActionId::Command)),
            over,
        );
        x += 2;

        let mut right: Vec<(Spans, Option<Hit>)> = Vec::new();
        if app.media.mute {
            right.push((vec![("muted".into(), Role::Muted)], Some(Hit::Button(ActionId::Mute))));
        } else if (app.media.volume - 100.0).abs() > 0.5 || app.ui.hover.is_some() && cols >= 80 {
            right.push((
                vec![
                    ("vol ".into(), Role::Muted),
                    (format!("{:.0}", app.media.volume), Role::Text),
                ],
                Some(Hit::Button(ActionId::Mute)),
            ));
        }
        if (app.media.speed - 1.0).abs() > 0.001 {
            right.push((
                vec![(format!("{:.2}×", app.media.speed), Role::Text)],
                Some(Hit::Button(ActionId::SpeedReset)),
            ));
        }
        let audio = app
            .media
            .track(TrackKind::Audio)
            .map(|t| short_lang(t.id, &t.lang, &t.title));
        let sub = app
            .media
            .track(TrackKind::Sub)
            .map(|t| short_lang(t.id, &t.lang, &t.title));
        let has_audio = app.media.tracks.iter().any(|t| t.kind == TrackKind::Audio);
        let has_subs = app.media.tracks.iter().any(|t| t.kind == TrackKind::Sub);
        let mut langs = Vec::new();
        if has_audio {
            langs.push(("audio ".to_string(), Role::Accent));
            langs.push((audio.unwrap_or_else(|| "off".into()).to_uppercase(), Role::Accent));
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
        let right_w: u16 = right
            .iter()
            .map(|(sp, _)| sp.iter().map(|(t, _)| width(t) as u16).sum::<u16>() + 2)
            .sum();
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
                over,
            );
        }
        for (spans, hit) in right {
            rx = push(&mut l.items, rx + 2, status_y, spans, hit, over);
        }

        // Hover tip over the timeline: time and chapter under the pointer.
        if let (Some((hc, hr)), Some(bar)) = (app.ui.hover, l.bar)
            && hr == bar.y
            && hc >= bar.x
            && hc < bar.x + bar.width
            && let Some(ht) = l.time_at(hc, app.media.duration)
            && timeline_y > 0
        {
            let ht = app.ui.scrub.map(|s| s.target).unwrap_or(ht);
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

    // Bottom row: the command line, or a message and the key hints.
    let skip = app.active_skip();
    if let Some(ed) = &app.ui.prompt {
        let x = push(
            &mut l.items,
            1,
            prompt_y,
            vec![
                (":".to_string(), Role::Accent),
                (ed.text.clone(), Role::Text),
                ("█".into(), Role::Accent),
            ],
            None,
            over,
        );
        let mut hint: Vec<(String, Role)> = Vec::new();
        match app.preview(&ed.text) {
            Ok((text, _)) if !text.is_empty() => {
                hint.push((text, Role::Accent));
                hint.push(("   Enter ".into(), Role::Text));
                hint.push(("run".into(), Role::Muted));
            }
            Ok(_) => {}
            Err(_) if !ed.text.contains(' ') => {
                let names: Vec<&str> = crate::command::complete(&ed.text).iter().map(|c| c.name).collect();
                hint.push((fit(&names.join("  "), (cols / 2) as usize, g.ell), Role::Muted));
                if names.len() == 1 || !names.is_empty() {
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
        hint.push(("   Esc ".into(), Role::Text));
        hint.push(("cancel".into(), Role::Muted));
        let w: u16 = hint.iter().map(|(t, _)| width(t) as u16).sum();
        let hx = cols.saturating_sub(w + 1);
        if hx > x + 2 {
            push(&mut l.items, hx, prompt_y, hint, None, over);
        }
    } else if visible || skip.is_some() || app.ui.message.is_some() {
        let row = if visible { prompt_y } else { rows - 1 };
        let mut left_end = 1;
        if let Some(m) = &app.ui.message {
            let role = if m.tone == Tone::Error {
                Role::Danger
            } else {
                Role::Text
            };
            let text = fit(&m.text, (cols as usize).saturating_sub(30), g.ell);
            left_end = push(&mut l.items, 1, row, vec![(text, role)], None, true) + 2;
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
            let label = vec![
                (format!(" {} ", key_label(&key)), Role::Selected),
                (format!(" {} ", sk.label), Role::Accent),
            ];
            let w: u16 = label.iter().map(|(t, _)| width(t) as u16).sum();
            rx = rx.saturating_sub(w);
            push(&mut l.items, rx, row, label, Some(Hit::Skip), true);
            rx = rx.saturating_sub(2);
        }
        if visible {
            // Key hints double as the mouse transport: click a hint to run it.
            let mut hints: Vec<(ActionId, &str)> =
                vec![(ActionId::TogglePause, if app.media.paused { "play" } else { "pause" })];
            if app.media.can_seek() {
                hints.push((ActionId::SeekBack, "back"));
                hints.push((ActionId::SeekForward, "forward"));
            }
            if app.has_previous() {
                hints.push((ActionId::Previous, "previous"));
            }
            if app.has_next() {
                hints.push((ActionId::Next, "next"));
            }
            hints.extend([
                (ActionId::Mute, if app.media.mute { "unmute" } else { "mute" }),
                (ActionId::Tracks, "tracks"),
                (ActionId::Settings, "settings"),
                (
                    ActionId::FullTerminal,
                    if app.ui.full_terminal { "fit" } else { "full" },
                ),
                (ActionId::Help, "help"),
                (ActionId::Command, "command"),
            ]);
            // Drop the least needed first when the row is short.
            let keep_order = [
                ActionId::TogglePause,
                ActionId::Command,
                ActionId::Help,
                ActionId::Next,
                ActionId::SeekForward,
                ActionId::SeekBack,
                ActionId::Tracks,
                ActionId::Previous,
                ActionId::Settings,
                ActionId::Mute,
                ActionId::FullTerminal,
            ];
            let room = rx.saturating_sub(left_end) as usize;
            let cost = |id: ActionId, label: &str| -> usize {
                let key = app
                    .settings
                    .keys
                    .keys_for(id)
                    .first()
                    .map(|k| key_label(k))
                    .unwrap_or_default();
                width(&key) + 1 + width(label) + 3
            };
            let mut chosen: Vec<(ActionId, &str)> = Vec::new();
            let mut used = 0;
            for id in keep_order {
                if let Some(h) = hints.iter().find(|h| h.0 == id) {
                    let c = cost(h.0, h.1);
                    if used + c <= room {
                        used += c;
                        chosen.push(*h);
                    }
                }
            }
            hints.retain(|h| chosen.contains(h));
            if !hints.is_empty() {
                let mut x = rx.saturating_sub(used as u16 - 3);
                for (id, label) in hints {
                    let Some(key) = app.settings.keys.keys_for(id).first().map(|k| key_label(k)) else {
                        continue;
                    };
                    x = push(
                        &mut l.items,
                        x,
                        row,
                        vec![(key, Role::Accent), (format!(" {label}"), Role::Muted)],
                        Some(Hit::Button(id)),
                        over,
                    ) + 3;
                }
            }
        }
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
    let col_of = |x: f64| ((x / d) * (w - 1) as f64).round().clamp(0.0, (w - 1) as f64) as usize;
    let mut cells: Vec<(String, Role)> = Vec::with_capacity(w);
    let head = col_of(t);
    for i in 0..w {
        let at = d * i as f64 / (w - 1).max(1) as f64;
        let buffered = app.media.cached.iter().any(|(a, b)| at >= *a && at <= *b);
        let role = if i < head {
            Role::Played
        } else if buffered {
            Role::Buffered
        } else {
            Role::Rest
        };
        let glyph = if i < head || buffered { g.played } else { g.rest };
        cells.push((glyph.to_string(), role));
    }
    for s in app.skip_ranges() {
        let (a, b) = (col_of(s.start), col_of(s.end));
        for c in cells.iter_mut().take(b + 1).skip(a) {
            if c.1 == Role::Rest || c.1 == Role::Buffered {
                c.1 = Role::SkipZone;
            }
        }
    }
    for c in app.chapters().iter().skip(1) {
        let i = col_of(c.time);
        if i != head {
            cells[i] = (g.marker.to_string(), Role::Marker);
        }
    }
    cells[head] = (g.handle.to_string(), Role::Handle);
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
                    format!("{:+.1} s", app.media.sub_delay),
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
                row("Speed", format!("{:.2}×", app.media.speed), RowAction::Speed, true),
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
                s.theme.name.clone().unwrap_or_else(|| "graphite".into()),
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
                "Whole terminal",
                on(app.ui.full_terminal),
                RowAction::FullTerminal,
                false,
            ));
            rows.push(row("Statistics", "", RowAction::Stats, false));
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
            let mut rows = vec![heading("Keys")];
            for spec in ACTIONS {
                let keys = app.settings.keys.keys_for(spec.id);
                if keys.is_empty() {
                    continue;
                }
                let k: Vec<String> = keys.iter().map(|k| key_label(k)).collect();
                rows.push(row(spec.help, k.join(" "), RowAction::None, false));
            }
            rows.push(heading("Commands"));
            for c in crate::command::COMMANDS {
                rows.push(row(format!(":{}", c.usage), c.help, RowAction::None, false));
            }
            rows.push(heading("Mouse"));
            rows.push(row("Click the picture", "pause", RowAction::None, false));
            rows.push(row("Double-click", "whole terminal", RowAction::None, false));
            rows.push(row("Drag the timeline", "seek", RowAction::None, false));
            rows.push(row("Scroll", "volume", RowAction::None, false));
            rows
        }
        MenuKind::Stats => {
            let m = &app.media;
            let frames = app.renderer_stats.frames.load(std::sync::atomic::Ordering::Relaxed);
            let us = app.renderer_stats.render_us.load(std::sync::atomic::Ordering::Relaxed);
            let secs = app.started.elapsed().as_secs_f64().max(0.1);
            let (_, _, vw, vh) = app.ui.layout.video_px;
            let cached: f64 = m.cached.iter().map(|(a, b)| b - a).sum();
            vec![
                heading("Video"),
                row(
                    "Source",
                    format!("{}×{}", m.width.unwrap_or(0.0), m.height.unwrap_or(0.0)),
                    RowAction::None,
                    false,
                ),
                row("Drawn at", format!("{vw}×{vh} px"), RowAction::None, false),
                row(
                    "Decoder",
                    if m.hwdec.is_empty() || m.hwdec == "no" {
                        "software".into()
                    } else {
                        m.hwdec.clone()
                    },
                    RowAction::None,
                    false,
                ),
                row(
                    "Source rate",
                    m.fps.map(|f| format!("{f:.3} fps")).unwrap_or_else(|| "—".into()),
                    RowAction::None,
                    false,
                ),
                row(
                    "Frames sent",
                    format!("{frames} ({:.1}/s)", frames as f64 / secs),
                    RowAction::None,
                    false,
                ),
                row(
                    "Render",
                    format!("{:.1} ms", us as f64 / frames.max(1) as f64 / 1000.0),
                    RowAction::None,
                    false,
                ),
                row(
                    "Renderer",
                    if app.renderer_stats.gpu.load(std::sync::atomic::Ordering::Relaxed) {
                        "GPU (OpenGL)"
                    } else if app
                        .renderer_stats
                        .gpu_failure
                        .lock()
                        .map(|f| f.is_some())
                        .unwrap_or(false)
                    {
                        "software (no GPU context)"
                    } else {
                        "software"
                    },
                    RowAction::None,
                    false,
                ),
                row(
                    "Transport",
                    match app.ui.transport {
                        crate::kitty::Transport::SharedMemory
                            if app.renderer_stats.fell_back.load(std::sync::atomic::Ordering::Relaxed) =>
                        {
                            "direct (shared memory failed)"
                        }
                        crate::kitty::Transport::SharedMemory => "shared memory",
                        crate::kitty::Transport::Direct => "direct",
                    },
                    RowAction::None,
                    false,
                ),
                heading("Network"),
                row("Buffered", format!("{cached:.0} s"), RowAction::None, false),
                row(
                    "Speed",
                    format!("{:.1} MB/s", m.cache_speed / 1e6),
                    RowAction::None,
                    false,
                ),
            ]
        }
    }
}

fn menu_title(kind: &MenuKind) -> &'static str {
    match kind {
        MenuKind::Tracks => "Audio and subtitles",
        MenuKind::Settings => "Settings",
        MenuKind::Quality => "Quality",
        MenuKind::Help => "Keys and commands",
        MenuKind::Stats => "Statistics",
    }
}

fn layout_menu(app: &App, menu: &crate::app::Menu, l: &mut Layout, bottom: u16) {
    let s = app.ui.size;
    let g = glyphs(app);
    let rows = menu_rows(app, &menu.kind);
    let w = (s.cols.saturating_sub(4)).min(if menu.kind == MenuKind::Help { 56 } else { 46 });
    if w < 16 || bottom < 4 {
        return;
    }
    let max_body = bottom.saturating_sub(4) as usize;
    let body = rows.len().min(max_body);
    let h = body as u16 + 2;
    let x = s.cols - w - 2;
    let y = bottom.saturating_sub(h + 1).max(1);
    let rect = Rect::new(x, y, w, h);
    l.menu = Some(rect);
    // A plain box-drawn frame, like any TUI list.
    let (tl, tr, bl, br, hz, vt) = if g.ell {
        ("+", "+", "+", "+", "-", "|")
    } else {
        ("┌", "┐", "└", "┘", "─", "│")
    };
    let title = fit(menu_title(&menu.kind), (w - 10) as usize, g.ell);
    let fill = (w as usize).saturating_sub(width(&title) + 10);
    l.items.push(Item {
        rect: Rect::new(x, y, w, 1),
        spans: vec![
            (format!("{tl}{hz} "), Role::Muted),
            (title, Role::Accent),
            (format!(" {}", hz.repeat(fill)), Role::Muted),
            (" Esc ".into(), Role::Muted),
            (tr.into(), Role::Muted),
        ],
        hit: Some(Hit::MenuBack),
        panel: true,
    });
    for yy in y + 1..y + h - 1 {
        l.items.push(Item {
            rect: Rect::new(x, yy, w, 1),
            spans: vec![
                (vt.into(), Role::Muted),
                (" ".repeat(w as usize - 2), Role::Text),
                (vt.into(), Role::Muted),
            ],
            hit: Some(Hit::Panel),
            panel: true,
        });
    }
    l.items.push(Item {
        rect: Rect::new(x, y + h - 1, w, 1),
        spans: vec![(format!("{bl}{}{br}", hz.repeat(w as usize - 2)), Role::Muted)],
        hit: Some(Hit::Panel),
        panel: true,
    });
    // Keep the cursor in view.
    let selectable = !matches!(menu.kind, MenuKind::Help | MenuKind::Stats);
    let mut first = menu.scroll.min(rows.len().saturating_sub(body));
    if selectable {
        if menu.cursor < first {
            first = menu.cursor;
        } else if menu.cursor >= first + body {
            first = menu.cursor + 1 - body;
        }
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
                vec![(fit(&r.label.to_lowercase(), inner, g.ell), Role::Muted)],
                None,
                true,
            );
            continue;
        }
        let mark = if r.active { g.focus } else { " " };
        let value = if r.adjustable && focused {
            if g.ell {
                format!("< {} >", r.value)
            } else {
                format!("‹ {} ›", r.value)
            }
        } else {
            r.value.clone()
        };
        let vw = width(&value);
        let label = fit(&r.label, inner.saturating_sub(vw + 3), g.ell);
        let pad = inner.saturating_sub(width(&label) + vw + 2);
        let text = format!("{mark} {label}{}{value}", " ".repeat(pad));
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
            spans: vec![(format!("{text} "), role)],
            hit,
            panel: true,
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
    let t = &app.settings.theme;
    let nc = app.ui.no_color;
    let bg = if panel { color(t.panel, nc) } else { TColor::Reset };
    let fg = |c: Color| color(c, nc);
    let base = Style::default().bg(bg);
    match role {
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
        let spans: Vec<Span> = item
            .spans
            .iter()
            .map(|(t, role)| Span::styled(t.clone(), style(app, *role, item.panel)))
            .collect();
        f.render_widget(Paragraph::new(Line::from(spans)), r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
