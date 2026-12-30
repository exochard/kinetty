//! The view a clip is cut in: its two ends, the film while it is open, and the
//! way to the file.

use std::path::PathBuf;

use crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};

use super::keys::key_name;
use super::run::player_options;
use super::{App, AppEvent, Io, Tone};
use crate::actions::ActionId;
use crate::clip::{Before, Clip, Drawn, Job, Window};
use crate::dialogue::{Source, Then};
use crate::engine::Slot;
use crate::kitty::{self, Frame, FramePixels, SharedFrame};
use crate::render::{self, CLIP_IDS};
use crate::save::{Kind, Saving};
use crate::thumbs::{Ask, Thumb, Thumbnailer, What};
use crate::timeline::Motion;
use crate::ui::{self, Hit};

/// What shows captions, and those at the top.
const CAPTIONS: [&str; 2] = ["sub-visibility", "secondary-sub-visibility"];

impl App {
    /// Cut the loop that is set, the line that is spoken, or a few seconds
    /// from here.
    pub(super) fn open_clip(&mut self, typed: String, over: bool, io: &mut Io<'_>) -> Result<(), String> {
        if let Some(clip) = &mut self.ui.clip {
            clip.typed = (typed, over);
            return Ok(());
        }
        let film = self.can_clip()?;
        let at = self.ui.precision.map(|precision| precision.cursor);
        self.close_precision(io);
        self.ui.menus.clear();
        self.ui.prompt = None;
        self.ui.scrub = None;
        self.ui.message = None;
        self.dialogue = None;
        let read = |name: &str| self.engine.property(name);
        let here = self.shown_time().unwrap_or_default();
        let time = at.unwrap_or(here);
        let frame = self.media.frame.unwrap_or(0.04);
        let looped = match (self.nav.loop_start, self.nav.loop_end) {
            (Some(a), Some(b)) => Some([a, b]),
            (Some(a), None) if a < time => Some([a, time]),
            _ => None,
        };
        let ends = looped.or_else(|| self.spoken_line(time)).unwrap_or([time, time + 5.0]);
        let before = Before {
            paused: self.paused(),
            time: here,
            at: time,
            moved: false,
            captions: CAPTIONS.map(|name| read(name).unwrap_or_else(|| "yes".into())),
        };
        let mut clip = Clip::new(ends, frame, film, before);
        clip.typed = (typed, over);
        clip.chosen = looped.is_some();
        clip.captions = self.clip_slot().is_some();
        self.ui.clip = Some(clip);
        self.set_prop("pause", "yes".into());
        // The lines under the pictures come when they are read.
        if let Some(slot) = self.clip_slot()
            && let Some(source) = Source::of(&self.engine, slot)
            && self.nav.track.as_ref() != Some(&source)
        {
            let tx = self.previews.tx.clone();
            let wake = move || drop(tx.send(AppEvent::DialogueRead));
            self.dialogue = crate::dialogue::Load::start(source, Then::Clip(slot), wake).ok();
        }
        Ok(())
    }

    /// Where the captions of a clip come from: the usual place, or the one at
    /// the top when only that is in use.
    pub fn clip_slot(&self) -> Option<Slot> {
        [Slot::Subtitles, Slot::Second]
            .into_iter()
            .find(|slot| self.chosen(*slot).is_some())
    }

    /// Whether the lines at hand are those of the captions in the clip.
    pub fn clip_has_lines(&self) -> bool {
        self.clip_slot().is_some_and(|slot| self.has_read(slot))
    }

    /// From where to where the line goes that is spoken at `time`. mpv knows of
    /// a line only once its picture is there, and of pictures of lines alone.
    fn spoken_line(&self, time: f64) -> Option<[f64; 2]> {
        let delay = self.subtitle_delay();
        if self.clip_has_lines() {
            let said = self.nav.transcript.spoken(time - delay);
            let start = said.iter().map(|c| c.start).reduce(f64::min)?;
            let end = said.iter().map(|c| c.end).reduce(f64::max)?;
            return Some([start + delay, end + delay]);
        }
        let number = |name: &str| self.engine.property(name)?.parse::<f64>().ok();
        let [start, end] = match self.clip_slot()? {
            Slot::Second => ["secondary-sub-start", "secondary-sub-end"],
            _ => ["sub-start", "sub-end"],
        };
        let line = [number(start)?, number(end)?];
        (line[0]..line[1]).contains(&time).then_some(line)
    }

    /// The lines have been read: a clip nobody has touched takes the one that
    /// is spoken.
    pub(super) fn clip_reads(&mut self) {
        let Some(time) = self.ui.clip.as_ref().filter(|c| !c.chosen).map(|c| c.before.at) else {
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
        if self.media.path == "-" || self.media.path.starts_with("fd://") {
            return Err("standard input plays only once".into());
        }
        let still =
            |what: &str| self.engine.property(&format!("current-tracks/video/{what}")).as_deref() == Some("yes");
        if self.media.width.is_none() || still("albumart") || still("image") {
            return Err("no film to clip".into());
        }
        let film = self.media.duration.filter(|d| *d > 0.0 && self.media.can_seek());
        let film = film.ok_or("this stream cannot be clipped")?;
        if !ui::clip_fits(self.ui.size) {
            return Err("the window is too small for a clip".into());
        }
        Ok(film)
    }

    pub(super) fn close_clip(&mut self, io: &mut Io<'_>) {
        let before = self.ui.clip.as_ref().map(|clip| (clip.before.moved, clip.before.time));
        self.drop_clip(io);
        if let Some((true, time)) = before {
            let point = |time: Option<f64>| time.map_or("no".into(), |t| t.to_string());
            let points = self.nav.loop_end.and(self.nav.loop_start);
            self.set_prop("ab-loop-a", point(points));
            self.set_prop("ab-loop-b", point(self.nav.loop_end));
            self.move_to(time, Motion::Automatic, None);
        }
    }

    /// Leave the view when the film has ended under it.
    pub(super) fn drop_clip(&mut self, io: &mut Io<'_>) {
        let Some(clip) = self.ui.clip.take() else { return };
        self.stop_clip_decoder();
        io.writer.remove(&CLIP_IDS);
        if self
            .dialogue
            .as_ref()
            .is_some_and(|job| matches!(job.then, Then::Clip(_)))
        {
            self.dialogue = None;
        }
        if clip.before.moved {
            for (name, value) in CAPTIONS.into_iter().zip(clip.before.captions) {
                self.set_prop(name, value);
            }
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
        // The lines may still be on their way. What plays stays what it is.
        clip.chosen = true;
        let ([start, end], captions) = (clip.ends, clip.captions);
        for name in CAPTIONS {
            self.set_prop(name, if captions { "yes" } else { "no" }.into());
        }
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
            "tab" | "shift-backtab" | "j" | "k" | "up" | "down" => self.cut(|c| c.end = 1 - c.end),
            "space" => self.play_clip(!playing),
            "s" if self.clip_slot().is_none() => self.say(Tone::Info, "No subtitles selected"),
            "s" => self.cut(|c| c.captions = !c.captions),
            "enter" | "!" => {
                let over = self.ui.clip.as_ref().is_some_and(|clip| clip.typed.1);
                if let Some(clip) = self.ui.clip.as_mut().filter(|_| name == "!") {
                    clip.typed.1 = true;
                }
                if let Err(e) = self.save_clip(io) {
                    // Only that once.
                    if let Some(clip) = &mut self.ui.clip {
                        clip.typed.1 = over;
                    }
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
            let last = place.line.width.saturating_sub(1);
            let column = column.saturating_sub(place.line.x).min(last);
            let span = clip.window.span(place.fits());
            clip.window.start + crate::timeline::time_at(column.into(), place.line.width.into(), span)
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
            MouseEventKind::Up(MouseButton::Left) if held => self.cut(|c| c.held = false),
            _ => return false,
        }
        true
    }

    /// Where the clip would go, for the view.
    pub fn clip_file(&self) -> Option<PathBuf> {
        let clip = self.ui.clip.as_ref()?;
        let (typed, over) = &clip.typed;
        self.likely_file(Kind::Clip, typed, &clip.ends, *over).ok()
    }

    /// The file a track is in, when the film does not hold it, and which one of
    /// that file's it is.
    fn track_file(&self, slot: Slot, id: &str) -> Option<[String; 2]> {
        let read = |i: usize, key: &str| self.engine.property(&format!("track-list/{i}/{key}"));
        let kind = if slot == Slot::Audio { "audio" } else { "sub" };
        let count = self.engine.property("track-list/count")?.parse::<usize>().ok()?;
        let is_it = |i: &usize| read(*i, "type").as_deref() == Some(kind) && read(*i, "id").as_deref() == Some(id);
        let i = (0..count).find(is_it)?;
        let file = read(i, "external-filename").filter(|file| !file.is_empty())?;
        Some([file, read(i, "ff-index").unwrap_or_default()])
    }

    fn save_clip(&mut self, io: &mut Io<'_>) -> Result<(), String> {
        let Some(clip) = &self.ui.clip else { return Ok(()) };
        let file = self.new_file(Kind::Clip, &clip.typed.0, &clip.ends, clip.typed.1);
        // Here a key does what the command says.
        let file = file.map_err(|e| e.replace(Kind::Clip.over(), "!"))?;
        let read = |name: &str| self.engine.property(name);
        let source = self.media.path.clone();
        let rules = self.rules.again(&self.engine, &source).ok_or("waiting for media")?;
        let mut now: Vec<(&str, String)> = player_options(&self.settings)
            .into_iter()
            .filter(|(name, _)| name.starts_with("sub-") || name.starts_with("secondary-"))
            .filter(|(name, _)| !self.ctx.options.iter().any(|(given, _)| given == name))
            .map(|(name, value)| (name, self.option_or_default(name, value)))
            .collect();
        for name in ["sub-delay", "secondary-sub-delay"] {
            let asked = self.asked("sub-delay").map(|v| format!("{v:.3}"));
            now.extend(asked.or_else(|| read(name)).map(|value| (name, value)));
        }
        let mut files = Vec::new();
        for slot in [Slot::Audio, Slot::Subtitles, Slot::Second] {
            let name = slot.property();
            let shown = clip.captions || slot == Slot::Audio;
            // What a key has just asked for, mpv may not have taken yet.
            let id = match self.asked(name) {
                Some(id) => Some((id as i64).to_string()).filter(|id| id != "0"),
                None => read(name).filter(|id| id.parse::<i64>().is_ok()),
            };
            let id = id.filter(|_| shown);
            // What yt-dlp names has another address each time.
            let page = rules.again.as_ref().is_some_and(|again| again.page);
            if let Some(file) = id.as_ref().filter(|_| !page).and_then(|id| self.track_file(slot, id)) {
                files.push((name, file));
            }
            now.push((name, id.unwrap_or_else(|| "no".into())));
        }
        let number = |name: &str| read(name)?.parse::<u32>().ok();
        let colour = |name: &str| read(&format!("video-params/{name}")).unwrap_or_default();
        let job = Job {
            source,
            ends: clip.ends,
            frame: clip.frame,
            options: self.previews.options.clone(),
            headers: self.ctx.headers.clone(),
            rules,
            now,
            files,
            delay: read("audio-delay").and_then(|d| d.parse().ok()).unwrap_or(0.0),
            sound: (
                number("audio-params/channel-count").unwrap_or(2),
                number("audio-params/samplerate").unwrap_or(48_000),
            ),
            colours: [colour("primaries"), colour("gamma")],
            early: crate::clip::early(&read("file-format").unwrap_or_default()),
        };
        let over = clip.typed.1;
        let name = crate::save::shown(&file, self.path_room(), self.ascii());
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
        let page = |app: &App| {
            let again = app
                .rules
                .again(&app.engine, &app.media.path)
                .and_then(|rules| rules.again);
            again.is_some_and(|again| again.page)
        };
        let place = match (place, &mut self.ui.clip) {
            (Some(place), Some(_)) => place,
            (None, Some(clip)) => {
                // The window has become too small for it.
                if std::mem::take(&mut clip.pictures.there) {
                    clip.pictures.drawn = Default::default();
                    io.writer.remove(&CLIP_IDS);
                }
                return false;
            }
            _ => return false,
        };
        let Some(clip) = &mut self.ui.clip else { return false };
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
            let ask = |(i, time)| Ask {
                time,
                size: small,
                exact: true,
                what: What::Strip(i),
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
        // Finding a page takes seconds, so one decoder does it for both.
        let page = !small_ones.is_empty() && page(self);
        // Before the other decoder starts: a new one here ends both.
        let mut strip = small_ones.is_empty();
        if !strip
            && !page
            && let Some(worker) = self.preview_worker()
        {
            worker.look(std::mem::take(&mut small_ones));
            strip = true;
        }
        if self.previews.fine.as_ref().is_none_or(Thumbnailer::ended) && (page || !large.is_empty()) {
            self.previews.fine = self.decoder(true);
        }
        let fine = self.previews.fine.as_ref();
        if let Some(worker) = fine.filter(|_| page) {
            worker.look(small_ones);
            strip = true;
        }
        let ends = fine.is_some() || large.is_empty();
        if let Some(worker) = fine {
            large.into_iter().for_each(|ask| worker.look(vec![ask]));
        }
        // What nobody took is asked for again.
        if let Some(clip) = &mut self.ui.clip {
            clip.pictures.strip_asked.take_if(|_| !strip);
            if !ends {
                clip.pictures.asked = Default::default();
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
            png: None,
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
                clip.pictures.there = true;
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
            clip.pictures.there = true;
            let pixels = crate::clip::strip(clip, (place.strip.2, place.strip.3), place.small, paper);
            io.writer.frames().put(still(CLIP_IDS[2], place.strip, pixels));
        }
    }

    /// A picture for the clip came in.
    pub(super) fn clip_picture(&mut self, t: Thumb) -> bool {
        let Some(clip) = &mut self.ui.clip else { return false };
        let pictures = &mut clip.pictures;
        match t.ask.what {
            What::End(end) => return pictures.take(end, t.ask.time, t.ask.size, t.pixels),
            What::Strip(i)
                if pictures.strip_asked.is_some_and(|(_, small)| small == t.ask.size)
                    && clip.window.has(i, t.ask.time, clip.film) =>
            {
                pictures.strip.insert(i, t.pixels);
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
        let leave = match self.leaving {
            None => "",
            Some(_) if self.can_stay() => "; q leaves without it, Esc stays",
            Some(_) => "; q leaves without it",
        };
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
