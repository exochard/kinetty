//! Settings and themes while the player runs, and their way to the file.

use super::run::player_options;
use super::{App, Io, Tone, Unconfirmed};
use crate::command::TrackPick;
use crate::config::{self, Settings};
use crate::engine::Slot;

/// Values the file did not change since it was last read keep what the viewer
/// chose in the player.
fn keep_adjustments(new: &mut Settings, file: &Settings, now: &Settings) {
    fn keep<T: PartialEq + Clone>(new: &mut T, file: &T, now: &T) {
        if new == file {
            *new = now.clone();
        }
    }
    let (n, f, v) = (&mut new.subtitles, &file.subtitles, &now.subtitles);
    keep(&mut n.scale, &f.scale, &v.scale);
    keep(&mut n.position, &f.position, &v.position);
    keep(&mut n.keep_ass_style, &f.keep_ass_style, &v.keep_ass_style);
    let (n, f, v) = (&mut new.playback, &file.playback, &now.playback);
    keep(&mut n.audio_lang, &f.audio_lang, &v.audio_lang);
    keep(&mut n.sub_lang, &f.sub_lang, &v.sub_lang);
    keep(&mut n.auto_skip, &f.auto_skip, &v.auto_skip);
    let (n, f, v) = (&mut new.ui, &file.ui, &now.ui);
    keep(&mut n.controls, &f.controls, &v.controls);
    keep(&mut n.glyphs, &f.glyphs, &v.glyphs);
    keep(&mut n.thumbnails, &f.thumbnails, &v.thumbnails);
    keep(&mut n.full_terminal, &f.full_terminal, &v.full_terminal);
}

fn theme_override(name: &str) -> String {
    format!("theme.name={}", toml::Value::String(name.into()))
}

pub(super) fn list_themes() -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(config::config_dir().join("themes"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".toml").map(str::to_string))
        .collect();
    names.retain(|n| !n.starts_with('.') && !n.is_empty() && *n == crate::text::clean(n));
    names.extend(config::THEMES.keys().cloned());
    names.sort();
    names.dedup();
    names
}

impl App {
    pub fn palette(&self) -> config::Palette {
        let preview = self.ui.menus.last().and_then(|m| m.preview.as_ref());
        let theme = preview.unwrap_or(&self.settings.theme);
        theme.palette(self.ui.screen.ink, self.ui.screen.paper)
    }

    /// Who decides `key` for this run when it is not the settings file: a
    /// `--set` given at launch, or the active profile.
    fn controller(&self, key: &str) -> Option<String> {
        if self
            .launch_overrides
            .iter()
            .any(|o| o.split_once('=').is_some_and(|(k, _)| k == key))
        {
            return Some("the command line".into());
        }
        self.settings
            .origins
            .get(key)
            .filter(|o| o.starts_with("profile "))
            .cloned()
    }

    /// Write the current value of a setting to the settings file. `None` means
    /// it lasts for this run: a caller session, or a value a profile or the
    /// command line decides. A write that fails is reported by `check_saved`.
    pub(super) fn save(&mut self, key: &'static str) -> Option<u64> {
        if self.ctx.is_session() {
            return None;
        }
        if let Some(by) = self.controller(key) {
            self.say(Tone::Info, format!("For this run only: {by} sets {key}"));
            return None;
        }
        Some(self.saver.as_ref()?.set(key, config::saved(&self.settings, key)))
    }

    /// Hear what became of saved settings. `file_settings` follows the file and
    /// not the wish, so a value that did not get there lasts for this run. True
    /// when there was one.
    pub(super) fn check_saved(&mut self) -> bool {
        let written = self.saver.as_ref().map(config::Saver::written).unwrap_or_default();
        let mut failed = false;
        for config::Written { key, id, error } in written {
            let (heard, rest) = std::mem::take(&mut self.unconfirmed)
                .into_iter()
                .partition(|w: &Unconfirmed| w.key == key && w.id <= id);
            self.unconfirmed = rest;
            let Some(e) = error else {
                if let Some(newest) = Vec::into_iter(heard).last() {
                    (newest.apply)(&mut self.file_settings);
                }
                continue;
            };
            failed = true;
            if key == "theme.name" {
                let name = self.settings.theme.name.as_deref().unwrap_or("default");
                self.overrides.push(theme_override(name));
                self.theme_in_file = self.saved_theme();
            }
            self.say(Tone::Error, format!("Not saved: {e}"));
        }
        failed
    }

    pub(super) fn remember<T: Clone + 'static>(&mut self, key: &'static str, field: fn(&mut Settings) -> &mut T) {
        if let Some(id) = self.save(key) {
            let now = field(&mut self.settings).clone();
            let apply = Box::new(move |s: &mut Settings| *field(s) = now);
            self.unconfirmed.push(Unconfirmed { key, id, apply });
        }
    }

    /// The theme the file names. None when it cannot be read.
    fn saved_theme(&self) -> Option<Option<String>> {
        let own = config::load(self.profile_arg.as_deref(), &[], self.config_file.as_deref());
        Some(own.ok()?.theme.name)
    }

    pub(super) fn theme_choice(&self, index: usize) -> Result<(config::Theme, Vec<String>), String> {
        let mut overrides = self.overrides.clone();
        overrides.retain(|o| !o.starts_with("theme.name="));
        if index == 0 {
            overrides.push(theme_override("default"));
            return Ok((config::Theme::default(), overrides));
        }
        let name = &self.ui.themes[index - 1];
        overrides.push(theme_override(name));
        let s = config::load(self.profile_arg.as_deref(), &overrides, self.config_file.as_deref())?;
        Ok((s.theme, overrides))
    }

    /// The value of a setting, or what the player would have started with.
    pub(super) fn option_or_default(&self, name: &str, value: Option<String>) -> String {
        value
            .or_else(|| self.settings.engine.options.get(name).cloned())
            .or_else(|| self.engine.property(&format!("option-info/{name}/default-value")))
            .unwrap_or_default()
    }

    /// Re-read settings. A broken file leaves the working settings in place.
    /// Bring what is playing in line with settings read again.
    fn apply_settings(&mut self, before: &Settings, io: &mut Io<'_>) {
        let old = player_options(before);
        for ((name, value), (_, was)) in player_options(&self.settings).into_iter().zip(old) {
            if value == was || self.ctx.options.iter().any(|(k, _)| k == name) {
                continue;
            }
            let value = self.option_or_default(name, value);
            match name {
                "volume" => self.set_volume(value.parse().unwrap_or(100.0)),
                "sub-scale" if !self.caption_size_given() => self.fit_captions(),
                _ => self.set_prop(name, value),
            }
            if name == "sub-pos" {
                // The next draw places captions itself unless a setting does.
                self.ui.subtitle_position = u32::MAX;
            }
        }
        for (slot, was, now) in [
            (
                Slot::Audio,
                &before.playback.audio_lang,
                self.settings.playback.audio_lang.clone(),
            ),
            (
                Slot::Subtitles,
                &before.playback.sub_lang,
                self.settings.playback.sub_lang.clone(),
            ),
        ] {
            if *was != now && !now.is_empty() {
                // Hidden subtitles stay hidden: nobody picked these.
                if let Ok(track) = self.find_track(slot, &TrackPick::Lang(now)) {
                    let id = track.map(|t| t.id);
                    self.set_track(slot, id);
                }
            }
        }
        let full = self.settings.ui.full_terminal;
        if full != before.ui.full_terminal && full != self.ui.full_terminal {
            self.toggle_full(io);
        }
        if !self.settings.ui.thumbnails {
            self.previews.close();
        }
    }

    pub(super) fn no_theme(&self) -> Option<String> {
        let name = self.settings.missing_theme.as_ref()?;
        Some(format!("No theme named {name:?}; these are the default colours"))
    }

    pub(super) fn reload(&mut self, profile: Option<String>, io: &mut Io<'_>) {
        let profile = profile.or_else(|| self.profile_arg.clone());
        if let Some(saver) = &self.saver {
            saver.flush();
        }
        let unsaved = self.check_saved();
        // One the file did not take stays until somebody writes another there.
        let now = self.saved_theme();
        if self.theme_in_file.is_some() && now.is_some() && now != self.theme_in_file {
            self.theme_in_file = None;
            self.overrides.retain(|o| !o.starts_with("theme.name="));
        }
        match config::load(profile.as_deref(), &self.overrides, self.config_file.as_deref()) {
            Ok(mut s) => {
                let engine_changed = s.engine != self.settings.engine;
                let file = std::mem::replace(&mut self.file_settings, s.clone());
                keep_adjustments(&mut s, &file, &self.settings);
                let before = std::mem::replace(&mut self.settings, s);
                self.apply_settings(&before, io);
                self.profile_arg = profile;
                self.ui.themes = list_themes();
                let note = if engine_changed {
                    " (engine options apply when the player starts again)"
                } else {
                    ""
                };
                // What went wrong a moment ago stays on the screen.
                if !unsaved {
                    let done = self.no_theme().unwrap_or_else(|| "Settings reloaded".into());
                    self.say(Tone::Info, format!("{done}{note}"));
                }
            }
            Err(e) => self.say(Tone::Error, format!("Kept the previous settings: {e}")),
        }
    }
}
