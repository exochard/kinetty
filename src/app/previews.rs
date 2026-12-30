//! The small picture over the timeline.

use std::time::Instant;

use super::{App, Io, Previews};
use crate::kitty::{Frame, FramePixels};
use crate::render;
use crate::thumbs::{Ask, Thumb, Thumbnailer, What};
use crate::ui::{self, Hit};

impl Previews {
    pub(super) fn close(&mut self) {
        self.leaving.retain(|thread| !thread.is_finished());
        let both = [self.worker.take(), self.fine.take()];
        self.leaving.extend(both.into_iter().flatten().map(Thumbnailer::stop));
    }
}

/// Previews lie over the text.
const THUMB_Z: i32 = 10;

impl App {
    pub(super) fn update_thumb(&mut self, hit: Option<&Hit>, col: u16, io: &mut Io<'_>) {
        let over = self.ui.menus.is_empty()
            && self.ui.prompt.is_none()
            && matches!(hit, Some(Hit::Timeline))
            && self.settings.ui.thumbnails
            && self.media.can_seek();
        let time = if over {
            self.ui.layout.time_at(col, self.media.duration)
        } else {
            None
        };
        match time {
            Some(t) => {
                // Quantize so small moves reuse the picture in flight.
                let dur = self.media.duration.unwrap_or(1.0);
                let q = (dur / 400.0).max(1.0);
                let t = self.ui.precision.map_or_else(|| (t / q).round() * q, |p| p.cursor);
                // The picture goes along with the pointer until the next one
                // is there. One from too far away would show another scene.
                if self.ui.thumb_shown.is_some_and(|(shown, _)| self.far(t, shown)) {
                    self.ui.thumb_shown = None;
                    io.writer.remove(&[render::THUMB_ID]);
                }
                self.ask_preview(t);
            }
            None => {
                let requested = self.ui.thumb_asked.take();
                let shown = self.ui.thumb_shown.take();
                if requested.is_some() || shown.is_some() {
                    if let Some(w) = &self.previews.worker {
                        w.cancel();
                    }
                    io.writer.remove(&[render::THUMB_ID]);
                }
            }
        }
    }

    /// Whether two times lie further apart on the timeline than half a preview.
    fn far(&self, a: f64, b: f64) -> bool {
        let film = self.media.duration.unwrap_or(1.0);
        let width = f64::from(ui::thumb_size(self).0) / f64::from(self.ui.size.cell_w());
        let span = self.ui.precision.map_or(film, |p| p.window(film).1);
        let bar = self.ui.layout.bar.map_or(1.0, |bar| f64::from(bar.width));
        (a - b).abs() / span * bar > width / 2.0
    }

    /// Bring the preview to the cursor.
    pub(super) fn follow_cursor(&mut self, io: &mut Io<'_>) {
        let (width, height) = ui::thumb_size(self);
        let place = ui::thumb_place(self, width, height);
        if let (Some((_, at)), Some(place)) = (&mut self.ui.thumb_shown, place)
            && *at != place
        {
            *at = place;
            io.writer.place(render::THUMB_ID, place, THUMB_Z);
        }
    }

    /// Ask once for the picture at `time`, in the shape the film has now.
    pub(super) fn ask_preview(&mut self, time: f64) {
        let size = ui::thumb_size(self);
        if self.ui.thumb_asked == Some((time, size)) {
            return;
        }
        let exact = self.ui.precision.is_some();
        let Some(thumbs) = self.preview_worker() else { return };
        thumbs.request(Ask {
            time,
            size,
            exact,
            what: What::Preview,
        });
        self.ui.thumb_asked = Some((time, size));
    }

    /// The decoder for the item playing now, started on demand.
    pub(super) fn preview_worker(&mut self) -> Option<&Thumbnailer> {
        let path = self.media.path.clone();
        // An item that is still opening may yet be refused.
        if !self.media.ready() || path.is_empty() || path == "-" || path.starts_with("fd://") {
            return None;
        }
        if self.previews.worker.is_none() || self.previews.source != path {
            self.previews.close();
            self.previews.worker = Some(self.decoder(false)?);
            self.previews.source = path;
        } else if self.ui.thumb_asked.is_none() && self.previews.worker.as_ref().is_some_and(Thumbnailer::ended) {
            // Its server may be back by the time the cursor is.
            self.previews.worker = Some(self.decoder(false)?);
        }
        self.previews.worker.as_ref()
    }

    pub(super) fn decoder(&self, fine: bool) -> Option<Thumbnailer> {
        let path = self.media.path.clone();
        let rules = self.rules.again(&self.engine, &path)?;
        let p = &self.previews;
        let (options, headers) = (p.options.clone(), self.ctx.headers.clone());
        Thumbnailer::spawn(path, options, headers, rules, fine, p.tx.clone()).ok()
    }

    pub(super) fn show_thumb(&mut self, t: Thumb, io: &mut Io<'_>) {
        // A picture from the previous item's decoder is stale.
        if t.source != self.previews.source {
            return;
        }
        let Ask {
            time,
            size: (width, height),
            ..
        } = t.ask;
        let Some((asked, size)) = self.ui.thumb_asked else {
            return;
        };
        if size != t.ask.size || t.ask.what != What::Preview || self.far(asked, time) {
            return;
        }
        // It can be there before the first draw with the cursor in it.
        if self.ui.layout.hover_tip.is_none() {
            self.relayout(Instant::now());
        }
        let Some(place) = ui::thumb_place(self, width, height) else {
            return;
        };
        self.ui.thumb_shown = Some((time, place));
        let frame = Frame {
            width,
            height,
            pixels: FramePixels::Bytes(t.pixels),
            place,
            stretch: None,
            png: None,
            z: THUMB_Z,
            image_id: render::THUMB_ID,
            transient: self.ui.screen.transient,
        };
        io.writer.frames().put(frame);
    }
}
