//! Keys and the mouse.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use super::{App, ERROR_SECS, Io, Tone};
use crate::actions::ActionId;
use crate::command::Editor;
use crate::dialogue::Then;
use crate::navigation::Prefix;
use crate::session::EndKind;
use crate::timeline::{Motion, Scrub};
use crate::ui::Hit;

/// Held with a letter, these type nothing.
const COMMANDS: KeyModifiers = KeyModifiers::SUPER.union(KeyModifiers::HYPER).union(KeyModifiers::META);

/// Turn a key event into the name used by bindings ("space", "shift-left").
pub fn key_name(k: &KeyEvent) -> Option<String> {
    const ALONE: KeyModifiers = KeyModifiers::ALT.union(COMMANDS);
    let held = |any: KeyModifiers| k.modifiers.intersects(any);
    let with = |shift: bool, name: String| {
        let mut name = if shift { format!("shift-{name}") } else { name };
        for (modifier, word) in [
            (KeyModifiers::ALT, "alt"),
            (KeyModifiers::CONTROL, "ctrl"),
            (KeyModifiers::SUPER, "super"),
            (KeyModifiers::HYPER, "hyper"),
            (KeyModifiers::META, "meta"),
        ] {
            if held(modifier) {
                name = format!("{word}-{name}");
            }
        }
        name
    };
    let base = match k.code {
        KeyCode::Char(' ') => "space".to_string(),
        KeyCode::Char(c) => {
            let (ctrl, shift) = (held(KeyModifiers::CONTROL), held(KeyModifiers::SHIFT));
            // A letter says by itself whether Shift was held, but not with Ctrl.
            return Some(match c {
                c if ctrl => with(shift, c.to_lowercase().to_string()),
                c => with(shift && !c.is_alphabetic() && held(ALONE), c.to_string()),
            });
        }
        KeyCode::Tab => "tab".into(),
        KeyCode::BackTab => "backtab".into(),
        KeyCode::Esc => "esc".into(),
        KeyCode::Enter => "enter".into(),
        KeyCode::Backspace => "backspace".into(),
        KeyCode::Left => "left".into(),
        KeyCode::Right => "right".into(),
        KeyCode::Up => "up".into(),
        KeyCode::Down => "down".into(),
        KeyCode::Home => "home".into(),
        KeyCode::End => "end".into(),
        KeyCode::PageUp => "pageup".into(),
        KeyCode::PageDown => "pagedown".into(),
        KeyCode::Delete => "delete".into(),
        KeyCode::Insert => "insert".into(),
        KeyCode::F(n) => format!("f{n}"),
        _ => return None,
    };
    Some(with(held(KeyModifiers::SHIFT), base))
}

impl App {
    pub(super) fn close_precision(&mut self, io: &mut Io<'_>) {
        self.ui.precision = None;
        self.ui.hover = None;
        self.update_thumb(None, 0, io);
    }

    pub(super) fn on_key(&mut self, k: KeyEvent, io: &mut Io<'_>) {
        crate::text::trace(&format!("raw {:?}", k.code));
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && k.code == KeyCode::Char('c') {
            self.end = Some((EndKind::Quit, None));
            self.hurried = true;
            return;
        }
        if ctrl && k.code == KeyCode::Char('z') {
            self.suspend(io);
            return;
        }
        // On the way out the film stands still, and only that is up for a change.
        if self.end.is_some() {
            if k.code == KeyCode::Esc && self.can_stay() {
                self.stay();
            } else if key_name(&k).and_then(|name| self.settings.keys.get(&name)) == Some(ActionId::Quit) {
                self.quit();
            }
            return;
        }
        if k.code == KeyCode::Esc
            && let Some(scrub) = self.ui.scrub.take()
        {
            // Back to where the drag began; its release then does nothing.
            if let Some(origin) = scrub.origin {
                self.move_to(origin, Motion::Automatic, None);
            }
            return;
        }
        if self.ui.clip.is_some() {
            return self.clip_key(k, io);
        }
        if let Some(mut p) = self.ui.precision {
            let duration = self.media.duration.unwrap_or_default();
            let width = self.ui.layout.bar.map_or(self.ui.size.cols, |bar| bar.width);
            let cell = crate::timeline::time_at(1, width.into(), duration / p.zoom);
            self.ui.message = None;
            let name = key_name(&k).unwrap_or_default();
            match name.as_str() {
                "esc" => return self.close_precision(io),
                "enter" => {
                    self.seek_to(p.cursor);
                    return self.close_precision(io);
                }
                "h" | "left" => p.shift(-cell, duration),
                "l" | "right" => p.shift(cell, duration),
                "k" | "up" => p.zoom = (p.zoom * 2.).min((duration / p.step.unwrap_or(0.001)).max(1.)),
                "j" | "down" => p.zoom = (p.zoom / 2.).max(1.),
                "," | "." => {
                    if let Some(step) = p.step {
                        p.shift(if name == "," { -step } else { step }, duration)
                    } else {
                        self.say(Tone::Info, "Unknown frame rate");
                    }
                }
                _ => {
                    if let Some(id) = self.settings.keys.get(&name) {
                        if !matches!(
                            id,
                            ActionId::Precision | ActionId::CopyTime | ActionId::CopyRange | ActionId::Loop
                        ) {
                            self.close_precision(io);
                        }
                        self.run_action(id, io);
                    }
                    return;
                }
            }
            self.ui.precision = Some(p);
            return;
        }
        // Read by now: what the key brings must not look like the cause.
        let read = Instant::now() + Duration::from_secs(ERROR_SECS - 1);
        self.ui.message.take_if(|m| m.tone == Tone::Error && m.until < read);
        if let Some(job) = &self.dialogue {
            let action = key_name(&k).and_then(|name| self.settings.keys.get(&name));
            // The line is on its way.
            if action == Some(ActionId::Replay) && matches!(job.then, Then::Replay { .. }) {
                return;
            }
            self.dialogue = None;
            self.ui.message = None;
            if k.code == KeyCode::Esc {
                return;
            }
        }
        if let Some(set) = self.nav.mark_pending.take() {
            self.ui.message = None;
            if let KeyCode::Char(c) = k.code
                && c.is_ascii_lowercase()
            {
                if set {
                    if let Some(t) = self.shown_time().filter(|_| self.media.ready()) {
                        self.nav.marks.insert(c, t);
                        self.nav.changed.insert(c, t);
                        self.say(Tone::Info, format!("Mark {c} · {}", crate::text::clock(t)));
                    } else {
                        self.say(Tone::Info, "Waiting for media");
                    }
                } else if let Some(&t) = self.nav.marks.get(&c) {
                    self.seek_to(t);
                } else {
                    self.say(Tone::Error, format!("No mark {c}"));
                }
            }
            return;
        }
        if self.ui.prompt.is_some() {
            self.prompt_key(k, io);
            return;
        }
        if !self.ui.menus.is_empty() && self.menu_key(k, io) {
            return;
        }
        let Some(name) = key_name(&k) else { return };
        crate::text::trace(&format!("key {name}"));
        if !self.ui.menus.is_empty() {
            self.nav.prefix = None;
        } else if matches!(self.nav.prefix, Some(Prefix::Repeat))
            && self.settings.keys.get(&name) == Some(ActionId::Command)
        {
            self.nav.prefix = None;
            if let Some(cmd) = self.ui.last_command.clone() {
                // No command line spoke of a file.
                self.ui.cancels = None;
                self.execute(cmd, None, io);
            } else {
                self.say(Tone::Info, "No command to repeat");
            }
            return;
        }
        if let Some(id) = self.settings.keys.get(&name) {
            self.run_action(id, io);
        } else if self.ui.menus.is_empty()
            && let Ok(digit) = name.parse::<u32>()
        {
            let n = match self.nav.prefix.take() {
                Some(Prefix::Count(n)) => n,
                _ => 0,
            };
            if let Some(value) = n.checked_mul(10).and_then(|n| n.checked_add(digit)) {
                self.nav.prefix = Some(Prefix::Count(value));
            } else {
                self.say(Tone::Error, "Count too large");
            }
        } else {
            self.nav.prefix = None;
        }
    }

    fn prompt_key(&mut self, k: KeyEvent, io: &mut Io<'_>) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let command = ctrl || k.modifiers.intersects(COMMANDS);
        self.ui.before_paste = None;
        // Of what the disk or the film had when Tab asked.
        self.ui.choices = None;
        // Enter stops the file that was named, or none if that is done.
        match k.code {
            KeyCode::Enter => {}
            KeyCode::Esc => self.ui.cancels = None,
            _ => {
                let last = self.wanted_files().next_back().map(|file| file.part.clone());
                self.ui.cancels = last;
            }
        }
        let Some(ed) = self.ui.prompt.as_mut() else { return };
        match k.code {
            KeyCode::Esc => {
                self.ui.prompt = None;
                self.ui.prompt_target = None;
            }
            KeyCode::Enter => self.submit(io),
            KeyCode::Up | KeyCode::Down if !self.ui.searching => {
                ed.text = self.ui.history.recall(&ed.text, k.code == KeyCode::Up);
                ed.end();
            }
            KeyCode::Tab if !self.ui.searching => self.complete_prompt(),
            KeyCode::Backspace => {
                if !ed.backspace() && ed.text.is_empty() {
                    self.ui.prompt = None;
                }
            }
            KeyCode::Delete => ed.delete(),
            KeyCode::Left => ed.left(),
            KeyCode::Right => ed.right(),
            KeyCode::Home => ed.home(),
            KeyCode::End => ed.end(),
            KeyCode::Char('r') if ctrl && !self.ui.searching => {
                ed.text = self.ui.history.search_back(&ed.text);
                ed.end();
            }
            KeyCode::Char('w') if ctrl => ed.clear_word(),
            KeyCode::Char('u') if ctrl => *ed = Editor::default(),
            KeyCode::Char('a') if ctrl => ed.home(),
            KeyCode::Char('e') if ctrl => ed.end(),
            KeyCode::Char(c) if !command => ed.insert(c.encode_utf8(&mut [0; 4])),
            _ => {}
        }
        self.follow_filter();
    }

    /// Narrow the open dialogue list to the phrase being typed.
    pub(super) fn follow_filter(&mut self) {
        if !self.ui.searching || !self.browsing() {
            return;
        }
        let query = match &self.ui.prompt {
            Some(ed) => ed.text.trim().to_owned(),
            None => match self.ui.kept_filter.take() {
                Some(kept) => kept,
                None => return,
            },
        };
        if query != self.nav.query {
            self.nav.filter(&query);
            self.focus_spoken();
            crate::text::trace(&format!("filter kept {}", self.nav.matches.len()));
        }
    }

    pub(super) fn on_mouse(&mut self, m: MouseEvent, io: &mut Io<'_>) -> bool {
        if !self.settings.ui.mouse || self.leaving.is_some() {
            return false;
        }
        if self.ui.clip.is_some() {
            return self.clip_mouse(m);
        }
        if self.ui.precision.is_some() {
            if matches!(m.kind, MouseEventKind::Moved) {
                return false;
            }
            self.close_precision(io);
            return true;
        }
        if !matches!(m.kind, MouseEventKind::Moved) {
            self.nav.prefix = None;
            // Like a key it ends the wait for a line.
            if !matches!(m.kind, MouseEventKind::Up(_)) && self.dialogue.take().is_some() {
                self.ui.message = None;
            }
        }
        let (col, row) = (m.column, m.row);
        let was_visible = self.controls_visible(Instant::now());
        self.ui.hover = Some((col, row));
        self.reveal();
        let hit = self.ui.layout.hit(col, row);
        match m.kind {
            MouseEventKind::Moved => {
                self.update_thumb(hit.as_ref(), col, io);
                // A mouse move over video only matters when it reveals controls.
                !was_visible
                    || matches!(hit, Some(Hit::Timeline) | Some(Hit::Button(_)) | Some(Hit::MenuRow(_)))
                    || self.ui.layout.hover_tip.is_some()
            }
            MouseEventKind::Down(MouseButton::Left) => {
                match hit {
                    Some(Hit::Timeline) => {
                        if let Some(t) = self.ui.layout.time_at(col, self.media.duration)
                            && self.media.can_seek()
                        {
                            self.ui.scrub = Some(Scrub {
                                origin: self.shown_time(),
                                target: t,
                                last_sent: None,
                            });
                        }
                    }
                    Some(Hit::Button(id)) => self.run_action(id, io),
                    Some(Hit::Skip) => self.skip(),
                    Some(Hit::MenuRow(i)) => {
                        if let Some(menu) = self.ui.menus.last_mut() {
                            menu.cursor = i;
                        }
                        self.menu_activate(i, 0, io);
                    }
                    Some(Hit::MenuBack) => {
                        self.ui.menus.pop();
                    }
                    Some(Hit::Panel | Hit::ClipEnd(_) | Hit::ClipStrip) => {}
                    Some(Hit::Video) | None => {
                        if !self.ui.menus.is_empty() || self.ui.prompt.is_some() {
                            self.ui.menus.clear();
                            self.ui.prompt = None;
                        } else {
                            let double = self.ui.last_click.is_some_and(|(t, c, r)| {
                                t.elapsed() < Duration::from_millis(350) && c == col && r == row
                            });
                            if double {
                                // The first click paused; undo it and go full.
                                self.async_cmd(&["cycle", "pause"]);
                                self.toggle_full(io);
                                self.ui.last_click = None;
                            } else {
                                self.async_cmd(&["cycle", "pause"]);
                                self.ui.last_click = Some((Instant::now(), col, row));
                            }
                        }
                    }
                }
                true
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.ui.scrub.is_some() {
                    if let Some(t) = self.ui.layout.time_at(col, self.media.duration) {
                        let now = Instant::now();
                        let send = self
                            .ui
                            .scrub
                            .and_then(|s| s.last_sent)
                            .is_none_or(|l| now.duration_since(l) > Duration::from_millis(90));
                        if send {
                            self.replaying = None;
                            let mode = if crate::engine::only_exactly(t, self.media.duration, self.media.early) {
                                "absolute+exact"
                            } else {
                                "absolute+keyframes"
                            };
                            self.async_cmd(&["seek", &format!("{t:.3}"), mode]);
                        }
                        let last_sent = if send {
                            Some(now)
                        } else {
                            self.ui.scrub.and_then(|s| s.last_sent)
                        };
                        if let Some(scrub) = &mut self.ui.scrub {
                            scrub.target = t;
                            scrub.last_sent = last_sent;
                        }
                    }
                    self.update_thumb(Some(&Hit::Timeline), col, io);
                }
                true
            }
            MouseEventKind::Up(MouseButton::Left) => {
                if let Some(s) = self.ui.scrub.take() {
                    // The button can come up in a column no drag reported.
                    let at = self.ui.layout.time_at(col, self.media.duration).unwrap_or(s.target);
                    let settled = self.media.duration.map_or(at, |d| at.min((d - 0.5).max(0.0)));
                    self.move_to(settled, Motion::Jump, s.origin);
                }
                true
            }
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown => {
                let up = matches!(m.kind, MouseEventKind::ScrollUp);
                match hit {
                    Some(Hit::MenuRow(_)) | Some(Hit::Panel) | Some(Hit::MenuBack) => self.scroll_menu(up),
                    Some(Hit::Timeline) => self.seek_by(if up {
                        self.settings.playback.seek
                    } else {
                        -self.settings.playback.seek
                    }),
                    _ => self.run_action(if up { ActionId::VolumeUp } else { ActionId::VolumeDown }, io),
                }
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_match_binding_names() {
        let k = |code, m| KeyEvent::new(code, m);
        assert_eq!(key_name(&k(KeyCode::Char(' '), KeyModifiers::NONE)).unwrap(), "space");
        assert_eq!(key_name(&k(KeyCode::Char('H'), KeyModifiers::SHIFT)).unwrap(), "H");
        assert_eq!(key_name(&k(KeyCode::Left, KeyModifiers::SHIFT)).unwrap(), "shift-left");
        assert_eq!(
            key_name(&k(KeyCode::Char('C'), KeyModifiers::CONTROL)).unwrap(),
            "ctrl-c"
        );
        let all = KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT | KeyModifiers::SUPER;
        for (key, name) in [
            (k(KeyCode::Char('q'), KeyModifiers::SUPER), "super-q"),
            (
                k(KeyCode::Char('a'), KeyModifiers::CONTROL | KeyModifiers::ALT),
                "ctrl-alt-a",
            ),
            (
                k(KeyCode::Char('1'), KeyModifiers::SHIFT | KeyModifiers::ALT),
                "alt-shift-1",
            ),
            (k(KeyCode::Up, all), "super-ctrl-alt-shift-up"),
        ] {
            assert_eq!(key_name(&key).unwrap(), name);
        }
        assert_eq!(key_name(&k(KeyCode::Tab, KeyModifiers::NONE)).unwrap(), "tab");
    }
}
