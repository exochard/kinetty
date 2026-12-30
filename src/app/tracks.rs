//! Choosing tracks, and how late the subtitles come.

use super::{App, Tone};
use crate::command::TrackPick;
use crate::engine::{Slot, Track};
use crate::text::language;

/// What shows captions, and those at the top.
pub(super) const CAPTIONS: [&str; 2] = ["sub-visibility", "secondary-sub-visibility"];

impl App {
    /// The track in a slot, or the one asked for that mpv has yet to confirm.
    pub(super) fn chosen(&self, slot: Slot) -> Option<i64> {
        match self.asked(slot.property()) {
            Some(id) => Some(id as i64).filter(|id| *id != 0),
            None => self.media.track(slot).map(|t| t.id),
        }
    }

    /// Tracks a slot can take. mpv shows none in two slots.
    pub(super) fn offered(&self, slot: Slot) -> impl Iterator<Item = &Track> {
        let first = (slot == Slot::Second).then(|| self.chosen(Slot::Subtitles)).flatten();
        let tracks = self.media.tracks.iter();
        tracks.filter(move |t| t.kind == slot.kind() && Some(t.id) != first)
    }

    pub(super) fn cycle_track(&mut self, slot: Slot, forward: bool) {
        let second = self.chosen(Slot::Second);
        let taken = |t: &&Track| slot != Slot::Subtitles || Some(t.id) != second;
        let mut choices: Vec<_> = self.offered(slot).filter(taken).map(|t| Some(t.id)).collect();
        if choices.is_empty() {
            let nothing = match slot {
                Slot::Audio => "No audio tracks",
                Slot::Subtitles if second.is_none() => "No subtitles",
                Slot::Subtitles => "No other subtitles",
                Slot::Second => "No other subtitles",
            };
            self.say(Tone::Info, nothing);
            return;
        }
        // Subtitles pass through "off" after the last track.
        if slot != Slot::Audio {
            choices.push(None);
        }
        let now = self.chosen(slot);
        let next = match choices.iter().position(|c| *c == now) {
            Some(i) if forward => choices[(i + 1) % choices.len()],
            Some(i) => choices[(i + choices.len() - 1) % choices.len()],
            None => choices[0],
        };
        let label = self
            .media
            .tracks
            .iter()
            .find(|t| t.kind == slot.kind() && Some(t.id) == next);
        let label = label.map_or("off".into(), Track::label);
        self.choose_track(slot, next);
        self.say(Tone::Info, format!("{} {label}", slot.name()));
    }

    /// The track a typed number or language means for a slot.
    pub(super) fn find_track(&self, slot: Slot, pick: &TrackPick) -> Result<Option<&Track>, String> {
        // Of those that fit, one the slot can take, or else the one in the way.
        let named = |fits: &dyn Fn(&Track) -> bool| {
            let shown = || self.media.tracks.iter().find(|t| t.kind == slot.kind() && fits(t));
            self.offered(slot).find(|t| fits(t)).ok_or_else(shown)
        };
        let found = match pick {
            TrackPick::Next | TrackPick::Off => return Ok(None),
            TrackPick::Id(id) => named(&|t| t.id == *id),
            TrackPick::Lang(lang) => {
                let same = |t: &Track| language(&t.lang).eq_ignore_ascii_case(language(lang));
                named(&|t| same(t) || t.title.to_lowercase().contains(lang))
            }
        };
        if let Err(Some(shown)) = found {
            return Err(format!("{} is already shown", shown.label()));
        }
        found.ok().map(Some).ok_or_else(|| match pick {
            TrackPick::Lang(lang) => format!("no {lang} track"),
            TrackPick::Id(id) => format!("no track {id}"),
            TrackPick::Next | TrackPick::Off => String::new(),
        })
    }

    pub(super) fn pick_track(&mut self, slot: Slot, pick: &TrackPick) -> Result<(), String> {
        if *pick == TrackPick::Next {
            self.cycle_track(slot, true);
            return Ok(());
        }
        let id = self.find_track(slot, pick)?.map(|t| t.id);
        self.choose_track(slot, id);
        Ok(())
    }

    /// The viewer picked a track. Whoever picks subtitles wants to see them.
    pub(super) fn choose_track(&mut self, slot: Slot, id: Option<i64>) {
        self.set_track(slot, id);
        if slot != Slot::Audio && id.is_some() && self.subtitles_hidden() {
            self.show_subtitles(true);
        } else if slot == Slot::Second && id.is_some() {
            // mpv's own option may hide this one alone.
            self.show_captions(CAPTIONS[1], true);
        }
    }

    /// Whether chosen subtitles are kept off the picture.
    pub fn subtitles_hidden(&self) -> bool {
        self.asked(CAPTIONS[0])
            .map_or(self.media.subs_hidden, |shown| shown == 0.0)
    }

    fn show_subtitles(&mut self, show: bool) {
        for name in CAPTIONS {
            self.show_captions(name, show);
        }
    }

    /// One of [`CAPTIONS`], known from here on whatever mpv has yet to do.
    pub(super) fn show_captions(&mut self, name: &'static str, show: bool) {
        self.ask(name, f64::from(u8::from(show)), if show { "yes" } else { "no" });
    }

    /// Take the subtitles off the picture, or bring them back. The tracks stay
    /// chosen, so the dialogue and the lines to play again stay as well.
    pub(super) fn hide_subtitles(&mut self) {
        if self.clip_slot().is_none() {
            return self.say(Tone::Info, "No subtitles selected");
        }
        let hidden = self.subtitles_hidden();
        self.show_subtitles(hidden);
        self.say(Tone::Info, if hidden { "Subtitles shown" } else { super::HIDDEN });
    }

    pub fn subtitle_delay(&self) -> f64 {
        self.asked("sub-delay").unwrap_or(self.media.sub_delay)
    }

    /// Select a track, or none.
    pub(super) fn set_track(&mut self, slot: Slot, id: Option<i64>) {
        // mpv refuses a track that shows in the other place already.
        if slot == Slot::Subtitles && id.is_some() && id == self.chosen(Slot::Second) {
            self.set_track(Slot::Second, None);
        }
        if slot == Slot::Second && id.is_some() {
            self.delay_second(self.subtitle_delay());
        }
        let text = id.map_or("no".into(), |id| id.to_string());
        self.ask(slot.property(), id.unwrap_or(0) as f64, &text);
    }

    /// mpv keeps one delay for each slot. Here it belongs to the film.
    pub(super) fn delay_second(&mut self, v: f64) {
        self.async_cmd(&["set", "secondary-sub-delay", &format!("{v:.3}")]);
    }

    pub(super) fn set_sub_delay(&mut self, v: f64) {
        // As far as a clock goes: 99:59:59.
        let v = (v.clamp(-359_999.0, 359_999.0) * 1000.0).round() / 1000.0;
        let before = self.subtitle_delay();
        if self.ask("sub-delay", v, &format!("{v:.3}")) {
            self.delay_second(v);
            self.ui.earlier_delays.push(before);
            self.say(Tone::Info, format!("Subtitle delay {v:+.3} s"));
        }
    }
}
