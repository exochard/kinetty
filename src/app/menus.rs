//! The panels: their keys and what a row does.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::{App, ERROR_SECS, Io, Menu, MenuKind, Tone};
use crate::command::{Editor, TrackPick};
use crate::config::{self, Controls};
use crate::engine::Slot;
use crate::playlist::{self, Edit};
use crate::session::EndKind;
use crate::ui;

impl App {
    pub(super) fn open(&mut self, kind: MenuKind) {
        let kind = if kind == MenuKind::Episodes && !self.ctx.is_session() {
            if self
                .ui
                .menus
                .last()
                .is_some_and(|m| matches!(m.kind, MenuKind::Playlist(_)))
            {
                self.ui.menus.pop();
                return;
            }
            match playlist::read(&self.engine) {
                Ok(items) => MenuKind::Playlist(items.into()),
                Err(e) => return self.say(Tone::Error, e),
            }
        } else {
            kind
        };
        if self.ui.menus.last().is_some_and(|m| m.kind == kind) {
            self.ui.menus.pop();
            return;
        }
        self.ui.prompt = None;
        let soon = Instant::now() + Duration::from_secs(ERROR_SECS);
        self.ui.message.take_if(|m| m.tone == Tone::Error && m.until <= soon);
        let cursor = ui::menu_rows(self, &kind)
            .iter()
            .position(|r| {
                if matches!(kind, MenuKind::Themes | MenuKind::Episodes | MenuKind::Playlist(_)) {
                    r.active
                } else {
                    !r.heading
                }
            })
            .unwrap_or(0);
        self.ui.menus.push(Menu {
            preview: None,
            kind,
            cursor,
            scroll: 0,
            shift: None,
        });
    }

    /// The wheel moves the rows and brings the focus along, so the keyboard
    /// goes on from what is visible.
    pub(super) fn scroll_menu(&mut self, up: bool) {
        let Some(menu) = self.ui.menus.last().cloned() else {
            return;
        };
        let rows = ui::menu_rows(self, &menu.kind);
        let dialogue = menu.kind == MenuKind::Dialogue;
        let count = if dialogue { self.nav.matches.len() } else { rows.len() };
        let body = self.ui.layout.menu_body();
        let to = |from: usize, last: usize| {
            if up {
                from.saturating_sub(1)
            } else {
                (from + 1).min(last)
            }
        };
        let Some(m) = self.ui.menus.last_mut() else {
            return;
        };
        if dialogue {
            // The list is centred on the focused line.
            m.cursor = to(m.cursor, count.saturating_sub(1));
            m.shift = None;
            return;
        }
        let last = count.saturating_sub(body);
        loop {
            m.scroll = to(m.scroll, last);
            let seen = m.scroll..(m.scroll + body).min(count);
            if seen.contains(&m.cursor) {
                break;
            }
            let mut near = seen.filter(|i| !rows[*i].heading);
            if let Some(row) = if up { near.next_back() } else { near.next() } {
                m.cursor = row;
                break;
            }
            // Only headings in view: go on to a row that can take the focus.
            if m.scroll == 0 || m.scroll == last {
                break;
            }
        }
        self.preview_theme(&menu);
    }

    /// Keys inside a menu. Returns false to let the key reach bindings.
    pub(super) fn menu_key(&mut self, k: KeyEvent, io: &mut Io<'_>) -> bool {
        let Some(menu) = self.ui.menus.last().cloned() else {
            return false;
        };
        let rows = ui::menu_rows(self, &menu.kind);
        let count = if menu.kind == MenuKind::Dialogue {
            self.nav.matches.len()
        } else {
            rows.len()
        };
        let selectable = !matches!(menu.kind, MenuKind::Help | MenuKind::Stats);
        let visible = self.ui.layout.menu_body();
        let last = count.saturating_sub(visible);
        // Move to the next row that is not a heading.
        let step = |m: &mut Menu, d: isize| {
            for _ in 0..count {
                m.cursor = (m.cursor as isize + d).rem_euclid(count.max(1) as isize) as usize;
                if menu.kind == MenuKind::Dialogue || !rows[m.cursor].heading {
                    break;
                }
            }
        };
        match k.code {
            KeyCode::Char('=') if menu.kind == MenuKind::Dialogue => {
                self.sync_line(menu.cursor);
                return true;
            }
            KeyCode::Char('/') if menu.kind == MenuKind::Dialogue => {
                self.ui.searching = true;
                self.ui.kept_filter = Some(self.nav.query.clone());
                self.ui.prompt = Some(Editor::default());
            }
            KeyCode::Char(key @ ('J' | 'K' | 'd'))
                if matches!(menu.kind, MenuKind::Playlist(_))
                    && !k.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                let edit = match key {
                    'J' => Edit::Down,
                    'K' => Edit::Up,
                    _ => Edit::Remove,
                };
                self.edit_playlist(menu.cursor, edit);
            }
            KeyCode::Char('j') | KeyCode::Down => {
                if let Some(m) = self.ui.menus.last_mut() {
                    if selectable {
                        step(m, 1)
                    } else {
                        m.scroll = (m.scroll + 1).min(last)
                    }
                }
            }
            KeyCode::Char('k') | KeyCode::Up => {
                if let Some(m) = self.ui.menus.last_mut() {
                    if selectable {
                        step(m, -1)
                    } else {
                        m.scroll = m.scroll.min(last).saturating_sub(1)
                    }
                }
            }
            KeyCode::Char('l') | KeyCode::Right if !selectable => {
                if let Some(m) = self.ui.menus.last_mut() {
                    m.scroll = (m.scroll + visible).min(last);
                }
            }
            KeyCode::Char('l') | KeyCode::Right if selectable => self.menu_activate(menu.cursor, 1, io),
            KeyCode::Enter if selectable => self.menu_activate(menu.cursor, 0, io),
            KeyCode::Char('h') | KeyCode::Left => {
                if selectable && rows.get(menu.cursor).is_some_and(|r| r.adjustable) {
                    self.menu_activate(menu.cursor, -1, io);
                } else {
                    self.ui.menus.pop();
                }
            }
            // It takes back the offer below, and the list stays.
            KeyCode::Esc if menu.shift.is_some() => {}
            KeyCode::Esc | KeyCode::Backspace => {
                self.ui.menus.pop();
            }
            _ => return false,
        }
        if let Some(m) = self.ui.menus.last_mut() {
            m.shift = None;
        }
        self.preview_theme(&menu);
        true
    }

    /// Show the theme under the focus when it has moved.
    fn preview_theme(&mut self, before: &Menu) {
        if before.kind == MenuKind::Themes
            && let Some(m) = self.ui.menus.last()
            && m.kind == MenuKind::Themes
            && m.cursor != before.cursor
        {
            let preview = self.theme_choice(m.cursor).ok().map(|(theme, _)| theme);
            if let Some(m) = self.ui.menus.last_mut() {
                m.preview = preview;
            }
        }
    }

    fn edit_playlist(&mut self, index: usize, edit: Edit) {
        let Some(menu) = self.ui.menus.last_mut() else { return };
        let MenuKind::Playlist(items) = &menu.kind else { return };
        let play = matches!(edit, Edit::Play);
        match playlist::apply(&self.engine, items, index, edit) {
            Ok(_) if play => {
                self.ui.menus.pop();
            }
            Ok(cursor) => match playlist::read(&self.engine) {
                Ok(updated) => {
                    // Keys sent together can precede mpv's position and count events.
                    self.media.playlist_count = updated.len();
                    self.media.playlist_pos = playlist::position(&self.engine);
                    menu.cursor = cursor.min(updated.len() - 1);
                    menu.kind = MenuKind::Playlist(updated.into());
                }
                Err(e) => {
                    self.ui.menus.pop();
                    self.say(Tone::Error, e);
                }
            },
            Err(e) => self.say(Tone::Error, e),
        }
    }

    pub(super) fn pick_episode(&mut self, ep: String) {
        if self.ctx.episode.as_ref() != Some(&ep) {
            self.episode_pick = Some(ep);
            self.end = Some((EndKind::Episode, None));
        }
    }

    /// Act on a menu row. `dir` is -1/+1 for adjustable values, 0 for Enter.
    pub fn menu_activate(&mut self, row: usize, dir: i32, io: &mut Io<'_>) {
        let Some(menu) = self.ui.menus.last().cloned() else {
            return;
        };
        let rows = ui::menu_rows(self, &menu.kind);
        if menu.kind == MenuKind::Dialogue {
            if !self.dialogue_is_current() {
                self.ui.menus.pop();
                self.say(Tone::Info, "Subtitle track changed");
            } else if let Some(t) = self.nav.cue(row).map(|c| c.start) {
                self.ui.menus.pop();
                self.seek_to(t + self.subtitle_delay());
            }
            return;
        }
        let Some(r) = rows.get(row) else { return };
        let up = dir >= 0;
        match r.action.clone() {
            ui::RowAction::None => {}
            ui::RowAction::Track(slot, id) => self.choose_track(slot, id),
            ui::RowAction::Second => self.cycle_track(Slot::Second, up),
            ui::RowAction::SubScale => {
                let v = self.settings.subtitles.scale + if up { 0.1 } else { -0.1 };
                self.settings.subtitles.scale = (v.clamp(0.3, 3.0) * 10.0).round() / 10.0;
                self.fit_captions();
                self.remember("subtitles.scale", |s| &mut s.subtitles.scale);
            }
            ui::RowAction::SubPos => {
                let cur = self.settings.subtitles.position.unwrap_or(100.0);
                let v = (cur + if up { 2.0 } else { -2.0 }).clamp(0.0, 150.0);
                // Back at the bottom, captions follow the controls again.
                self.settings.subtitles.position = (v != 100.0).then_some(v);
                self.set_prop("sub-pos", format!("{v}"));
                self.ui.subtitle_position = v as u32;
                self.remember("subtitles.position", |s| &mut s.subtitles.position);
            }
            ui::RowAction::SubDelay => {
                let s = self.settings.playback.sub_delay_step;
                self.set_sub_delay(self.subtitle_delay() + if up { s } else { -s });
            }
            ui::RowAction::SubStyle => {
                self.settings.subtitles.keep_ass_style = !self.settings.subtitles.keep_ass_style;
                let v = if self.settings.subtitles.keep_ass_style {
                    "no"
                } else {
                    "force"
                };
                self.set_prop("sub-ass-override", v.into());
                self.remember("subtitles.keep_ass_style", |s| &mut s.subtitles.keep_ass_style);
            }
            ui::RowAction::Speed => {
                let s = self.settings.playback.speed_step;
                self.set_speed(self.speed() + if up { s } else { -s });
            }
            ui::RowAction::Language(slot) => {
                // Cycle the preferred language through those on offer.
                let mut langs: Vec<String> = self
                    .media
                    .tracks
                    .iter()
                    .filter(|t| t.kind == slot.kind() && !t.lang.is_empty())
                    .map(|t| t.lang.clone())
                    .collect();
                let mut seen = HashSet::new();
                langs.retain(|lang| seen.insert(lang.clone()));
                // An empty preference is automatic: the file's default.
                langs.push(String::new());
                if langs.len() == 1 {
                    self.say(Tone::Info, "No tagged languages");
                } else {
                    let field = if slot == Slot::Audio {
                        &mut self.settings.playback.audio_lang
                    } else {
                        &mut self.settings.playback.sub_lang
                    };
                    let next = if up { 1 } else { langs.len() - 1 };
                    let pos = langs
                        .iter()
                        .position(|l| l == field)
                        .map_or(0, |p| (p + next) % langs.len());
                    *field = langs[pos].clone();
                    let value = field.clone();
                    if !value.is_empty() {
                        let _ = self.pick_track(slot, &TrackPick::Lang(value.clone()));
                    }
                    if slot == Slot::Audio {
                        self.set_prop("alang", value);
                        self.remember("playback.audio_lang", |s| &mut s.playback.audio_lang);
                    } else {
                        self.set_prop("slang", value);
                        self.remember("playback.sub_lang", |s| &mut s.playback.sub_lang);
                    }
                }
            }
            ui::RowAction::Quality => self.open(MenuKind::Quality),
            ui::RowAction::PickQuality(label) => {
                let current = self.ctx.qualities.iter().find(|q| q.1).map(|q| q.0.clone());
                if current.as_deref() == Some(label.as_str()) {
                    self.ui.menus.pop();
                } else {
                    self.quality_pick = Some(label);
                    self.end = Some((EndKind::Quality, None));
                }
            }
            ui::RowAction::AutoSkip(kind) => {
                // The row shows the caller's choice and the viewer's together; turning it
                // off clears both, turning it on is the viewer's own setting.
                if self.auto_skips(&kind) {
                    self.settings.playback.auto_skip.retain(|k| *k != kind);
                    self.ctx.auto_skip.retain(|k| *k != kind);
                } else {
                    self.settings.playback.auto_skip.push(kind);
                }
                self.remember("playback.auto_skip", |s| &mut s.playback.auto_skip);
            }
            ui::RowAction::PlayItem => self.edit_playlist(row, Edit::Play),
            ui::RowAction::Episode(ep) => {
                self.ui.menus.pop();
                self.pick_episode(ep);
            }
            ui::RowAction::Theme => self.open(MenuKind::Themes),
            ui::RowAction::PickTheme => match self.theme_choice(row) {
                Ok((theme, overrides)) => {
                    self.settings.theme = theme;
                    self.ui.menus.pop();
                    // A saved pick lives in the file; any other stays an
                    // override so that reloading keeps it for the run.
                    if self.save("theme.name").is_some() {
                        self.overrides.retain(|o| !o.starts_with("theme.name="));
                    } else {
                        self.overrides = overrides;
                    }
                }
                Err(e) => self.say(Tone::Error, e),
            },
            ui::RowAction::Glyphs => {
                self.settings.ui.glyphs = match self.settings.ui.glyphs {
                    config::Glyphs::Unicode => config::Glyphs::Ascii,
                    config::Glyphs::Ascii => config::Glyphs::Unicode,
                };
                self.remember("ui.glyphs", |s| &mut s.ui.glyphs);
            }
            ui::RowAction::Controls => {
                let all = [Controls::OnInput, Controls::Always, Controls::Hidden];
                let next = if up { 1 } else { all.len() - 1 };
                let at = all.iter().position(|c| *c == self.settings.ui.controls);
                self.settings.ui.controls = all[(at.unwrap_or(0) + next) % all.len()];
                self.remember("ui.controls", |s| &mut s.ui.controls);
            }
            ui::RowAction::Thumbnails => {
                self.settings.ui.thumbnails = !self.settings.ui.thumbnails;
                if !self.settings.ui.thumbnails {
                    self.previews.close();
                }
                self.remember("ui.thumbnails", |s| &mut s.ui.thumbnails);
            }
            ui::RowAction::FullTerminal => {
                self.toggle_full(io);
                self.settings.ui.full_terminal = self.ui.full_terminal;
                self.remember("ui.full_terminal", |s| &mut s.ui.full_terminal);
            }
            ui::RowAction::Stats => self.open(MenuKind::Stats),
        }
        if let Some(m) = self.ui.menus.last_mut()
            && m.kind == menu.kind
        {
            m.cursor = row;
        }
    }
}
