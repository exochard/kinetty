//! The lines of the dialogue: reading, searching and hearing them again.

use std::time::Instant;

use super::{App, AppEvent, MenuKind, Tone};
use crate::cues::Transcript;
use crate::dialogue::{Source, Then};
use crate::engine::Slot;
use crate::timeline::Motion;

/// A track may hold more lines than mpv has seen.
pub(super) const UNREAD: &str = "No earlier line read yet";

/// Where mpv lists the lines of a slot.
fn lines_of(slot: Slot) -> &'static str {
    match slot {
        Slot::Second => "secondary-sub-lines",
        _ => "sub-lines",
    }
}

impl App {
    pub(super) fn dialogue(&mut self, then: Then) {
        self.dialogue = None;
        if !self.media.ready() {
            self.say(Tone::Info, "Waiting for media");
            return;
        }
        if self.asked(then.slot().property()).is_some() {
            self.later = Some(then);
            return;
        }
        let Some(source) = Source::of(&self.engine, then.slot()) else {
            let none = self.offered(Slot::Subtitles).next().is_none();
            let nothing = match self.chosen(Slot::Subtitles) {
                _ if none => "No subtitles",
                None => "No subtitles selected",
                Some(_) => "Dialogue reads only local files",
            };
            self.say(Tone::Info, nothing);
            return;
        };
        match then {
            _ if self.nav.track.as_ref() != Some(&source) => self.read_dialogue(source, then),
            Then::Browse(query) => self.filter_dialogue(&query, true),
            Then::Find(query) => self.filter_dialogue(&query, false),
            Then::Replay { slot, lines, now } => self.replay_from(slot, lines, now),
            Then::Clip(_) => {}
        }
    }

    fn read_dialogue(&mut self, source: Source, then: Then) {
        let tx = self.previews.tx.clone();
        let wake = move || drop(tx.send(AppEvent::DialogueRead));
        match crate::dialogue::Load::start(source, then, wake) {
            Ok(job) => {
                self.dialogue = Some(job);
                self.say_on("Reading dialogue…".into());
            }
            Err(e) => self.say(Tone::Error, e),
        }
    }

    pub(super) fn filter_dialogue(&mut self, query: &str, browse: bool) {
        self.ui.menus.retain(|m| m.kind != MenuKind::Dialogue);
        self.nav.filter(query);
        if browse {
            self.open(MenuKind::Dialogue);
            self.focus_spoken();
        } else {
            self.jump_match(false);
        }
    }

    /// The playback time in the track's own clock.
    pub fn cue_time(&self) -> f64 {
        self.shown_time().unwrap_or_default() - self.subtitle_delay()
    }

    pub(super) fn focus_spoken(&mut self) {
        let cursor = self.nav.nearest(self.cue_time());
        if let Some(menu) = self.ui.menus.last_mut() {
            menu.cursor = cursor;
            menu.shift = None;
        }
    }

    /// Whether the list still belongs to the track on screen.
    pub(super) fn dialogue_is_current(&self) -> bool {
        self.has_read(Slot::Subtitles)
    }

    pub(super) fn has_read(&self, slot: Slot) -> bool {
        self.nav.track.is_some() && Source::of(&self.engine, slot) == self.nav.track
    }

    pub(super) fn jump_match(&mut self, backwards: bool) {
        if !self.dialogue_is_current() {
            self.say(Tone::Info, "Search this subtitle track with /");
            return;
        }
        let Some((i, t)) = self.nav.next(self.cue_time(), backwards) else {
            self.say(Tone::Info, format!("No lines match {}", self.nav.query));
            return;
        };
        if self.seek_to(t + self.subtitle_delay()).is_some() {
            self.say(
                Tone::Info,
                format!("/{}  {}/{}", self.nav.query, i + 1, self.nav.matches.len()),
            );
        }
    }

    /// `=` first shows the delay that would start the focused line at the
    /// playhead; pressed again it applies exactly that.
    pub(super) fn sync_line(&mut self, entry: usize) {
        if !self.dialogue_is_current() {
            self.ui.menus.pop();
            self.say(Tone::Info, "Subtitle track changed");
            return;
        }
        let Some(delay) = self.shown_time().zip(self.nav.cue(entry)).map(|(now, c)| now - c.start) else {
            return;
        };
        let Some(menu) = self.ui.menus.last_mut() else { return };
        match menu.shift.take() {
            None => menu.shift = Some(delay),
            Some(offered) => {
                self.ui.menus.pop();
                self.set_sub_delay(offered);
            }
        }
    }

    /// Hear the line on the screen again, or the one before when that has only
    /// begun. `lines` counts back from there.
    pub(super) fn replay(&mut self, lines: usize) {
        if !self.media.can_seek() {
            self.say(Tone::Info, self.cannot_seek());
            return;
        }
        let slot = match (self.chosen(Slot::Subtitles), self.chosen(Slot::Second)) {
            (Some(_), _) => Slot::Subtitles,
            (None, Some(_)) => Slot::Second,
            (None, None) => {
                self.say(Tone::Info, "No subtitles selected");
                return;
            }
        };
        let now = self.cue_time();
        if self.asked(slot.property()).is_some() {
            self.later = Some(Then::Replay { slot, lines, now });
            return;
        }
        self.replay_from(slot, lines, now);
    }

    /// mpv has answered for a track: what was asked of its lines meanwhile.
    pub(super) fn ask_again(&mut self) {
        match self.later.take() {
            Some(Then::Replay { slot, lines, now }) => self.replay_from(slot, lines, now),
            Some(then) => self.dialogue(then),
            None => {}
        }
    }

    /// `now` is when somebody asked, in the track's own clock.
    pub(super) fn replay_from(&mut self, slot: Slot, lines: usize, now: f64) {
        let read;
        let own = self.has_read(slot);
        let known = if own {
            &self.nav.transcript
        } else {
            let Some(text) = self.engine.property(lines_of(slot)) else {
                // Before 0.42 mpv lists no lines. Those that are text can be read.
                let text = self.media.track(slot).is_some_and(|t| !t.pictures());
                return match Source::of(&self.engine, slot).filter(|_| text) {
                    Some(source) => self.read_dialogue(source, Then::Replay { slot, lines, now }),
                    None => self.replay_unseen(slot, lines, now),
                };
            };
            read = Transcript::from_mpv(&text).unwrap_or_default();
            &read
        };
        // mpv has a file beside the film as a whole, and a track inside it as
        // far as the film has run.
        let whole = own || self.media.track(slot).is_some_and(|t| t.external);
        // It reads them where the film is, whatever delay they show with.
        let from = if whole { f64::MIN } else { self.nav.heard.0 };
        let beginning = known.first().filter(|t| whole && *t <= now);
        if let Some(t) = known.back(now, lines, from).or(beginning) {
            let t = (t + self.subtitle_delay()).max(0.0);
            if self.move_to(t, Motion::Automatic, None).is_some() {
                self.play_again(t);
            }
        } else if whole {
            self.say(Tone::Info, "No line before this one");
        } else if let Some(source) = Source::of(&self.engine, slot) {
            self.read_dialogue(source, Then::Replay { slot, lines, now });
        } else {
            self.say(Tone::Info, UNREAD);
        }
    }

    /// Whether mpv keeps its lines to itself, as it did before 0.42.
    pub(super) fn lines_unlisted(&self, slot: Slot) -> bool {
        self.engine.property(lines_of(slot)).is_none()
    }

    /// The same for lines that are pictures. mpv alone knows their times.
    pub(super) fn replay_unseen(&mut self, slot: Slot, lines: usize, now: f64) {
        let (name, start) = match slot {
            Slot::Second => ("secondary", "secondary-sub-start"),
            _ => ("primary", "sub-start"),
        };
        let shown = self.engine.property(start).and_then(|t| t.parse::<f64>().ok());
        // One that has only begun is not heard yet.
        let begun = shown.is_some_and(|start| now - start < crate::cues::BEGUN);
        let step = 1 - lines.max(1) as i64 - i64::from(begun);
        self.async_cmd(&["sub-seek", &step.to_string(), name]);
        self.replaying = Some((Instant::now(), self.shown_time().unwrap_or_default()));
    }

    pub(super) fn play_again(&mut self, from: f64) {
        self.say(Tone::Info, format!("Again from {}", crate::text::clock(from)));
        if self.media.paused {
            self.set_prop("pause", "no".into());
        }
    }
}
