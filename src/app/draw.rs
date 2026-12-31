//! Layout, drawing, and giving the terminal back for a while.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::{App, Io, Tone};
use crate::config;
use crate::engine::{Slot, Track};
use crate::halo;
use crate::kitty::{self, Frame, FramePixels};
use crate::render::{self, Target};
use crate::session::EndKind;
use crate::term;
use crate::ui::{self, Hit};

impl App {
    pub(super) fn toggle_full(&mut self, io: &mut Io<'_>) {
        self.ui.full_terminal = !self.ui.full_terminal;
        self.set_prop("panscan", if self.ui.full_terminal { "1" } else { "0" }.into());
        self.say(
            Tone::Info,
            if self.ui.full_terminal {
                "Fill · crop to terminal"
            } else {
                "Fit · entire frame"
            },
        );
        self.refresh_layout(io);
    }

    pub(super) fn suspend(&mut self, io: &mut Io<'_>) {
        let was_paused = self.paused();
        let _ = self.engine.command(&["set", "pause", "yes"]);
        let written = io.writer.hold();
        if written {
            io.writer.settle(io.tty);
        }
        let left = written && io.session.suspend().is_ok();
        if left {
            let mut asked;
            loop {
                asked = Instant::now();
                term::stop_job();
                let stopped = asked.elapsed() > Duration::from_millis(5);
                // A signal sent meanwhile arrives together with the wake-up.
                std::thread::sleep(Duration::from_millis(20));
                // `bg` wakes the player too, but the screen is still the shell's.
                let ended = io.signals.end.load(Ordering::SeqCst);
                if ended || !stopped || !term::in_background(io.tty) {
                    break;
                }
            }
            if io.signals.end.load(Ordering::SeqCst) || io.session.resume().is_err() {
                // Ended while stopped, or the shell is gone: the screen is
                // someone else's now. The writer stays on hold.
                term::ignore_background_stops();
                self.end.get_or_insert((EndKind::Cancelled, None));
                return;
            }
            if asked.elapsed() < Duration::from_millis(120) {
                self.say(Tone::Info, "No shell to return to");
            }
        } else {
            self.say(Tone::Error, "The terminal is not taking output");
        }
        io.writer.release();
        self.redraw_clip();
        self.ui.wave_shown = None;
        self.ui.halo_shown = None;
        io.renderer.redraw();
        // One that waits for its first picture starts with that.
        if self.held.is_none() {
            // Behind a key pressed right before, which mpv may still have to hear.
            self.set_prop("pause", if was_paused { "yes" } else { "no" }.into());
        }
        // Not `clear`: it asks for the cursor position through stdout, which
        // may be a file or a caller's pipe.
        if let Ok(area) = io.terminal.size() {
            let _ = io
                .terminal
                .resize(ratatui::layout::Rect::from((ratatui::layout::Position::ORIGIN, area)));
        }
        self.refresh_layout(io);
    }

    pub(super) fn relayout(&mut self, now: Instant) {
        self.ui.layout = ui::layout(self, now);
        // The keyboard moves rows by keeping the focus in view; the wheel
        // starts from where that left them.
        if let Some(menu) = self.ui.menus.last_mut()
            && self.ui.layout.menu.is_some()
        {
            menu.scroll = self.ui.layout.menu_first;
        }
    }

    pub(super) fn refresh_layout(&mut self, io: &mut Io<'_>) {
        if let Ok(s) = term::size(io.tty) {
            if s != self.ui.size {
                self.ui.hover = None;
                self.update_thumb(None, 0, io);
                self.redraw_clip();
                self.ui.wave_shown = None;
                self.ui.halo_shown = None;
            }
            self.ui.size = s;
        }
        self.relayout(Instant::now());
        self.update_target(io);
    }

    fn update_target(&self, io: &mut Io<'_>) {
        let v = self.ui.layout.video_px;
        let hidden = self.ui.clip.as_ref().is_some_and(|clip| !clip.playing);
        io.writer.film(!hidden);
        io.renderer.set_target(Target {
            width: v.2,
            height: v.3,
            place: ui::pixel_place(self.ui.size, v.0, v.1),
            cell: (self.ui.size.cell_w(), self.ui.size.cell_h()),
            visible: !hidden && v.2 > 0 && v.3 > 0,
        });
    }

    /// Whether an mpv option decides how large the captions are.
    pub(super) fn caption_size_given(&self) -> bool {
        ["sub-scale", "sub-font-size"].iter().any(|name| {
            self.settings.engine.options.contains_key(*name) || self.ctx.options.iter().any(|(key, _)| key == name)
        })
    }

    /// Captions shrink with the picture. Where they would end up smaller than
    /// the text around it, or too coarse to read on a slow link, they grow.
    /// What the settings say counts from there.
    pub(super) fn fit_captions(&mut self) {
        // mpv draws a line 38 units high where the picture has 720.
        let line = |height: u32| 38.0 * f64::from(height) / 720.0;
        let (shown, sent) = (
            self.ui.layout.video_px.3,
            self.renderer_stats.size.load(Ordering::Relaxed) as u32,
        );
        let cell = 1.25 * f64::from(self.ui.size.cell_h());
        let mut grown: f64 = 1.0;
        if !self.caption_size_given() {
            for (least, height) in [(cell, shown), (16.0, sent)] {
                if height > 0 {
                    grown = grown.max(least / line(height));
                }
            }
        }
        let scale = (self.settings.subtitles.scale * grown.min(3.0) * 100.0).round() / 100.0;
        if scale != self.ui.caption_scale {
            self.ui.caption_scale = scale;
            self.set_prop("sub-scale", format!("{scale}"));
        }
    }

    /// Take in how bright the film is by now. Returns whether the halo changes.
    pub(super) fn follow_film(&mut self, now: Instant) -> bool {
        let behind = self.renderer_stats.behind.lock().unwrap_or_else(|e| e.into_inner());
        self.ui.halo.follow(&behind, now) && self.ui.on_film
    }

    /// Darken the film behind the text on it, where that needs it.
    fn draw_halo(&mut self, io: &mut Io<'_>) {
        let layout = &self.ui.layout;
        let place = halo::Place {
            rows: layout.rows_on_film.clone(),
            cols: self.ui.size.cols,
            paper: self.palette().panel,
        };
        let stand = layout.stand();
        let shown = !stand.words.is_empty() || stand.line.is_some();
        let missed = {
            let mut behind = self.renderer_stats.behind.lock().unwrap_or_else(|e| e.into_inner());
            behind.at(place, shown)
        };
        // A film that stands still sends no other picture.
        if missed && self.media.paused {
            io.renderer.redraw();
        }
        self.ui.on_film = shown;
        self.ui.halo.stand(stand);
        if !self.ui.halo.redrawn() && self.ui.halo_shown.is_some() {
            return;
        }
        let shades = self.ui.halo.shades((self.ui.size.cell_w(), self.ui.size.cell_h()));
        for (i, id) in render::HALO_IDS.into_iter().enumerate() {
            let shade = shades.get(i);
            if self.ui.halo_shown.as_ref().is_some_and(|shown| shown.get(i) == shade) {
                continue;
            }
            let Some(shade) = shade else {
                io.writer.remove(&[id]);
                continue;
            };
            io.writer.frames().put(Frame {
                width: shade.size.0,
                height: shade.size.1,
                pixels: FramePixels::Clear(shade.rgba.clone()),
                place: kitty::Placement {
                    col: shade.cells.x,
                    row: shade.cells.y,
                    ..Default::default()
                },
                stretch: None,
                png: None,
                z: render::HALO_Z,
                image_id: id,
                transient: false,
            });
        }
        self.ui.halo_shown = Some(shades);
    }

    /// Bring the swell of the timeline to the cursor. Returns whether it is
    /// still on its way.
    fn draw_wave(&mut self, now: Instant, io: &mut Io<'_>) -> bool {
        let waves = self.settings.ui.glyphs == config::Glyphs::Unicode && !self.ui.no_color;
        let cell = (self.ui.size.cell_w(), self.ui.size.cell_h());
        let mut moves = false;
        let mut swell = None;
        match self.ui.layout.bar.filter(|_| waves) {
            Some(bar) => {
                moves = self.ui.wave.step(self.ui.layout.cursor, now);
                if !self.ui.wave.at_rest() {
                    let line = ui::line_colours(self);
                    let dark: Vec<u8> = (bar.x..bar.right()).map(|col| self.ui.halo.at_line(col)).collect();
                    swell = self.ui.wave.picture(&line, &dark, cell).map(|swell| (bar, swell));
                }
            }
            None => self.ui.wave = Default::default(),
        }
        if swell == self.ui.wave_shown {
            return moves;
        }
        let Some((bar, picture)) = &swell else {
            self.ui.wave_shown = None;
            io.writer.remove(&[render::WAVE_ID]);
            return moves;
        };
        io.writer.frames().put(Frame {
            width: picture.size.0,
            height: picture.size.1,
            pixels: FramePixels::Clear(picture.rgba.clone()),
            place: kitty::Placement {
                col: bar.x + picture.cell as u16,
                row: bar.y - u16::from(picture.above > 0),
                y_off: if picture.above > 0 { cell.1 - picture.above } else { 0 },
                ..Default::default()
            },
            stretch: None,
            png: None,
            // Under the letters and the play head.
            z: render::WAVE_Z,
            image_id: render::WAVE_ID,
            transient: false,
        });
        self.ui.wave_shown = swell;
        moves
    }

    /// Returns whether the wave on the timeline is still moving.
    pub(super) fn draw(&mut self, io: &mut Io<'_>) -> anyhow::Result<bool> {
        let now = Instant::now();
        // A preview belongs to the visible timeline; it goes when that hides.
        if !self.controls_visible(now) || self.ui.prompt.is_some() || !self.ui.menus.is_empty() {
            self.ui.hover = None;
            self.update_thumb(None, 0, io);
        }
        // The preview target is computed here so Enter commits what was shown.
        self.ui.prompt_target = self
            .ui
            .prompt
            .as_ref()
            .filter(|_| !self.ui.searching)
            .and_then(|ed| Some((ed.text.clone(), self.preview(&ed.text).ok()?.1?)));
        self.relayout(now);
        if self.settle_clip(io) {
            self.relayout(now);
        }
        if self.ui.precision.is_some() {
            let before = self.ui.thumb_asked.is_some();
            self.update_thumb(self.ui.layout.bar.map(|_| Hit::Timeline).as_ref(), 0, io);
            // The captions make room for the preview from its first moment on.
            if self.ui.thumb_asked.is_some() != before {
                self.relayout(now);
            }
        }
        self.draw_halo(io);
        let moves = self.draw_wave(now, io);
        self.fit_captions();
        // Respect explicit placement and authored ASS styling. Move only
        // default text captions, without changing the video viewport.
        if self.settings.subtitles.position.is_none()
            && !self.settings.engine.options.contains_key("sub-pos")
            && !self.ctx.options.iter().any(|(key, _)| key == "sub-pos")
        {
            // Its lines keep off the lower edge, by about 5 percent of the
            // height at their usual size. Pictures of lines may go down to it.
            let margin = "sub-margin-y";
            let own = self.settings.engine.options.contains_key(margin)
                || self.ctx.options.iter().any(|(key, _)| key == margin);
            let pictures = self.media.track(Slot::Subtitles).is_some_and(Track::pictures);
            let free = if own || pictures {
                0.0
            } else {
                4.0 * self.ui.caption_scale.min(1.0)
            };
            let position = self.ui.layout.subtitle_position(free as u32);
            if position != self.ui.subtitle_position {
                self.ui.subtitle_position = position;
                self.set_prop("sub-pos", position.to_string());
            }
        }
        self.update_target(io);
        self.follow_cursor(io);
        let app = &*self;
        io.terminal.draw(|f| ui::draw(f, app, &app.ui.layout))?;
        Ok(moves)
    }
}
