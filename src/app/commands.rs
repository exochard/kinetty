//! Actions and the command line.

use super::{App, Io, MenuKind, Tone};
use crate::actions::ActionId;
use crate::command::{self, ChapterPick, Choice, Command, Editor, Panel, SeekTarget, TrackPick};
use crate::dialogue::Then;
use crate::disk::Patience;
use crate::engine::{Slot, Track};
use crate::navigation::Prefix;
use crate::playlist;
use crate::save::Kind;
use crate::term::Out;
use crate::timeline::Motion;

impl App {
    pub fn run_action(&mut self, id: ActionId, io: &mut Io<'_>) {
        // Somebody who goes on no longer waits for the line.
        self.replaying = None;
        let prefix = self.nav.prefix.take();
        let count = match prefix {
            Some(Prefix::Count(n)) => Some(n),
            _ => None,
        };
        let p = &self.settings.playback;
        let steps = f64::from(count.unwrap_or(1));
        let needs_media = matches!(
            id,
            ActionId::Loop
                | ActionId::Precision
                | ActionId::CycleAudio
                | ActionId::CycleSub
                | ActionId::CycleSecond
                | ActionId::HideSubs
                | ActionId::Replay
                | ActionId::Frame
                | ActionId::BackFrame
                | ActionId::ChapterPrev
                | ActionId::ChapterNext
                | ActionId::Skip
        );
        if needs_media && !self.media.ready() {
            return self.say(Tone::Info, "Waiting for media");
        }
        match id {
            ActionId::Beginning if matches!(prefix, Some(Prefix::Beginning)) => {
                self.seek_to(0.0);
            }
            ActionId::Beginning => self.nav.prefix = Some(Prefix::Beginning),
            ActionId::End => {
                self.seek_to(self.landing(SeekTarget::Percent(100.0)));
            }
            ActionId::Percent => match count {
                Some(n @ 0..=100) => {
                    self.seek_to(self.landing(SeekTarget::Percent(f64::from(n))));
                }
                _ => self.say(Tone::Error, "Enter a percentage from 0 to 100 before %"),
            },
            ActionId::Repeat => self.nav.prefix = Some(Prefix::Repeat),
            ActionId::TogglePause => self.async_cmd(&["cycle", "pause"]),
            ActionId::JumpBack | ActionId::JumpForward => {
                let motion = if id == ActionId::JumpBack {
                    Motion::Back
                } else {
                    Motion::Forward
                };
                if let Some(t) = self.nav.jumps.destination(motion) {
                    self.move_to(t, motion, self.shown_time());
                } else {
                    self.say(Tone::Info, "No more jumps");
                }
            }
            ActionId::SeekBack => self.seek_by(-p.seek * steps),
            ActionId::SeekForward => self.seek_by(p.seek * steps),
            ActionId::SeekBackLong => self.seek_by(-p.seek_long * steps),
            ActionId::SeekForwardLong => self.seek_by(p.seek_long * steps),
            ActionId::VolumeUp => self.set_volume(self.volume() + p.volume_step * steps),
            ActionId::VolumeDown => self.set_volume(self.volume() - p.volume_step * steps),
            ActionId::Mute => self.async_cmd(&["cycle", "mute"]),
            ActionId::CycleAudio => self.cycle_track(Slot::Audio, true),
            ActionId::CycleSub => self.cycle_track(Slot::Subtitles, true),
            ActionId::CycleSecond => self.cycle_track(Slot::Second, true),
            ActionId::HideSubs => self.hide_subtitles(),
            ActionId::Replay => self.replay(steps as usize),
            ActionId::SubDelayDown => self.set_sub_delay(self.subtitle_delay() - p.sub_delay_step * steps),
            ActionId::SubDelayUp => self.set_sub_delay(self.subtitle_delay() + p.sub_delay_step * steps),
            ActionId::UndoDelay => match self.ui.earlier_delays.pop() {
                Some(v) => {
                    let left = self.ui.earlier_delays.len();
                    self.set_sub_delay(v);
                    self.ui.earlier_delays.truncate(left);
                }
                None => self.say(Tone::Info, "No subtitle delay to undo"),
            },
            ActionId::ChapterPrev => self.chapter_step(false),
            ActionId::ChapterNext => self.chapter_step(true),
            ActionId::Previous => self.go(false),
            ActionId::Next => self.go(true),
            ActionId::Skip => self.skip(),
            ActionId::SpeedDown => self.set_speed(self.speed() - p.speed_step * steps),
            ActionId::SpeedUp => self.set_speed(self.speed() + p.speed_step * steps),
            ActionId::SpeedReset => self.set_speed(1.0),
            ActionId::Tracks => self.open(MenuKind::Tracks),
            ActionId::Settings => self.open(MenuKind::Settings),
            ActionId::Stats => self.open(MenuKind::Stats),
            ActionId::Help => self.open(MenuKind::Help),
            ActionId::Episodes => {
                if self.ctx.is_session() && self.ctx.episodes.is_empty() {
                    self.say(Tone::Info, "No episodes supplied");
                } else {
                    self.open(MenuKind::Episodes)
                }
            }
            ActionId::Frame => self.async_cmd(&["frame-step"]),
            ActionId::BackFrame => self.async_cmd(&["frame-back-step"]),
            ActionId::Precision => {
                if self.ui.precision.is_some() {
                    self.close_precision(io);
                } else if self.media.can_seek() && self.media.duration.is_some_and(|d| d > 0.) {
                    self.update_thumb(None, 0, io);
                    self.ui.hover = None;
                    self.ui.message = None;
                    self.ui.precision = Some(crate::timeline::Precision {
                        cursor: self.shown_time().unwrap_or_default(),
                        zoom: 1.,
                        step: self.media.frame,
                    });
                } else {
                    self.say(Tone::Info, "Preview needs a seekable timeline");
                }
            }
            ActionId::CopyTime | ActionId::CopyRange => {
                use crate::timeline::timestamp;
                let value = if id == ActionId::CopyTime {
                    self.ui.precision.map(|p| p.cursor).or(self.shown_time()).map(timestamp)
                } else {
                    self.nav
                        .loop_start
                        .zip(self.nav.loop_end)
                        .map(|(a, b)| format!("{} {}", timestamp(a), timestamp(b)))
                };
                if let Some(value) = value {
                    self.copy(&value, io);
                } else {
                    self.say(Tone::Info, "No timestamp or loop available");
                }
            }
            ActionId::Loop => self.loop_point(),
            ActionId::Clip => {
                if let Err(e) = self.open_clip(String::new(), false, io) {
                    let mut e = e;
                    e[..1].make_ascii_uppercase();
                    self.say(Tone::Info, e);
                }
            }
            ActionId::Screenshot => {
                if let Err(e) = self.save_picture("", false, io.renderer) {
                    self.say(Tone::Error, format!("Not saved: {e}"));
                }
            }
            ActionId::Dialogue => {
                if self.ui.menus.last().is_some_and(|m| m.kind == MenuKind::Dialogue) {
                    self.ui.menus.pop();
                } else {
                    self.dialogue(Then::Browse(String::new()));
                }
            }
            ActionId::MatchNext | ActionId::MatchPrev => self.jump_match(id == ActionId::MatchPrev),
            ActionId::Mark | ActionId::Jump => {
                self.nav.mark_pending = Some(id == ActionId::Mark);
                self.say(
                    Tone::Info,
                    if id == ActionId::Mark {
                        "Set mark · a–z"
                    } else {
                        "Jump to mark · a–z"
                    },
                );
            }
            ActionId::Command | ActionId::Search => {
                self.ui.searching = id == ActionId::Search;
                self.ui.history.reset();
                self.ui.menus.clear();
                self.ui.message = None;
                self.ui.prompt = Some(Editor::default());
            }
            ActionId::FullTerminal => self.toggle_full(io),
            ActionId::Back => {
                if self.ui.menus.pop().is_none() && self.ui.prompt.take().is_none() {
                    self.ui.reveal_until = None;
                }
            }
            ActionId::Quit => self.quit(),
        }
        self.reveal();
    }

    /// Ask the terminal to put `value` on the clipboard. It may refuse, and
    /// does not say so.
    pub(super) fn copy(&mut self, value: &str, io: &Io<'_>) {
        use base64::Engine as _;
        let data = base64::engine::general_purpose::STANDARD.encode(value);
        let request = Out::Text(format!("\x1b]52;c;{data}\x07").into_bytes());
        if io.writer.sender().send(request).is_ok() {
            self.say(Tone::Info, format!("Copy requested · {value}"));
        }
    }

    /// What the typed command would do, for the live preview.
    pub fn preview(&self, line: &str) -> Result<(String, Option<f64>), String> {
        self.preview_command(command::resolve(line, &self.settings.aliases)?)
    }

    /// Tab: go on with the name of a command, or with what it takes.
    pub(super) fn complete_prompt(&mut self) {
        let Some(mut ed) = self.ui.prompt.take() else { return };
        let choices = match command::argument(&ed.text) {
            Some((name, arg)) if command::completes(name) => {
                let Some(choices) = self.choices(name, arg) else {
                    let silent = Choice {
                        word: String::new(),
                        label: self.silent(arg),
                    };
                    self.ui.choices = Some((ed.text.clone(), vec![silent]));
                    self.ui.prompt = Some(ed);
                    return;
                };
                Some(choices)
            }
            _ => None,
        };
        match choices {
            Some(choices) => {
                let several = ed.complete_argument(choices);
                self.ui.choices = several.map(|several| (ed.text.clone(), several));
            }
            None => ed.complete(&self.settings.aliases),
        }
        self.ui.prompt = Some(ed);
    }

    /// What a command could take. Only the names of files come from the disk,
    /// and there are none when it does not answer.
    fn choices(&self, command: &str, arg: &str) -> Option<Vec<Choice>> {
        let words = |words: &[&str]| words.iter().map(|word| Choice::from(*word)).collect::<Vec<_>>();
        let tracks = |slot: Slot| {
            let track = |track: &Track| {
                let lang = crate::text::language(&track.lang).to_lowercase();
                let same = |found: Option<&Track>| found.is_some_and(|found| found.id == track.id);
                let number = !arg.is_empty() && arg.bytes().all(|b| b.is_ascii_digit());
                let lang = Some(lang).filter(|lang| {
                    let pick = command::track(lang);
                    !number
                        && matches!(pick, Ok(pick @ TrackPick::Lang(_)) if self.find_track(slot, &pick).is_ok_and(same))
                });
                // A language stands for the first track that has it.
                // Three letters go on as the file has them.
                let own = track.lang.to_lowercase();
                let typed = arg.to_lowercase();
                let lang = lang.map(|lang| {
                    if !lang.starts_with(&typed) && own.starts_with(&typed) {
                        own
                    } else {
                        lang
                    }
                });
                match lang {
                    Some(lang) => Choice {
                        word: lang,
                        label: track.label(),
                    },
                    None => Choice {
                        word: track.id.to_string(),
                        label: format!("{} {}", track.id, track.label()),
                    },
                }
            };
            self.offered(slot).map(track).collect::<Vec<_>>()
        };
        let files = |kind: Kind| {
            let typed = arg.to_owned();
            let place = crate::save::about(arg);
            self.disk
                .ask(place, Patience::Look, move || crate::save::names_after(kind, &typed))
        };
        Some(match command {
            "audio" => [tracks(Slot::Audio), words(&["next"])].concat(),
            "sub" => [tracks(Slot::Subtitles), words(&["next", "off"])].concat(),
            "sub2" => [tracks(Slot::Second), words(&["next", "off"])].concat(),
            "chapter" => {
                let chapters = self.chapters().into_iter().enumerate().map(|(i, chapter)| Choice {
                    word: (i + 1).to_string(),
                    label: format!("{} {}", i + 1, crate::text::clean(&chapter.title)),
                });
                words(&["next", "prev"]).into_iter().chain(chapters).collect()
            }
            "profile" => {
                let names = self.settings.profiles.iter();
                names.map(|name| Choice::from(name.as_str())).collect()
            }
            "write" => files(Kind::Picture)?,
            "clip" => files(Kind::Clip)?,
            _ => Vec::new(),
        })
    }

    /// What a command that changes a value starts from.
    pub fn now_at(&self, command: &str) -> String {
        match command {
            "volume" => format!("   now {:.0}%", self.volume()),
            "speed" => format!("   now {:.2}×", self.speed()),
            "sub-delay" => format!("   now {}", crate::text::seconds(self.subtitle_delay())),
            _ => String::new(),
        }
    }

    fn preview_command(&self, cmd: Command) -> Result<(String, Option<f64>), String> {
        let now = self.shown_time().unwrap_or(0.0);
        Ok(match cmd {
            Command::Seek(t) => {
                if !self.media.can_seek() {
                    return Err(self.cannot_seek().into());
                }
                let target = self.landing(t);
                let chap = self
                    .current_chapter_title(target)
                    .map(|c| format!(" · {c}"))
                    .unwrap_or_default();
                (format!("{}{chap}", crate::text::clock(target)), Some(target))
            }
            Command::Speed(a) => (format!("speed {:.2}×", a.apply(self.speed()).clamp(0.1, 8.0)), None),
            Command::Volume(a) => (format!("volume {:.0}%", a.apply(self.volume()).clamp(0.0, 130.0)), None),
            Command::SubDelay(a) => (format!("subtitle delay {:+.2} s", a.apply(self.subtitle_delay())), None),
            Command::Chapter(c) => {
                let chapters = self.chapters();
                let idx = match c {
                    ChapterPick::Number(n) => n.checked_sub(1).filter(|i| *i < chapters.len()),
                    ChapterPick::Next => chapters.iter().position(|ch| ch.time > now + 0.5),
                    ChapterPick::Prev => chapters.iter().rposition(|ch| ch.time < now - 2.0),
                };
                let i = idx.ok_or("no such chapter")?;
                let ch = &chapters[i];
                (
                    format!("{} · {}", crate::text::clock(ch.time), crate::text::clean(&ch.title)),
                    Some(ch.time),
                )
            }
            Command::Track(slot, pick) => {
                let track = self.find_track(slot, &pick)?;
                let next = if pick == TrackPick::Next { "next track" } else { "off" };
                (track.map_or(next.into(), Track::label), None)
            }
            Command::Write(name, over) => {
                let file = self.likely_file(Kind::Picture, &name, &self.can_save_picture()?, over)?;
                (
                    format!("save {}", crate::save::shown(&file, self.path_room(), self.ascii())),
                    None,
                )
            }
            Command::Clip(name, over) => {
                self.can_clip()?;
                if !name.is_empty() {
                    self.likely_file(Kind::Clip, &name, &[], over)?;
                }
                ("cut a clip".into(), None)
            }
            Command::Profile(name) => (format!("profile {name}"), None),
            Command::Episode(ep) if !self.ctx.is_session() => {
                let index = playlist::index(&ep, self.media.playlist_count)?;
                (format!("play item {}", index + 1), None)
            }
            Command::Episode(ep) => {
                let (_, title) = self
                    .ctx
                    .episodes
                    .iter()
                    .find(|(num, _)| num == &ep)
                    .ok_or("no such episode")?;
                (format!("episode {ep}  {title}"), None)
            }
            Command::Next if !self.has_next() => return Err("this is the last item".into()),
            Command::Previous if !self.has_previous() => return Err("this is the first item".into()),
            Command::Mute => (if self.media.mute { "unmute" } else { "mute" }.into(), None),
            Command::Pause => (if self.media.paused { "play" } else { "pause" }.into(), None),
            Command::Skip => match self.active_skip() {
                Some(a) => (format!("{} → {}", a.label, crate::text::clock(a.end)), Some(a.end)),
                None => return Err("nothing to skip here".into()),
            },
            Command::Next => ("next item".into(), None),
            Command::Previous => ("previous item".into(), None),
            Command::Open(Panel::Episodes) if !self.ctx.is_session() => ("open playlist".into(), None),
            Command::Open(Panel::Episodes) if self.ctx.episodes.is_empty() => return Err("No episodes supplied".into()),
            Command::Open(p) => (format!("open {p:?}").to_lowercase(), None),
            Command::FullTerminal => ("fill or fit".into(), None),
            Command::Reload => ("read settings again".into(), None),
            Command::Cancel => match self.to_cancel() {
                Some(file) => (format!("stop saving {}", file.file_name()), None),
                None => return Err("nothing is being saved".into()),
            },
            Command::Quit => ("leave playback".into(), None),
        })
    }

    /// The dialogue panel is open under whatever else is.
    pub(super) fn browsing(&self) -> bool {
        self.ui.menus.last().is_some_and(|m| m.kind == MenuKind::Dialogue)
    }

    pub(super) fn submit(&mut self, io: &mut Io<'_>) {
        let Some(ed) = self.ui.prompt.take() else { return };
        let target = self.ui.prompt_target.take();
        if self.ui.searching && self.browsing() {
            if self.nav.matches.is_empty() {
                self.ui.prompt = Some(ed);
            } else {
                self.ui.kept_filter = None;
            }
            return;
        }
        if self.ui.searching && !ed.text.trim().is_empty() {
            self.dialogue(Then::Find(ed.text));
            return;
        }
        if ed.text.trim().is_empty() {
            return;
        }
        self.ui.history.record(ed.text.clone());
        // Now the disk is asked itself.
        *self.likely.borrow_mut() = None;
        let cmd = match command::resolve(&ed.text, &self.settings.aliases) {
            Ok(c) => c,
            Err(e) => {
                self.say(Tone::Error, e);
                return;
            }
        };
        self.execute(cmd, target.filter(|(text, _)| *text == ed.text).map(|(_, t)| t), io);
        self.ui.cancels = None;
    }

    pub(super) fn execute(&mut self, cmd: Command, target: Option<f64>, io: &mut Io<'_>) {
        let saves = matches!(cmd, Command::Write(..) | Command::Clip(..));
        let wrong = |e: String| if saves { format!("Not saved: {e}") } else { e };
        // A preview does not wait for a slow disk. Whoever wants a file does.
        let preview = match &cmd {
            Command::Write(..) => Ok(None),
            Command::Clip(name, over) if !name.is_empty() => self
                .can_clip()
                .and_then(|_| self.wanted_file(Kind::Clip, name, &[], *over).map(|_| None)),
            _ => self.preview_command(cmd.clone()).map(|(_, t)| t),
        };
        let preview = match preview {
            Ok(t) => t,
            Err(e) => {
                self.say(Tone::Error, wrong(e));
                return;
            }
        };
        // Preserve the last displayed seek target when playback has moved on.
        let shown = target.or(preview);
        let repeat = cmd.clone();
        let result = match cmd {
            Command::Seek(_) => {
                // Commit the target the preview showed, not a recomputation.
                if let Some(t) = shown {
                    self.seek_to(t);
                }
                Ok(())
            }
            Command::Speed(a) => {
                self.set_speed(a.apply(self.speed()));
                Ok(())
            }
            Command::Volume(a) => {
                self.set_volume(a.apply(self.volume()));
                Ok(())
            }
            Command::SubDelay(a) => {
                self.set_sub_delay(a.apply(self.subtitle_delay()));
                Ok(())
            }
            Command::Chapter(_) => {
                if let Some(t) = shown {
                    self.seek_to(t);
                }
                Ok(())
            }
            Command::Track(slot, pick) => self.pick_track(slot, &pick),
            Command::Write(name, over) => self.save_picture(&name, over, io.renderer),
            Command::Clip(name, over) => self.open_clip(name, over, io),
            Command::Cancel => {
                self.cancel_saving();
                Ok(())
            }
            Command::Mute => {
                self.run_action(ActionId::Mute, io);
                Ok(())
            }
            Command::Pause => {
                self.run_action(ActionId::TogglePause, io);
                Ok(())
            }
            Command::Skip => {
                self.skip();
                Ok(())
            }
            Command::Episode(ep) if !self.ctx.is_session() => playlist::index(&ep, self.media.playlist_count)
                .and_then(|i| playlist::play(&self.engine, i))
                .map_err(String::from),
            Command::Episode(ep) => {
                self.pick_episode(ep);
                Ok(())
            }
            Command::Next => {
                self.go(true);
                Ok(())
            }
            Command::Previous => {
                self.go(false);
                Ok(())
            }
            Command::Open(p) => {
                self.open(match p {
                    Panel::Episodes => MenuKind::Episodes,
                    Panel::Themes => MenuKind::Themes,
                    Panel::Help => MenuKind::Help,
                    Panel::Settings => MenuKind::Settings,
                    Panel::Tracks => MenuKind::Tracks,
                    Panel::Stats => MenuKind::Stats,
                });
                Ok(())
            }
            Command::FullTerminal => {
                self.toggle_full(io);
                Ok(())
            }
            Command::Reload => {
                self.reload(None, io);
                Ok(())
            }
            Command::Profile(name) => {
                self.reload(Some(name), io);
                Ok(())
            }
            Command::Quit => {
                self.quit();
                Ok(())
            }
        };
        if let Err(e) = result {
            self.say(Tone::Error, wrong(e));
        } else if !matches!(repeat, Command::Quit) {
            self.ui.last_command = Some(repeat);
        }
    }
}
