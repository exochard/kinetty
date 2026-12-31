//! What mpv reports about the film, and what it is told in return.

use std::time::Instant;

use super::dialogue::UNREAD;
use super::{App, Io, MenuKind, Tone};
use crate::engine::{EngineEvent, Prop, Slot, lasting};
use crate::mpv::EndReason;
use crate::opening::{self, Origin};
use crate::playlist::{self, Item};
use crate::session::EndKind;
use crate::text::media_name;
use crate::timeline::PendingSeek;
use crate::watch::{Film, Left};

/// How far from its end an item stops that lost its stream. Many end a little
/// before the length they give.
const EARLY: f64 = 10.0;

impl App {
    /// Take mpv off a renderer that is about to go.
    pub(super) fn leave_renderer(&mut self) {
        // With another output mpv seeks to where the film is. In a live
        // stream it cannot, and the sound would wait with the picture for the
        // next key frame. Sound that is running carries the item without it.
        if !self.can_go_back() && self.engine.property("audio-pts").is_some() {
            let track = self.engine.property("current-tracks/video/id");
            self.aside = track.map(|track| (track, playlist::playing(&self.engine)));
        }
        if self.aside.is_some() {
            self.set_now("file-local-options/vid", "no");
        }
        // mpv drops the picture of an item that loses its renderer, and with
        // it a film without sound. This output needs none.
        self.set_now("vo", "null");
    }

    /// Whether mpv can seek to where the film is: in the file, or in what it
    /// keeps of a stream. Whoever takes the picture away loses the latter.
    fn can_go_back(&self) -> bool {
        if self.engine.property("seekable").as_deref() == Some("yes") {
            return true;
        }
        let read = |name| serde_json::from_str::<serde_json::Value>(&self.engine.property(name)?).ok();
        let now = read("time-pos").and_then(|t| t.as_f64());
        let kept = read("demuxer-cache-state");
        let Some((now, kept)) = now.zip(kept) else {
            return false;
        };
        let ranges = kept["seekable-ranges"].as_array();
        let holds = |r: &serde_json::Value| {
            let edge = |name: &str| r[name].as_f64();
            // It plays on until both changes are made.
            edge("start") <= Some(now) && edge("end") >= Some(now + 1.0)
        };
        ranges.is_some_and(|ranges| ranges.iter().any(holds))
    }

    /// Bring the picture to the renderer that took over.
    pub(super) fn show_in_software(&mut self) {
        // The next item may have come since, with a track of its own.
        let open = playlist::playing(&self.engine);
        let aside = self.aside.take().filter(|(_, item)| *item == open);
        let aside = aside.map(|(track, _)| track);
        crate::engine::turn_for_software(&self.engine, aside.as_deref());
        self.set_now("vo", "libmpv");
        if let Some(track) = aside {
            self.set_now("file-local-options/vid", &track);
        }
    }

    /// Set a property and wait until mpv has it.
    fn set_now(&self, name: &str, value: &str) {
        match self.engine.command(&["set", name, value]) {
            Ok(()) => crate::text::trace(&format!("set {name} {value}")),
            Err(e) => crate::text::trace(&format!("cannot set {name}: {e}")),
        }
    }

    pub(super) fn send_progress(&mut self) {
        if let Some(pos) = self.place() {
            let ev = serde_json::json!({
                "event": "progress",
                "position": pos,
                "duration": self.media.duration,
                "paused": self.media.paused,
                "sub_delay": self.subtitle_delay(),
            });
            self.ctx.events.send(&ev);
        }
    }

    pub(super) fn on_engine(&mut self, e: EngineEvent, io: &mut Io<'_>) -> bool {
        match e {
            EngineEvent::Prop(p) => {
                let relayout = matches!(p, Prop::Width(_) | Prop::Height(_) | Prop::Turned(_));
                let m = &mut self.media;
                match p {
                    // It only waits for its first picture.
                    Prop::Pause(_) if self.held.is_some() => return false,
                    Prop::Pause(v) => {
                        let changed = m.paused != v;
                        m.paused = v;
                        if changed {
                            self.send_progress();
                        }
                    }
                    Prop::Time(v) => {
                        v.inspect(|t| self.nav.plays(*t));
                        if v == m.time {
                            return false;
                        }
                        let old = m.time.map(|t| t.floor());
                        m.time = v;
                        // Redraw when the visible second changes. A clip that
                        // plays shows thousandths.
                        let fine = self.ui.clip.as_ref().is_some_and(|clip| clip.playing);
                        if old == v.map(|t| t.floor()) && self.ui.prompt.is_none() && !fine {
                            return false;
                        }
                    }
                    Prop::Duration(v) => m.duration = v,
                    Prop::Seeking(v) => m.seeking = v.then(|| m.seeking.unwrap_or_else(Instant::now)),
                    Prop::Buffering(v) => m.buffering = v,
                    Prop::Seekable(v) => m.seekable = v,
                    Prop::Volume(v) => m.volume = v,
                    Prop::Mute(v) => m.mute = v,
                    Prop::Speed(v) => m.speed = v,
                    Prop::SubDelay(v) => m.sub_delay = v,
                    Prop::SubsShown(v) => m.subs_hidden = !v,
                    Prop::AudioDelay(_) => {}
                    Prop::Chapter(v) => m.chapter = v,
                    Prop::Chapters(v) => m.chapters = v,
                    Prop::Tracks(v) => m.tracks = v,
                    Prop::Title(v) => m.title = v,
                    Prop::Cached(v) => m.cached = v,
                    Prop::Width(v) => m.width = v,
                    Prop::Height(v) => m.height = v,
                    Prop::Turned(v) => m.turned = v,
                    Prop::Idle(v) => {
                        m.idle = v;
                        // Idle after something played: the playlist is done.
                        if v && m.loaded {
                            self.end.get_or_insert((EndKind::Eof, None));
                        }
                    }
                    Prop::PlaylistPos(v) => m.playlist_pos = v,
                    Prop::PlaylistCount(v) => m.playlist_count = v,
                    Prop::Path(v) => {
                        if m.path != v {
                            self.previews.close();
                        }
                        m.path = v;
                        self.ui.thumb_asked = None;
                    }
                }
                if relayout {
                    self.refresh_layout(io);
                    // Width, height and turn arrive one by one, and a film may
                    // change its shape while a preview of it is on the screen.
                    if let Some((time, _)) = self.ui.thumb_asked {
                        self.ask_preview(time);
                    }
                }
                true
            }
            // Opening at the saved position, where a seek after loading would show
            // the beginning first and let an early key act on the wrong time.
            EngineEvent::Opening(hook, unopened) => {
                let fixed = self.ctx.start.is_some() || self.settings.engine.options.contains_key("start");
                let saved = || {
                    let store = self.ctx.store.as_ref().filter(|_| !fixed)?;
                    store.position(&self.engine.property("path")?)
                };
                if let Some(at) = saved() {
                    crate::text::trace(&format!("resume at {at:.3}"));
                    let _ = self
                        .engine
                        .command(&["set", "file-local-options/start", &format!("{at:.3}")]);
                }
                self.media.early = crate::engine::early(&self.engine);
                if self.media.early > 0.0 {
                    let read = |name: &str| self.engine.property(name);
                    let own = read("hr-seek-demuxer-offset").and_then(|own| own.parse::<f64>().ok());
                    let early = own.filter(|own| *own > 0.0).unwrap_or(self.media.early).to_string();
                    let set = |name: &str, value: &str| {
                        let name = format!("file-local-options/{name}");
                        drop(self.engine.command(&["set", &name, value]));
                    };
                    set("hr-seek-demuxer-offset", &early);
                    if read("hr-seek").as_deref() == Some("no") {
                        set("hr-seek", "default");
                    }
                }
                if !self.on_gpu {
                    crate::engine::turn_for_software(&self.engine, None);
                }
                self.engine.continue_hook(hook);
                for name in unopened {
                    self.captions_failed(name);
                }
                false
            }
            EngineEvent::Refused(name) => {
                self.refused = Some(format!("{name} is not a media file"));
                false
            }
            EngineEvent::Starting => {
                self.torn = None;
                self.aside = None;
                // Until mpv tells its own, the film has not the time of the one
                // before. At the end a caller still hears that.
                if self.end.is_none() {
                    self.media.time = None;
                }
                self.media.opening = Some(Instant::now());
                self.replaying = None;
                true
            }
            EngineEvent::FileLoaded => {
                crate::text::trace("file loaded");
                self.hold_only_a_film();
                self.media.opening = None;
                self.reset_for_item(io);
                let read = |name: &str| self.engine.property(name);
                // The cover beside a film is nothing to come back to.
                let still = read("current-tracks/video/image").is_some_and(|image| image == "yes")
                    && read("current-tracks/audio/id").is_none();
                if let Some(store) = self.ctx.store.as_mut().filter(|_| !still) {
                    let path = read("path").unwrap_or_default();
                    let index = read("playlist-playing-pos").unwrap_or_default();
                    let film = Film {
                        title: media_name(&read("media-title").unwrap_or_default(), &path),
                        duration: read("duration").and_then(|d| d.parse().ok()).filter(lasting),
                        typed: self.rules.origin(&self.engine, &index, &path) == Origin::Typed,
                        path,
                    };
                    match store.open(film) {
                        Ok(saved) => {
                            self.nav.marks = saved.marks;
                        }
                        Err(_) => self.say(Tone::Error, "Cannot read local history"),
                    }
                }
                self.media.loaded = true;
                if let Some(item) = playlist::playing(&self.engine) {
                    self.media.failed.remove(&item);
                }
                // Their change events are still on the way, and a key may not be.
                self.media.seekable = self.engine.property("seekable").as_deref() == Some("yes");
                self.media.frame = self
                    .engine
                    .property("container-fps")
                    .and_then(|v| v.parse::<f64>().ok())
                    .filter(|v| v.is_finite() && *v > 0.)
                    .map(f64::recip)
                    // Cover art plays at one frame a second or less.
                    .filter(|frame| *frame <= 0.25);
                // No event tells that the length of the film before is gone.
                let length = self.engine.property("duration").and_then(|d| d.parse().ok());
                self.media.duration = length.filter(lasting);
                // The film does not wait for a server that keeps them.
                let extras = self.rules.extras.clone();
                for c in extras.into_iter().filter(|c| opening::network(&c.path)) {
                    let args: Vec<&str> = c.add.iter().map(String::as_str).collect();
                    if let Some(id) = self.send_cmd(&args) {
                        self.captions_asked.push((id, c.name));
                    }
                }
                true
            }
            EngineEvent::Restarted => {
                self.media.landed(Instant::now());
                PendingSeek::restarted(&mut self.ui.pending_seek);
                let now = self.engine.property("time-pos").and_then(|t| t.parse().ok());
                if let Some(t) = now {
                    self.nav.lands(t);
                }
                // mpv stays in place when it knows of no line further back.
                if let Some((_, from)) = self.replaying.take() {
                    match now.filter(|t| *t < from - 0.1) {
                        Some(t) => self.play_again(t),
                        None => self.say(Tone::Info, UNREAD),
                    }
                }
                true
            }
            EngineEvent::EndFile(reason, item) => {
                let place = self.place();
                self.drop_clip(io);
                // To mpv a stream that breaks off has come to its end.
                let left = self.media.duration.zip(self.media.time).map(|(end, now)| end - now);
                let early = matches!(reason, EndReason::Eof) && left.is_some_and(|left| left > EARLY);
                let reason = match self.torn.take().filter(|_| early) {
                    Some(why) => EndReason::Error(why),
                    None => reason,
                };
                if let Some(store) = &mut self.ctx.store {
                    let left = match reason {
                        EndReason::Eof => Left::Seen,
                        _ => Left::At(place),
                    };
                    if store.finish(left, &self.nav.marks, &self.nav.changed).is_err() {
                        self.say(Tone::Error, "Cannot save local history");
                    }
                    self.media.time = None;
                }
                match reason {
                    EndReason::Error(e) | EndReason::NotOpened(e) => {
                        let refused = self.refused.take();
                        let why = refused.as_ref().map_or(e.as_str(), |_| "not a media file");
                        self.media.failed.insert(item, why.into());
                        // Among others the item needs its name: the next one is on the screen by now.
                        let items = playlist::read(&self.engine).unwrap_or_default();
                        let label = items.iter().find(|i| i.id == item).filter(|_| items.len() > 1);
                        let msg = match (refused, label) {
                            (Some(refused), _) => refused,
                            (_, Some(Item { label, .. })) => format!("{label} did not play: {e}"),
                            _ => format!("Playback failed: {e}"),
                        };
                        self.last_error = Some(msg.clone());
                        self.say(Tone::Error, msg.clone());
                        // The playlist has the reason.
                        if let (Some(m), Some(item)) = (&mut self.ui.message, label) {
                            m.short = Some(format!("{} did not play", item.label));
                        }
                        if self.ctx.is_session() || !self.has_next() {
                            self.end.get_or_insert((EndKind::Error, Some(msg)));
                        }
                    }
                    EndReason::Eof if self.ctx.is_session() => {
                        self.end.get_or_insert((EndKind::Eof, None));
                    }
                    EndReason::Eof | EndReason::Stop | EndReason::Quit | EndReason::Redirect => {}
                }
                true
            }
            EngineEvent::Reply { id, error } => {
                self.answered = self.answered.max(id);
                self.confirm(id, error.is_none());
                PendingSeek::reply(&mut self.ui.pending_seek, id, error.is_none());
                self.pausing.take_if(|(last, _)| *last == id);
                let skip = self
                    .auto_skip_seek
                    .take_if(|(want, _)| *want == id)
                    .map(|(_, kind)| kind);
                let asked = self.captions_asked.iter().position(|(want, _)| *want == id);
                let captions = asked.map(|i| self.captions_asked.swap_remove(i).1);
                match (error, skip) {
                    (Some(_), _) if captions.is_some() => {
                        self.captions_failed(captions.unwrap_or_default());
                    }
                    (Some(e), Some(kind)) => {
                        self.say(Tone::Error, format!("Could not skip {kind}: {e}"));
                    }
                    (Some(e), None) => {
                        self.say(Tone::Error, e);
                    }
                    (None, Some(kind)) => self.say(Tone::Info, format!("Skipped {kind}")),
                    (None, None) => return false,
                }
                true
            }
            EngineEvent::Log(line) => {
                // A live stream says so when its renderer changes, and goes on.
                let refused_seek = ["Cannot seek in this stream", "--force-seekable"];
                let failed = ["] error: ", "] fatal: "].iter().any(|level| line.contains(level));
                if failed && !refused_seek.iter().any(|s| line.contains(s)) {
                    self.last_error = Some(crate::text::safe(&line));
                }
                let broken = |from: &str| line.strip_prefix(from).filter(|_| opening::network(&self.media.path));
                if let Some(why) = broken("[curl] error: ").or_else(|| broken("[ffmpeg] error: ")) {
                    self.torn = Some(crate::text::safe(why));
                }
                false
            }
            // The player's own endings are set before mpv shuts down; one it was
            // not asked for is a failure, not a viewer's cancel.
            EngineEvent::Shutdown => {
                self.end
                    .get_or_insert((EndKind::Error, Some("the engine stopped".into())));
                true
            }
        }
    }

    /// Nothing that belongs to one film goes on to the next.
    fn reset_for_item(&mut self, io: &mut Io<'_>) {
        if self.dialogue.take().is_some() {
            self.ui.message = None;
        }
        // The line at the bottom narrows the list, and goes with it.
        if self.ui.searching && self.browsing() {
            self.ui.prompt = None;
        }
        self.ui.menus.retain(|m| m.kind != MenuKind::Dialogue);
        for menu in self.ui.menus.iter_mut().filter(|m| m.kind == MenuKind::Tracks) {
            (menu.cursor, menu.scroll) = (0, 0);
        }
        self.later = None;
        self.ui.kept_filter = None;
        self.ui.prompt_target = None;
        self.ui.choices = None;
        self.ui.before_paste = None;
        self.close_precision(io);
        self.drop_clip(io);
        self.nav = crate::navigation::Navigation {
            marks: self.ctx.marks.clone(),
            ..Default::default()
        };
        self.ui.pending_seek = None;
        self.ui.scrub = None;
        self.ui.earlier_delays.clear();
        // Tracks have other numbers now. What else was asked for goes on.
        self.ui
            .asked
            .retain(|name, _| !["aid", "sid", "secondary-sid"].contains(name));
        self.offered = None;
        self.replaying = None;
        self.auto_skip_seek = None;
        self.skipped.iter_mut().for_each(|s| *s = false);
        // A caller hears of all that went wrong with the one item it gave.
        self.last_error.take_if(|_| !self.ctx.is_session());
    }

    pub(super) fn async_cmd(&mut self, args: &[&str]) {
        let pauses = match args {
            ["set", "pause", to] => Some(*to == "yes"),
            ["cycle", "pause"] => Some(!self.paused()),
            _ => None,
        };
        if let (Some(held), Some(paused)) = (&mut self.held, pauses) {
            crate::text::trace(&args.join(" "));
            held.paused = paused;
            self.media.paused = paused;
            return;
        }
        let id = self.send_cmd(args);
        self.pausing = id.zip(pauses).or(self.pausing);
    }

    /// A stream goes on without the player, and sound has no picture to wait for.
    fn hold_only_a_film(&mut self) {
        let read = |name: &str| self.engine.property(name);
        let local = read("path").is_some_and(|path| path != "-" && !path.contains("://"));
        let film = read("vid").is_some_and(|id| id != "no") && read("seekable").as_deref() == Some("yes");
        match &mut self.held {
            Some(held) if local && film => held.loaded = Some(Instant::now()),
            _ => self.let_go(),
        }
    }

    /// The first picture is there, or there is nothing to wait for.
    pub(super) fn let_go(&mut self) {
        let Some(held) = &mut self.held else { return };
        if !held.paused {
            self.next_request += 1;
            if let Err(e) = self.engine.command_async(self.next_request, &["set", "pause", "no"]) {
                // `tick` comes back to it.
                crate::text::trace(&format!("not started yet: {}", e.message));
                held.loaded.get_or_insert_with(Instant::now);
                return;
            }
            self.pausing = Some((self.next_request, false));
        }
        self.held = None;
    }

    /// Whether the film stands still, or will once mpv has done what it was
    /// asked: a question to mpv overtakes the commands that wait.
    pub(super) fn paused(&self) -> bool {
        match (&self.held, self.pausing) {
            (Some(held), _) => held.paused,
            (None, Some((_, paused))) => paused,
            (None, None) => self.engine.property("pause").as_deref() == Some("yes"),
        }
    }

    fn captions_failed(&mut self, name: String) {
        if !self.ctx.unopened.contains(&name) {
            self.ctx.unopened.push(name);
        }
        if let Some(names) = self.unused() {
            self.say(Tone::Error, names);
        }
    }

    /// What the caller sent and the player does not use.
    pub(super) fn unused(&self) -> Option<String> {
        let list = |what: &str, names: &[String]| (!names.is_empty()).then(|| format!("{what}: {}", names.join(", ")));
        let lists = [
            list("Tracks not opened", &self.ctx.unopened),
            list("Left out from the caller", &self.ctx.ignored),
        ];
        let lists: Vec<String> = lists.into_iter().flatten().collect();
        (!lists.is_empty()).then(|| lists.join(". "))
    }

    /// Queue a command; its id, or `None` when mpv refused it at once.
    pub(super) fn send_cmd(&mut self, args: &[&str]) -> Option<u64> {
        self.next_request += 1;
        crate::text::trace(&args.join(" "));
        match self.engine.command_async(self.next_request, args) {
            Ok(()) => Some(self.next_request),
            Err(e) => {
                self.say(Tone::Error, e.to_string());
                None
            }
        }
    }

    pub(super) fn set_prop(&mut self, name: &str, value: String) {
        self.async_cmd(&["set", name, &value]);
    }

    pub(super) fn asked(&self, property: &str) -> Option<f64> {
        self.ui.asked.get(property).map(|(_, v)| *v)
    }

    pub(super) fn ask(&mut self, property: &'static str, v: f64, text: &str) -> bool {
        let sent = self.send_cmd(&["set", property, text]);
        if let Some(id) = sent {
            self.ui.asked.insert(property, (id, v));
        }
        sent.is_some()
    }

    /// mpv answered request `id`; its own change event may still be on the way.
    fn confirm(&mut self, id: u64, done: bool) {
        let Some((&property, &(_, v))) = self.ui.asked.iter().find(|(_, (request, _))| *request == id) else {
            return;
        };
        self.ui.asked.remove(property);
        if !done {
            return self.ask_again();
        }
        let slot = match property {
            "sub-delay" => return self.media.sub_delay = v,
            "volume" => return self.media.volume = v,
            "speed" => return self.media.speed = v,
            "sub-visibility" => return self.media.subs_hidden = v == 0.0,
            "secondary-sub-visibility" => return,
            "aid" => Slot::Audio,
            "sid" => Slot::Subtitles,
            _ => Slot::Second,
        };
        for track in self.media.tracks.iter_mut().filter(|t| t.kind == slot.kind()) {
            if track.id == v as i64 {
                track.slot = Some(slot);
            } else if track.slot == Some(slot) {
                track.slot = None;
            }
        }
        if slot != Slot::Audio {
            self.read_clip_lines();
            self.clip_reads();
            self.ask_again();
        }
    }

    pub fn volume(&self) -> f64 {
        self.asked("volume").unwrap_or(self.media.volume)
    }

    pub fn speed(&self) -> f64 {
        self.asked("speed").unwrap_or(self.media.speed)
    }

    pub(super) fn set_volume(&mut self, v: f64) {
        let v = v.clamp(0.0, 130.0);
        self.ask("volume", v, &format!("{v}"));
    }

    pub(super) fn set_speed(&mut self, v: f64) {
        let v = ((v.clamp(0.1, 8.0)) * 100.0).round() / 100.0;
        self.ask("speed", v, &format!("{v}"));
    }
}
