//! The controls under the film: the timeline, the status line, the prompt and the
//! name above the picture.

use ratatui::layout::Rect;

use super::menu::{hint_spans, key_label};
use super::palette::Role;
use super::{
    Glyph, Hit, Item, Layout, Note, Part, Place, Spans, blank, glyphs, own, preview_y, push, thumb_size, time_label,
};
use crate::actions::ActionId;
use crate::app::{App, MenuKind, Tone};
use crate::engine::{Slot, TrackKind};
use crate::save::{SILENT, fit_said};
use crate::text::{clock, fit, letters, width};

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

impl Note {
    /// The words, or the few of them, cut where even those have no room.
    pub(super) fn fit(&self, room: usize, ascii: bool) -> String {
        let short = self.short.as_ref().filter(|_| width(&self.text) > room);
        fit(short.unwrap_or(&self.text), room, ascii)
    }
}

pub(super) fn status_note(app: &App, g: &Glyph) -> Option<Note> {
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
        Tone::Error => Role::Danger,
        // Without its colour a question stands out like a row under the cursor.
        _ if app.asks_to_leave() && app.ui.no_color => Role::Row,
        _ if app.asks_to_leave() => Role::Warning,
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
pub(super) fn layout_state(app: &App, l: &mut Layout, c: Place, t: f64) {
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
        // Before the head as well where the length would have no room behind it.
        let full = head + w + 2 + end > c.right() && before.is_some_and(|x| clear(x, w));
        let order = if full { [before, after] } else { [after, before] };
        order.into_iter().flatten()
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
    // What stands last goes first where there is no room.
    if let Some(text) = app.saving_badge() {
        out.push((text, Role::Accent, None));
    }
    if let Some(start) = app.nav.loop_start {
        let end = app.nav.loop_end.map(clock).unwrap_or_default();
        let text = own(g, format!("loop {}–{end}", clock(start)));
        out.push((text, Role::Accent, Some(Hit::Button(ActionId::Loop))));
    }
    // The message of the key says the same.
    let said = app.ui.message.as_ref().is_some_and(|m| m.text == crate::app::HIDDEN);
    if app.subtitles_hidden() && app.clip_slot().is_some() && !said {
        out.push((
            "subs hidden".into(),
            Role::Accent,
            Some(Hit::Button(ActionId::HideSubs)),
        ));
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
pub(super) fn layout_foot(app: &App, l: &mut Layout, c: Place, t: f64, note: Option<Note>, plate: bool, g: &Glyph) {
    let y = c.y + 1;
    if let Some(ed) = &app.ui.prompt {
        return layout_prompt(app, l, ed, c, g);
    }
    if let Some(p) = app.ui.precision.filter(|_| note.is_none()) {
        return layout_precise(app, l, p, c, g);
    }
    let mut right = differs(app, g);
    // Nothing competes with a question.
    if app.asks_to_leave() {
        right.clear();
    }
    let wide = |right: &[(String, Role, Option<Hit>)]| right.iter().map(|(t, ..)| width(t) + 2).sum::<usize>();
    let whole = usize::from(c.w);
    if let Some(note) = note {
        // A file on its way stays in sight beside any message.
        let least = usize::from(app.saving_badge().is_some());
        while width(&note.text) + wide(&right) > whole && right.len() > least {
            right.pop();
        }
        let whole = whole.saturating_sub(wide(&right));
        push(
            &mut l.items,
            c.x,
            y,
            vec![(note.fit(whole, g.ell), note.role)],
            None,
            true,
        );
    } else {
        let head = l.bar.map(|bar| {
            let d = app.media.duration.unwrap_or(1.0);
            bar.x + crate::timeline::column_at(t, bar.width.into(), d) as u16
        });
        while wide(&right) > whole / 2 && right.len() > usize::from(app.saving_badge().is_some()) {
            right.pop();
        }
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
fn layout_precise(app: &App, l: &mut Layout, p: crate::timeline::Precision, c: Place, g: &Glyph) {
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
    let mut room = usize::from(c.w).saturating_sub(used);
    if let Some(text) = app.saving_badge() {
        let w = width(&text) as u16;
        room = room.saturating_sub(usize::from(w) + 2);
        push(
            &mut l.items,
            c.right().saturating_sub(w),
            c.y + 1,
            vec![(text, Role::Accent)],
            None,
            true,
        );
    }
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

/// The row of the film's name: as far from the picture as what stands below it.
pub(super) fn plate_top(l: &Layout) -> u16 {
    l.video_cells.map_or(0, |cells| cells.y).saturating_sub(3)
}

/// The film's name and its tracks, centred over the picture.
pub(super) fn layout_plate(app: &App, l: &mut Layout, columns: Rect, c: Place, g: &Glyph) {
    let y = plate_top(l);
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
    // Hidden ones are named under the timeline, as such.
    let hidden = app.subtitles_hidden() && app.clip_slot().is_some();
    if app.media.tracks.iter().any(|t| t.kind == TrackKind::Sub) && !hidden {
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
pub(super) fn layout_one_row(app: &App, l: &mut Layout, visible: bool, t: f64, note: Option<Note>, g: &Glyph) {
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
        return layout_precise(app, l, p, c, g);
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
    if note.is_some()
        && let Some(text) = app.saving_badge()
    {
        let w = width(&text) as u16;
        if x + 12 + w <= end {
            end -= w;
            push(&mut l.items, end, y, vec![(text, Role::Accent)], None, true);
            end -= 2;
        }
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
    let room = usize::from(end.saturating_sub(x));
    if room >= 6 {
        let (text, role) = match note {
            Some(note) => (note.fit(room, g.ell), note.role),
            None => (fit(&app.display_title(), room, g.ell), Role::Muted),
        };
        push(&mut l.items, x, y, vec![(text, role)], None, true);
    }
}

fn layout_prompt(app: &App, l: &mut Layout, ed: &crate::command::Editor, mut c: Place, g: &Glyph) {
    let y = c.y + 1;
    // Whoever types `:cancel` wants to see how far it is, as long as what is
    // typed and what is said about it have room.
    let badge = app.saving_badge();
    if let Some(text) = badge.filter(|text| width(&ed.text) + width(text) + 32 <= c.w.into()) {
        let w = width(&text) as u16;
        push(&mut l.items, c.right() - w, y, vec![(text, Role::Accent)], None, true);
        c.w -= w + 2;
    }
    let found = app.ui.choices.as_ref().filter(|(text, _)| *text == ed.text);
    let silent = match found {
        _ if app.ui.searching => false,
        Some((_, choices)) => choices.iter().any(|choice| choice.label.ends_with(SILENT)),
        None => app.preview(&ed.text).is_err_and(|e| e.ends_with(SILENT)),
    };
    // What is typed may fill the line. These words are to stand beside it, with
    // the gap and the sign that a path was cut, unless they took most of it.
    let kept = width(SILENT) + 4;
    let kept = if silent && usize::from(c.w) > 2 * kept { kept } else { 0 };
    let line = usize::from(c.w).saturating_sub(1 + kept);
    let spans = prompt_spans(ed, line, g.ell, app.ui.searching);
    let x = push(&mut l.items, c.x, y, spans, None, true);
    // Right after what is typed, where the eyes are.
    let x = x + 2;
    let room = usize::from(c.right().saturating_sub(x));
    let mut hint: Spans = Vec::new();
    let wrong = app.ui.message.as_ref().filter(|m| m.tone == Tone::Error);
    let tab: Spans = vec![("   Tab ".into(), Role::Accent), ("complete".into(), Role::Muted)];
    let more = tab.iter().map(|(t, _)| width(t)).sum::<usize>();
    if let Some((_, choices)) = found.filter(|_| room >= 6 && !app.ui.searching) {
        let labels: Vec<&str> = choices.iter().map(|c| c.label.as_str()).collect();
        let text = match labels.as_slice() {
            [] => "no match".into(),
            labels => labels.join("  "),
        };
        hint.push((fit_said(&own(g, text), room, g.ell), Role::Muted));
    } else if let Some(wrong) = wrong.filter(|_| room >= 6) {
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
                let some = !names.is_empty() && room > more + 6;
                let left = if some { room - more } else { room };
                hint.push((fit(&own(g, text), left, g.ell), Role::Muted));
                hint.extend(tab.iter().filter(|_| some).cloned());
            }
            Err(e) => {
                let found = crate::command::complete(&ed.text);
                let usage = found.first().map(|c| c.usage).unwrap_or("");
                let short = ed.text.split_whitespace().count() < 2;
                let msg = if short { usage.to_string() } else { e };
                hint.push((fit_said(&own(g, msg), room, g.ell), Role::Muted));
            }
        }
    }
    // Nothing of the argument is typed yet, and there is a list of them.
    let empty = |(name, arg): (&str, &str)| arg.is_empty() && crate::command::completes(name);
    let used = hint.iter().map(|(text, _)| width(text)).sum::<usize>();
    if found.is_none()
        && !app.ui.searching
        && used + more <= room
        && crate::command::argument(&ed.text).is_some_and(empty)
    {
        hint.extend(tab);
    }
    if !hint.is_empty() {
        push(&mut l.items, x, y, hint, None, true);
    }
}

/// The timeline, and over it the time where a cursor is.
pub(super) fn layout_timeline(app: &App, l: &mut Layout, c: Place, columns: Rect, t: f64, g: &Glyph) {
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

pub(super) fn short_lang(id: i64, lang: &str, title: &str, ascii: bool) -> String {
    let lang = crate::text::language(lang);
    if !lang.is_empty() {
        crate::text::clean(lang)
    } else if !title.is_empty() {
        fit(&crate::text::clean(title), 10, ascii)
    } else {
        format!("#{id}")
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
