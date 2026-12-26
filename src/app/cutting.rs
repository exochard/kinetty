//! The view a clip is cut in: its two ends, the film while it is open, and the
//! way to the file.

use super::*;
use crate::clip::{Before, Clip, Drawn, Job, Window};
use crate::kitty::SharedFrame;
use crate::render::CLIP_IDS;

impl App {
    /// Cut the loop that is set, the line that is spoken, or a few seconds
    /// from here.
    pub(super) fn open_clip(&mut self, typed: String, over: bool, io: &mut Io<'_>) -> Result<(), String> {
        if let Some(clip) = &mut self.ui.clip {
            clip.typed = (typed, over);
            return Ok(());
        }
        let film = self.can_clip()?;
        self.close_precision(io);
        self.ui.menus.clear();
        self.ui.prompt = None;
        self.ui.scrub = None;
        self.ui.message = None;
        self.dialogue = None;
        let read = |name: &str| self.engine.property(name);
        let time = self.shown_time().unwrap_or_default();
        let frame = self.media.frame.unwrap_or(0.04);
        let looped = match (self.nav.loop_start, self.nav.loop_end) {
            (Some(a), Some(b)) => Some([a, b]),
            (Some(a), None) if a < time => Some([a, time]),
            _ => None,
        };
        let ends = looped.or_else(|| self.spoken_line(time)).unwrap_or([time, time + 5.0]);
        let before = Before {
            // As it is, not as last seen: a key may have paused it just now.
            paused: read("pause").as_deref() == Some("yes"),
            time,
            moved: false,
            captions: read("sub-visibility").unwrap_or_else(|| "yes".into()),
        };
        let mut clip = Clip::new(ends, frame, film, before);
        clip.typed = (typed, over);
        clip.chosen = looped.is_some();
        clip.captions = self.chosen(Slot::Subtitles).is_some();
        self.ui.clip = Some(clip);
        self.set_prop("pause", "yes".into());
        // The lines under the pictures come when they are read.
        if let Some(source) = Source::of(&self.engine, Slot::Subtitles).filter(|s| self.nav.track.as_ref() != Some(s)) {
            let tx = self.previews.tx.clone();
            let wake = move || drop(tx.send(AppEvent::DialogueRead));
            self.dialogue = crate::dialogue::Load::start(source, Then::Clip, wake).ok();
        }
        Ok(())
    }

    /// From where to where the line goes that is spoken at `time`. mpv knows of
    /// a line only once its picture is there, and of pictures of lines alone.
    fn spoken_line(&self, time: f64) -> Option<[f64; 2]> {
        let delay = self.subtitle_delay();
        if self.has_read(Slot::Subtitles) {
            let said = self.nav.transcript.spoken(time - delay);
            let start = said.iter().map(|c| c.start).reduce(f64::min)?;
            let end = said.iter().map(|c| c.end).reduce(f64::max)?;
            return Some([start + delay, end + delay]);
        }
        let number = |name: &str| self.engine.property(name)?.parse::<f64>().ok();
        let line = [number("sub-start")?, number("sub-end")?];
        (line[0]..line[1]).contains(&time).then_some(line)
    }

    /// The lines have been read: a clip nobody has touched takes the one that
    /// is spoken.
    pub(super) fn clip_reads(&mut self) {
        let Some(time) = self.ui.clip.as_ref().filter(|c| !c.chosen).map(|c| c.before.time) else {
            return;
        };
        let line = self.spoken_line(time);
        if let (Some(clip), Some(line)) = (&mut self.ui.clip, line) {
            clip.set(line);
        }
    }

    /// How long the film is, if a part of it can be cut out.
    pub(super) fn can_clip(&self) -> Result<f64, String> {
        if !self.media.ready() {
            return Err("waiting for media".into());
        }
        if self.media.width.is_none() {
            return Err("no picture to clip".into());
        }
        let film = self.media.duration.filter(|d| *d > 0.0 && self.media.can_seek());
        let film = film.ok_or("this stream cannot be clipped")?;
        if !ui::clip_fits(self.ui.size) {
            return Err("the window is too small for a clip".into());
        }
        Ok(film)
    }

    pub(super) fn close_clip(&mut self, io: &mut Io<'_>) {
        let Some(clip) = self.ui.clip.take() else { return };
        self.stop_clip_decoder();
        io.writer.remove(&CLIP_IDS);
        if self.dialogue.as_ref().is_some_and(|job| matches!(job.then, Then::Clip)) {
            self.dialogue = None;
        }
        if clip.before.moved {
            let point = |time: Option<f64>| time.map_or("no".into(), |t| t.to_string());
            let points = self.nav.loop_end.and(self.nav.loop_start);
            self.set_prop("ab-loop-a", point(points));
            self.set_prop("ab-loop-b", point(self.nav.loop_end));
            self.set_prop("sub-visibility", clip.before.captions);
            self.move_to(clip.before.time, Motion::Automatic, None);
        }
        let paused = if clip.before.paused { "yes" } else { "no" };
        self.set_prop("pause", paused.into());
    }

    fn stop_clip_decoder(&mut self) {
        self.previews
            .leaving
            .extend(self.previews.fine.take().map(Thumbnailer::stop));
    }

    /// Play the clip in the place of its chosen end, or stop.
    fn play_clip(&mut self, play: bool) {
        let Some(clip) = self.ui.clip.as_mut().filter(|c| c.playing != play) else {
            return;
        };
        clip.playing = play;
        if !play {
            return self.set_prop("pause", "yes".into());
        }
        clip.before.moved = true;
        let ([start, end], captions) = (clip.ends, clip.captions);
        self.set_prop("sub-visibility", if captions { "yes" } else { "no" }.into());
        self.set_prop("ab-loop-a", start.to_string());
        self.set_prop("ab-loop-b", end.to_string());
        self.move_to(start, Motion::Automatic, None);
        self.set_prop("pause", "no".into());
    }

    /// Change the clip. One that plays stops for it.
    fn cut(&mut self, change: impl FnOnce(&mut Clip)) {
        self.play_clip(false);
        if let Some(clip) = &mut self.ui.clip {
            clip.chosen = true;
            change(clip);
        }
    }

    pub(super) fn clip_key(&mut self, k: KeyEvent, io: &mut Io<'_>) {
        let Some(name) = key_name(&k) else { return };
        let Some((frame, playing)) = self.ui.clip.as_ref().map(|c| (c.frame, c.playing)) else {
            return;
        };
        self.ui.message = None;
        match name.as_str() {
            "h" | "left" => self.cut(|c| c.shift(-frame)),
            "l" | "right" => self.cut(|c| c.shift(frame)),
            "H" | "shift-left" => self.cut(|c| c.shift(-1.0)),
            "L" | "shift-right" => self.cut(|c| c.shift(1.0)),
            "tab" | "shift-tab" | "backtab" | "j" | "k" | "up" | "down" => self.cut(|c| c.end = 1 - c.end),
            "space" => self.play_clip(!playing),
            "s" if self.chosen(Slot::Subtitles).is_none() => self.say(Tone::Info, "No subtitles selected"),
            "s" => self.cut(|c| c.captions = !c.captions),
            "enter" => {
                if let Err(e) = self.save_clip(io) {
                    self.say(Tone::Error, format!("Not saved: {e}"));
                }
            }
            "esc" => self.close_clip(io),
            _ if self.settings.keys.get(&name) == Some(ActionId::Quit) => self.quit(),
            _ => {}
        }
    }

    pub(super) fn clip_mouse(&mut self, m: MouseEvent) -> bool {
        let place = self.ui.layout.clip.clone();
        let (Some(place), Some(clip)) = (place, &self.ui.clip) else {
            return false;
        };
        let at = |column: u16| {
            let column = f64::from(column.saturating_sub(place.line.x).min(place.line.width));
            clip.window.start + column / f64::from(place.line.width) * clip.window.span(place.fits())
        };
        let (time, held, end) = (at(m.column), clip.held, clip.end);
        match m.kind {
            MouseEventKind::Down(MouseButton::Left) => match self.ui.layout.hit(m.column, m.row) {
                Some(Hit::ClipEnd(end)) => self.cut(|c| c.end = end),
                Some(Hit::ClipStrip) => self.cut(|c| {
                    let near = (time - c.ends[0]).abs() > (time - c.ends[1]).abs();
                    c.held = true;
                    c.put(near.into(), time);
                }),
                _ => return false,
            },
            MouseEventKind::Drag(MouseButton::Left) if held => self.cut(|c| c.put(end, time)),
            MouseEventKind::Up(MouseButton::Left) => self.cut(|c| c.held = false),
            _ => return false,
        }
        true
    }

    /// Where the clip goes.
    pub fn clip_file(&self) -> Result<PathBuf, String> {
        let clip = self.ui.clip.as_ref().ok_or("no clip")?;
        let (typed, over) = &clip.typed;
        self.new_file(Kind::Clip, typed, &clip.ends, *over)
    }

    fn save_clip(&mut self, io: &mut Io<'_>) -> Result<(), String> {
        let file = self.clip_file()?;
        let Some(clip) = &self.ui.clip else { return Ok(()) };
        let read = |name: &str| self.engine.property(name);
        let index = read("playlist-playing-pos").unwrap_or_default();
        let source = self.media.path.clone();
        if source == "-" || source.starts_with("fd://") {
            return Err("standard input plays only once".into());
        }
        // The new core knows no list the film came out of.
        let mut rules = self.rules.clone();
        if self.rules.origin(&self.engine, &index, &source) == Origin::Listed {
            rules.listed.insert(source.clone());
        }
        let mut now: Vec<(&str, String)> = player_options(&self.settings)
            .into_iter()
            .filter(|(name, _)| name.starts_with("sub-") || name.starts_with("secondary-"))
            .filter_map(|(name, value)| Some((name, value?)))
            .collect();
        for name in ["sub-delay", "secondary-sub-delay", "audio-delay"] {
            now.extend(read(name).map(|value| (name, value)));
        }
        for name in ["aid", "sid", "secondary-sid"] {
            let shown = clip.captions || name == "aid";
            let id = read(name).filter(|id| shown && id.parse::<i64>().is_ok());
            now.push((name, id.unwrap_or_else(|| "no".into())));
        }
        let job = Job {
            source,
            ends: clip.ends,
            frame: clip.frame,
            options: self.previews.options.clone(),
            headers: self.ctx.headers.clone(),
            rules,
            now,
            deep: read("video-params/gamma").is_some_and(|g| g == "pq" || g == "hlg"),
        };
        let over = clip.typed.1;
        let name = crate::save::shown(&file, self.path_room());
        let (tx, news) = (self.previews.tx.clone(), self.previews.tx.clone());
        let make = move |part: &std::path::Path, order: &crate::save::Order| {
            crate::clip::write(job, part, order, || drop(news.send(AppEvent::Saved)))
        };
        let saving = Saving::clip(file, name, over, make, move || drop(tx.send(AppEvent::Saved)));
        self.saving.push(saving.map_err(|e| e.to_string())?);
        self.close_clip(io);
        self.say_saving();
        Ok(())
    }

    /// Bring the pictures in line with the clip and with their places. Returns
    /// whether the strip shows another part of the film, which moves the rest.
    pub(super) fn settle_clip(&mut self, io: &mut Io<'_>) -> bool {
        let place = self.ui.layout.clip.clone();
        let (Some(place), Some(clip)) = (place, &mut self.ui.clip) else {
            return false;
        };
        let (film, fits, small) = (clip.film, place.fits(), place.small);
        let known = clip.pictures.strip_asked.map(|(_, size)| size);
        let from = if known == Some(small) {
            clip.window
        } else {
            Window::default()
        };
        // An end in the hand would run from a strip that moves under it.
        let window = if clip.held && known == Some(small) {
            clip.window
        } else {
            from.around(clip.ends, film, fits)
        };
        let moved = window != clip.window;
        clip.window = window;
        let mut small_ones = Vec::new();
        if clip.pictures.strip_asked != Some((window, small)) {
            let before = clip.pictures.strip_asked.replace((window, small));
            if before.is_none_or(|(w, size)| w.step != window.step || size != small) {
                clip.pictures.strip.clear();
            }
            let ask = |(_, time)| Ask {
                time,
                size: small,
                exact: true,
                what: What::Strip,
            };
            let moments = window.moments(fits, film);
            small_ones.extend(moments.filter(|(i, _)| !clip.pictures.strip.contains_key(i)).map(ask));
        }
        let size = (place.ends[0].2, place.ends[0].3);
        let mut large = Vec::new();
        for end in [1 - clip.end, clip.end] {
            let wanted = (clip.moment(end), size);
            if clip.pictures.asked[end] != Some(wanted) {
                clip.pictures.asked[end] = Some(wanted);
                large.push(Ask {
                    time: wanted.0,
                    size,
                    exact: true,
                    what: What::End(end),
                });
            }
        }
        if !small_ones.is_empty()
            && let Some(worker) = self.preview_worker()
        {
            worker.look(small_ones);
        }
        if !large.is_empty() {
            if self.previews.fine.is_none() {
                self.previews.fine = self.decoder(true);
            }
            if let Some(worker) = &self.previews.fine {
                large.into_iter().for_each(|ask| worker.look(vec![ask]));
            }
        }
        self.draw_clip(&place, io);
        moved
    }

    /// The terminal may have lost its pictures.
    pub(super) fn redraw_clip(&mut self) {
        if let Some(clip) = &mut self.ui.clip {
            clip.pictures.drawn = Default::default();
        }
    }

    fn draw_clip(&mut self, place: &ui::ClipPlace, io: &mut Io<'_>) {
        let paper = self.palette().panel;
        let (size, shared) = (self.ui.size, self.ui.screen.transport == kitty::Transport::SharedMemory);
        let Some(clip) = &mut self.ui.clip else { return };
        let still = |id: u32, at: (u32, u32, u32, u32), pixels: Vec<u8>| Frame {
            width: at.2,
            height: at.3,
            pixels: hand_over(pixels, shared),
            place: ui::pixel_place(size, at.0, at.1),
            stretch: None,
            // The film plays over an end.
            z: render::VIDEO_Z - 1,
            image_id: id,
            transient: false,
        };
        for end in 0..2 {
            let at = place.ends[end];
            let drawn = Drawn {
                at,
                news: clip.pictures.news[end],
                ends: [0.0; 2],
                window: Window::default(),
            };
            let Some(pixels) = &clip.pictures.ends[end] else {
                continue;
            };
            if clip.pictures.drawn[end] != Some(drawn) && pixels.len() == at.2 as usize * at.3 as usize * 4 {
                clip.pictures.drawn[end] = Some(drawn);
                io.writer.frames().put(still(CLIP_IDS[end], at, pixels.clone()));
            }
        }
        let drawn = Drawn {
            at: place.strip,
            news: clip.pictures.news[2],
            ends: clip.ends,
            window: clip.window,
        };
        if place.strip.3 > 0 && clip.pictures.drawn[2] != Some(drawn) {
            clip.pictures.drawn[2] = Some(drawn);
            let pixels = crate::clip::strip(clip, (place.strip.2, place.strip.3), place.small, paper);
            io.writer.frames().put(still(CLIP_IDS[2], place.strip, pixels));
        }
    }

    /// A picture for the clip came in.
    pub(super) fn clip_picture(&mut self, t: Thumb) -> bool {
        let Some(clip) = &mut self.ui.clip else { return false };
        let pictures = &mut clip.pictures;
        match t.ask.what {
            What::End(end) => {
                pictures.ends[end] = Some(t.pixels);
                pictures.news[end] += 1;
            }
            What::Strip if pictures.strip_asked.is_some_and(|(_, small)| small == t.ask.size) => {
                pictures.strip.insert(clip.window.number(t.ask.time), t.pixels);
                pictures.news[2] += 1;
            }
            _ => return false,
        }
        true
    }

    /// What is on its way to a file, and how far it is.
    fn saving_text(&self) -> String {
        let names = self.saving.iter().map(|saving| match saving.percent() {
            Some(percent) => format!("{percent}%  {}", saving.file_name()),
            None => saving.file_name().into(),
        });
        let names = names.collect::<Vec<_>>().join(", ");
        let leave = if self.leaving { "; q leaves without it" } else { "" };
        format!("Saving {names}{leave}")
    }

    pub(super) fn say_saving(&mut self) {
        let text = self.saving_text();
        self.say_on(text.clone());
        self.saving_said = Some(text);
    }

    /// Bring the message up to date, unless another took its place.
    pub(super) fn follow_saving(&mut self) -> bool {
        let Some(said) = self.saving_said.as_ref().filter(|_| !self.saving.is_empty()) else {
            return false;
        };
        let Some(message) = self.ui.message.as_mut().filter(|m| m.text == *said) else {
            return false;
        };
        let text = message.text.clone();
        let now = self.saving_text();
        if text == now {
            return false;
        }
        if let Some(message) = &mut self.ui.message {
            message.text = now.clone();
        }
        self.saving_said = Some(now);
        true
    }
}

/// Pixels the way the terminal takes them best.
fn hand_over(pixels: Vec<u8>, shared: bool) -> FramePixels {
    if shared && let Ok(mut frame) = SharedFrame::create(pixels.len()) {
        frame.bytes().copy_from_slice(&pixels);
        return FramePixels::Shared(frame);
    }
    FramePixels::Bytes(pixels)
}
