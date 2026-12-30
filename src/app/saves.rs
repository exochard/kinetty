//! Files on their way to the disk, and leaving while they are.

use std::path::PathBuf;

use super::{App, AppEvent, LikelyFile};
use crate::config;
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
        let file = self.new_file(kind, typed, times, over);
        *self.likely.borrow_mut() = Some((asked, file.clone()));
        file
    }

    /// Where something of the film is saved, named after it and its times.
    pub(super) fn new_file(&self, kind: Kind, typed: &str, times: &[f64], over: bool) -> Result<PathBuf, String> {
        let file = Some(&self.media.path).filter(|p| **p != "-" && !p.contains("://"));
        let stem = file.and_then(|p| Some(crate::text::to_path(p).file_stem()?.to_string_lossy().into_owned()));
        let film = self.ctx.title.clone().or(stem).unwrap_or_else(|| self.display_title());
        crate::save::target(kind, typed, &film, times, over, (self.path_room(), self.ascii()))
    }

    pub(super) fn ascii(&self) -> bool {
        self.settings.ui.glyphs == config::Glyphs::Ascii
    }

    /// How much of a path a message shows: there are words beside it.
    pub(super) fn path_room(&self) -> usize {
        usize::from(self.ui.size.cols).saturating_sub(70).max(24)
    }

    pub(super) fn save_picture(&mut self, typed: &str, over: bool, renderer: &Renderer) -> Result<(), String> {
        let file = self.new_file(Kind::Picture, typed, &self.can_save_picture()?, over)?;
        let shown = |v: Option<f64>| v.unwrap_or_default();
        let name = crate::save::shown(&file, self.path_room(), self.ascii());
        let (mut width, mut height) = render::still_size(shown(self.media.width), shown(self.media.height));
        if self.media.turned {
            std::mem::swap(&mut width, &mut height);
        }
        let tx = self.previews.tx.clone();
        let wake = move || drop(tx.send(AppEvent::Saved));
        let picture = Saving::picture(file, name, over, width, renderer.still((width, height)), wake);
        let picture = picture.map_err(|e| e.to_string())?;
        self.saving.push(picture);
        self.say_saving();
        Ok(())
    }

    /// Asked to leave with something still on its way.
    pub(super) fn wait_for_files(&mut self) {
        if self.leaving.is_none() {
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
        if let Some(paused) = self.leaving.take() {
            self.end = None;
            // What a caller was to play next goes with it.
            (self.quality_pick, self.episode_pick) = (None, None);
            self.set_prop("pause", if paused { "yes" } else { "no" }.into());
            self.reveal();
            self.say_saving();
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
