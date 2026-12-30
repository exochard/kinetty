//! Moving through a film: seeks, loops, chapters and the queue.

use super::{App, Tone};
use crate::command::SeekTarget;
use crate::engine::Chapter;
use crate::session::EndKind;
use crate::timeline::{Motion, PendingSeek};

impl App {
    pub fn chapters(&self) -> Vec<Chapter> {
        if self.media.chapters.is_empty() {
            self.ctx.chapter_marks.clone()
        } else {
            self.media.chapters.clone()
        }
    }

    pub fn current_chapter_title(&self, at: f64) -> Option<String> {
        let chapters = self.chapters();
        chapters
            .iter()
            .rev()
            .find(|c| c.time <= at)
            .map(|c| crate::text::clean(&c.title))
            .filter(|t| !t.is_empty())
    }

    pub fn has_previous(&self) -> bool {
        if self.ctx.is_session() {
            self.ctx.has_previous
        } else {
            self.media.playlist_pos.is_some_and(|p| p > 0)
        }
    }

    pub fn has_next(&self) -> bool {
        if self.ctx.is_session() {
            self.ctx.has_next
        } else {
            self.media
                .playlist_pos
                .is_some_and(|p| p + 1 < self.media.playlist_count)
        }
    }

    pub(super) fn seek_to(&mut self, target: f64) -> Option<u64> {
        self.move_to(target, Motion::Jump, self.shown_time())
    }

    pub(super) fn landing(&self, target: SeekTarget) -> f64 {
        let now = self.shown_time().unwrap_or(0.0);
        let end = self.media.duration.unwrap_or(f64::MAX);
        crate::timeline::resolve(target, now, end, self.media.frame.unwrap_or(0.05))
    }

    pub(super) fn cannot_seek(&self) -> &'static str {
        if self.media.ready() {
            "This stream cannot seek"
        } else {
            "Waiting for media"
        }
    }

    pub(super) fn move_to(&mut self, target: f64, motion: Motion, origin: Option<f64>) -> Option<u64> {
        if !self.media.can_seek() {
            self.say(Tone::Info, self.cannot_seek());
            return None;
        }
        let (t, mode) = if self.ui.precision.is_some() {
            (target, "absolute+exact")
        } else {
            (self.landing(SeekTarget::Absolute(target)), "absolute")
        };
        self.replaying = None;
        let id = self.send_cmd(&["seek", &format!("{t:.3}"), mode])?;
        if let Some(from) = origin {
            self.nav.jumps.record(motion, from, t);
        }
        self.ui.pending_seek = Some(PendingSeek::new(id, t));
        Some(id)
    }

    pub(super) fn loop_point(&mut self) {
        if !self.media.can_seek() {
            self.say(Tone::Info, "This stream cannot loop");
            return;
        }
        let Some(now) = self.ui.precision.map(|p| p.cursor).or(self.shown_time()) else {
            return;
        };
        if self.nav.loop_end.is_some() {
            self.set_prop("ab-loop-b", "no".into());
            self.set_prop("ab-loop-a", "no".into());
            self.nav.loop_end = None;
            self.nav.loop_start = None;
            self.say(Tone::Info, "Loop off");
        } else if let Some(a) = self.nav.loop_start {
            if now <= a {
                self.nav.loop_start = None;
                self.say(Tone::Info, "Loop cancelled · end must follow start");
                return;
            }
            self.set_prop("ab-loop-a", a.to_string());
            self.set_prop("ab-loop-b", now.to_string());
            self.nav.loop_end = Some(now);
            self.seek_to(a);
            self.say(
                Tone::Info,
                format!("Loop {} – {}", crate::text::clock(a), crate::text::clock(now)),
            );
        } else {
            self.nav.loop_start = Some(now);
            self.say(Tone::Info, format!("Loop start · {}", crate::text::clock(now)));
        }
    }

    pub(super) fn seek_by(&mut self, delta: f64) {
        if self.shown_time().is_some() {
            self.seek_to(self.landing(SeekTarget::Relative(delta)));
        } else {
            self.say(Tone::Info, self.cannot_seek());
        }
    }

    pub(super) fn chapter_step(&mut self, forward: bool) {
        let chapters = self.chapters();
        let Some(now) = self.shown_time() else { return };
        if chapters.is_empty() {
            self.say(Tone::Info, "No chapters");
            return;
        }
        let target = if forward {
            chapters.iter().find(|c| c.time > now + 0.5).map(|c| c.time)
        } else {
            // Back to this chapter's start, or the previous one when near it.
            chapters.iter().rev().find(|c| c.time < now - 2.0).map(|c| c.time)
        };
        match target {
            Some(t) => {
                if let Some(title) = self.current_chapter_title(t + 0.01) {
                    self.say(Tone::Info, title);
                }
                self.seek_to(t);
            }
            None if !forward => {
                self.seek_to(0.0);
            }
            None => self.say(Tone::Info, "Last chapter"),
        }
    }

    pub(super) fn go(&mut self, next: bool) {
        if next && !self.has_next() || !next && !self.has_previous() {
            self.say(
                Tone::Info,
                if next {
                    "This is the last item"
                } else {
                    "This is the first item"
                },
            );
            return;
        }
        if self.ctx.is_session() {
            self.end = Some((if next { EndKind::Next } else { EndKind::Previous }, None));
        } else {
            self.async_cmd(&[if next { "playlist-next" } else { "playlist-prev" }]);
        }
    }
}
