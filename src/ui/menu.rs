//! The panels: their rows, and how they lie beside or under the film.

use ratatui::layout::Rect;

use super::palette::Role;
use super::{Hit, Item, Layout, Spans, blank, glyphs, own, push};
use crate::actions::{ACTIONS, ActionId};
use crate::app::{App, MenuKind};
use crate::config::{Color, Controls, Glyphs};
use crate::engine::{Slot, TrackKind};
use crate::text::{clock, fit, letters, width};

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
pub(super) fn hint_spans(hints: &str) -> Spans {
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
pub(super) fn layout_menu(app: &App, menu: &crate::app::Menu, l: &mut Layout, pane: Rect, beside: bool) {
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

#[cfg(test)]
mod tests {
    use super::super::controls::short_lang;
    use super::super::palette::Role;
    use super::*;

    #[test]
    fn dialogue_wraps_between_words_and_anywhere_without_spaces() {
        assert_eq!(wrap("so completely unprepared", 13), ["so completely", "unprepared"]);
        assert_eq!(wrap("葬送のフリーレン", 6), ["葬送の", "フリー", "レン"]);
        assert_eq!(wrap("a verylongword", 5), ["a", "veryl", "ongwo", "rd"]);
        assert_eq!(wrap("", 5), [""]);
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
