//! Files on their way to the disk, and leaving while they are.

use std::path::PathBuf;

use super::{App, AppEvent, LikelyFile};
use crate::config;
use crate::disk::Patience;
use crate::render::{self, Renderer};
use crate::save::{Kind, Saving};
use crate::session::EndKind;

impl App {
    /// The time of the picture that `:w` saves.
    pub(super) fn can_save_picture(&self) -> Result<[f64; 1], String> {
        if self.media.width.is_none() || !self.media.ready() {
            return Err("no picture to save".into());
        }
        Ok([self.media.time.unwrap_or(0.0)])
    }

    /// The same for what is only shown. The disk is asked again when something
    /// about the name changes, and once a second of the film.
    pub(super) fn likely_file(&self, kind: Kind, typed: &str, times: &[f64], over: bool) -> Result<PathBuf, String> {
        let moment = |time: &f64| match kind {
            Kind::Picture => time.floor(),
            Kind::Clip => *time,
        };
        let asked = LikelyFile {
            clip: kind == Kind::Clip,
            typed: typed.to_owned(),
            film: self.media.path.clone(),
            times: times.iter().map(moment).collect(),
            over,
            room: self.path_room(),
        };
        if let Some((before, file)) = &*self.likely.borrow()
            && *before == asked
        {
            return file.clone();
        }
        let file = self.new_file(kind, typed, times, over, Patience::Look);
        // That it is silent stands as well, or every redraw would wait for it.
        let file = file.unwrap_or_else(|| Err(self.silent(typed)));
        *self.likely.borrow_mut() = Some((asked, file.clone()));
        file
    }

    /// Where something of the film is saved, named after it and its times.
    /// None when the disk does not answer.
    fn new_file(
        &self,
        kind: Kind,
        typed: &str,
        times: &[f64],
        over: bool,
        patience: Patience,
    ) -> Option<Result<PathBuf, String>> {
        let file = Some(&self.media.path).filter(|p| **p != "-" && !p.contains("://"));
        let stem = file.and_then(|p| Some(crate::text::to_path(p).file_stem()?.to_string_lossy().into_owned()));
        let film = self.ctx.title.clone().or(stem).unwrap_or_else(|| self.display_title());
        let (room, typed, times) = (self.path_room(), typed.to_owned(), times.to_vec());
        let ascii = self.ascii();
        self.disk.ask(crate::save::about(&typed), patience, move || {
            crate::save::target(kind, &typed, &film, &times, over, (room, ascii))
        })
    }

    pub(super) fn silent(&self, typed: &str) -> String {
        crate::save::silent(typed, (self.path_room(), self.ascii()))
    }

    /// The same for a file that somebody asked for.
    pub(super) fn wanted_file(&self, kind: Kind, typed: &str, times: &[f64], over: bool) -> Result<PathBuf, String> {
        let file = self.new_file(kind, typed, times, over, Patience::Save);
        file.unwrap_or_else(|| Err(self.silent(typed)))
    }

    pub(super) fn ascii(&self) -> bool {
        self.settings.ui.glyphs == config::Glyphs::Ascii
    }

    /// How much of a path a message shows: there are words beside it.
    pub(super) fn path_room(&self) -> usize {
        usize::from(self.ui.size.cols).saturating_sub(70).max(24)
    }

    pub(super) fn save_picture(&mut self, typed: &str, over: bool, renderer: &Renderer) -> Result<(), String> {
        let file = self.wanted_file(Kind::Picture, typed, &self.can_save_picture()?, over)?;
        let shown = |v: Option<f64>| v.unwrap_or_default();
        let name = crate::save::shown(&file, self.path_room(), self.ascii());
        let (mut width, mut height) = render::still_size(shown(self.media.width), shown(self.media.height));
        if self.media.turned {
            std::mem::swap(&mut width, &mut height);
        }
        let tx = self.previews.tx.clone();
        let wake = move || drop(tx.send(AppEvent::Saved));
        let (still, picture) = render::still((width, height));
        let picture = Saving::picture(file, name, over, width, picture, wake);
        let picture = picture.map_err(|e| e.to_string())?;
        self.saving.push(picture);
        // What was asked of mpv before, such as to hide the subtitles, comes first.
        let last = self.ui.asked.values().map(|(request, _)| *request).max();
        self.stills.push((last.unwrap_or(0), still));
        self.draw_stills(renderer);
        self.say_saving();
        Ok(())
    }

    /// Have the pictures drawn that wait for nothing more.
    pub(super) fn draw_stills(&mut self, renderer: &Renderer) {
        // mpv answers in the order it was asked in.
        let answered = self.answered;
        for (_, still) in self.stills.extract_if(.., |(last, _)| *last <= answered) {
            renderer.draw(still);
        }
    }

    /// Files on their way that nobody has stopped.
    pub(super) fn wanted_files(&self) -> impl DoubleEndedIterator<Item = &Saving> {
        self.saving.iter().filter(|saving| !saving.given_up())
    }

    /// The one `:cancel` stops: the last that was begun when it was typed.
    pub(super) fn to_cancel(&self) -> Option<&Saving> {
        let named = |file: &&Saving| self.ui.cancels.as_ref().is_none_or(|part| *part == file.part);
        self.wanted_files().rev().find(named)
    }

    /// Give up the file begun last. `tick` tells when nothing of it is left.
    pub(super) fn cancel_saving(&mut self) {
        if let Some(file) = self.to_cancel() {
            let what = if file.give_up() { "Stopping" } else { "Too late to stop" };
            let text = format!("{what} {}", file.file_name());
            self.say_on(text);
        }
    }

    /// How far the files are, in a word, unless the message says it.
    pub fn saving_badge(&self) -> Option<String> {
        let message = self.ui.message.as_ref().map(|m| &m.text);
        if message.is_some() && message == self.saving_said.as_ref() {
            return None;
        }
        self.wanted_files().next()?;
        Some(format!("saving{}", self.furthest_to_go()))
    }

    /// How far the slowest of them is. A picture never says.
    fn furthest_to_go(&self) -> String {
        let least = self.wanted_files().filter_map(Saving::percent).min();
        least.map_or(String::new(), |percent| format!(" {percent}%"))
    }

    /// What is on its way to a file, and how far it is. The second is for a row
    /// without room for the names.
    fn saving_text(&self) -> [String; 2] {
        let names = self.wanted_files().map(|saving| match saving.percent() {
            Some(percent) => format!("{percent}%  {}", saving.file_name()),
            None => saving.file_name().into(),
        });
        let names = names.collect::<Vec<_>>().join(", ");
        // A picture is there before anybody could stop it.
        let slow = self.wanted_files().any(|saving| saving.percent().is_some());
        let [leave, short] = match self.leaving {
            None if slow => ["  :cancel stops it"; 2],
            None => [""; 2],
            Some(_) if self.can_stay() => ["   q leaves without it  Esc stays", "  q loses it  Esc stays"],
            Some(_) => ["   q leaves without it", "  q loses it"],
        };
        let far = self.furthest_to_go();
        [format!("Saving {names}{leave}"), format!("Saving{far}{short}")]
    }

    pub(super) fn say_saving(&mut self) {
        let [text, short] = self.saving_text();
        self.say_on(text.clone());
        if let Some(message) = &mut self.ui.message {
            message.short = Some(short);
        }
        self.saving_said = Some(text);
    }

    /// Keep the message of the files up to date, and bring it back once another
    /// that took its place is over. `ended` says that one of them is done.
    pub(super) fn follow_saving(&mut self, ended: bool) -> bool {
        if self.wanted_files().next().is_none() {
            return false;
        }
        let ours = |m: &super::Message| Some(&m.text) == self.saving_said.as_ref();
        let shown = self.ui.message.as_ref().is_some_and(ours);
        if !shown {
            // A row that shows keys keeps them; the badge is beside those.
            let keys = self.ui.clip.is_some() || self.ui.precision.is_some() || self.ui.prompt.is_some();
            let back = self.leaving.is_some() && ended || self.ui.message.is_none() && !keys;
            if back {
                self.say_saving();
            }
            return back;
        }
        let [now, short] = self.saving_text();
        if self.saving_said.as_ref() == Some(&now) {
            return false;
        }
        if let Some(message) = &mut self.ui.message {
            (message.text, message.short) = (now.clone(), Some(short));
        }
        self.saving_said = Some(now);
        true
    }

    /// The message asks whether to go without a file.
    pub fn asks_to_leave(&self) -> bool {
        self.leaving.is_some() && self.ui.message.as_ref().map(|m| &m.text) == self.saving_said.as_ref()
    }

    /// Asked to leave with something still on its way.
    pub(super) fn wait_for_files(&mut self) {
        if self.leaving.is_none() {
            self.play_clip(false);
            self.leaving = Some(self.paused());
            self.set_prop("pause", "yes".into());
            self.say_saving();
        }
    }

    /// Whether the viewer asked to leave, and there is a film to come back to.
    pub(super) fn can_stay(&self) -> bool {
        !matches!(
            self.end,
            None | Some((EndKind::Eof | EndKind::Error | EndKind::Cancelled, _))
        )
    }

    /// Go on with the film after all.
    pub(super) fn stay(&mut self) {
        // The film still plays when both keys came at once.
        if self.leaving.is_none() && self.wanted_files().next().is_some() {
            self.end = None;
            (self.quality_pick, self.episode_pick) = (None, None);
        }
        if let Some(paused) = self.leaving.take() {
            self.end = None;
            // What a caller was to play next goes with it.
            (self.quality_pick, self.episode_pick) = (None, None);
            self.set_prop("pause", if paused { "yes" } else { "no" }.into());
            self.reveal();
            // Its keys have the row in the clip view, with the badge beside them.
            if self.ui.clip.is_some() {
                self.ui.message = None;
            } else {
                self.say_saving();
            }
        }
    }

    /// Leave, the second time without waiting for anything.
    pub(super) fn quit(&mut self) {
        self.hurried |= self.end.is_some();
        // The last word of the viewer counts, also over the next episode. How
        // the film ended by itself stays.
        if self.end.is_none() || self.can_stay() {
            self.end = Some((EndKind::Quit, None));
            (self.quality_pick, self.episode_pick) = (None, None);
        }
    }
}
