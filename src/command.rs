//! The `:` command line: parsing typed commands, completion and the text the
//! editor itself keeps. Nothing here is evaluated by a shell.

use crate::engine::Slot;
use crate::text::parse_clock;
use std::collections::BTreeMap;

pub type Aliases = BTreeMap<String, String>;

pub fn validate_aliases(aliases: &Aliases) -> Result<(), String> {
    for (name, target) in aliases {
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        {
            return Err(format!("invalid alias name {name:?}"));
        }
        if COMMANDS.iter().any(|c| c.name == name && name != "buffer")
            || matches!(name.as_str(), "vol" | "delay" | "subs" | "play" | "prev" | "full" | "q")
        {
            return Err(format!("aliases.{name} shadows a built-in command"));
        }
        if target.chars().any(char::is_control) {
            return Err(format!("aliases.{name} must be a single line"));
        }
        parse(target).map_err(|e| format!("aliases.{name}: {e}"))?;
    }
    Ok(())
}

pub fn resolve(line: &str, aliases: &Aliases) -> Result<Command, String> {
    let line = line.trim();
    if let Some(name) = line.split_whitespace().next()
        && let Some(target) = aliases.get(name)
    {
        if line != name {
            return Err(format!("{name} takes no argument"));
        }
        return parse(target);
    }
    parse(line)
}

pub fn names<'a>(line: &str, aliases: &'a Aliases) -> Vec<&'a str> {
    let word = line.trim_start();
    complete(line)
        .into_iter()
        .map(|c| {
            if !word.is_empty() && c.name.starts_with(word) {
                c.name
            } else {
                c.short
            }
        })
        .filter(|name| !aliases.contains_key(*name))
        .chain(aliases.keys().map(String::as_str).filter(|name| name.starts_with(word)))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SeekTarget {
    Relative(f64),
    Absolute(f64),
    Percent(f64),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Adjust {
    By(f64),
    To(f64),
}

impl Adjust {
    pub fn apply(self, current: f64) -> f64 {
        match self {
            Adjust::By(d) => current + d,
            Adjust::To(v) => v,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum TrackPick {
    Next,
    Off,
    Id(i64),
    Lang(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ChapterPick {
    Next,
    Prev,
    /// One-based, as shown to the viewer.
    Number(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Episodes,
    Themes,
    Help,
    Settings,
    Tracks,
    Stats,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Seek(SeekTarget),
    Speed(Adjust),
    Volume(Adjust),
    SubDelay(Adjust),
    Chapter(ChapterPick),
    Track(Slot, TrackPick),
    Mute,
    Pause,
    Skip,
    Next,
    Previous,
    Episode(String),
    Open(Panel),
    FullTerminal,
    Reload,
    Profile(String),
    /// Save the picture on the screen: where, and whether over a file.
    Write(String, bool),
    /// Cut a clip: where it goes, and whether over a file.
    Clip(String, bool),
    /// Stop saving what was begun last.
    Cancel,
    Quit,
}

pub struct CommandSpec {
    pub name: &'static str,
    pub short: &'static str,
    pub usage: &'static str,
    pub help: &'static str,
}

impl CommandSpec {
    fn accepts(&self, word: &str) -> bool {
        word == self.name || word == self.short || (word.starts_with(self.short) && self.name.starts_with(word))
    }
}

pub const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "seek",
        short: "see",
        usage: "+30 | -10 | 12:34 | 50%",
        help: "Jump in time",
    },
    CommandSpec {
        name: "speed",
        short: "sp",
        usage: "1x | 1.25x | +0.1x",
        help: "Playback speed",
    },
    CommandSpec {
        name: "volume",
        short: "vol",
        usage: "vol 80 | -5",
        help: "Volume in percent",
    },
    CommandSpec {
        name: "sub-delay",
        short: "sd",
        usage: "sd +0.2 | 0",
        help: "Subtitle delay in seconds",
    },
    CommandSpec {
        name: "chapter",
        short: "ch",
        usage: "ch 3 | next | prev",
        help: "Go to a chapter",
    },
    CommandSpec {
        name: "audio",
        short: "au",
        usage: "au next | 2 | ja",
        help: "Pick the audio track",
    },
    CommandSpec {
        name: "sub",
        short: "sub",
        usage: "sub next | off | 2 | en",
        help: "Pick subtitles",
    },
    CommandSpec {
        name: "sub2",
        short: "sub2",
        usage: "sub2 next | off | 3 | ja",
        help: "Pick second subtitles",
    },
    CommandSpec {
        name: "mute",
        short: "mu",
        usage: "mu",
        help: "Mute or unmute",
    },
    CommandSpec {
        name: "pause",
        short: "pa",
        usage: "pa",
        help: "Play or pause",
    },
    CommandSpec {
        name: "skip",
        short: "sk",
        usage: "sk",
        help: "Skip an opening or ending",
    },
    CommandSpec {
        name: "next",
        short: "n",
        usage: "n",
        help: "Next item",
    },
    CommandSpec {
        name: "previous",
        short: "N",
        usage: "N",
        help: "Previous item",
    },
    CommandSpec {
        name: "episodes",
        short: "ls",
        usage: "ls",
        help: "Playlist or episodes",
    },
    CommandSpec {
        name: "buffer",
        short: "b",
        usage: "b 3",
        help: "Play item by number",
    },
    CommandSpec {
        name: "theme",
        short: "colo",
        usage: "colo",
        help: "Preview and choose a theme",
    },
    CommandSpec {
        name: "settings",
        short: "set",
        usage: "set | set vol=80",
        help: "Open or change settings",
    },
    CommandSpec {
        name: "tracks",
        short: "tr",
        usage: "tr",
        help: "Open audio and subtitles",
    },
    CommandSpec {
        name: "stats",
        short: "st",
        usage: "st",
        help: "Playback inspector",
    },
    CommandSpec {
        name: "help",
        short: "h",
        usage: "h",
        help: "Keys and commands",
    },
    CommandSpec {
        name: "full-terminal",
        short: "f",
        usage: "f",
        help: "Toggle fill and fit",
    },
    CommandSpec {
        name: "reload",
        short: "so",
        usage: "so",
        help: "Read the settings file again",
    },
    CommandSpec {
        name: "profile",
        short: "pro",
        usage: "pro cinema",
        help: "Switch settings profile",
    },
    CommandSpec {
        name: "write",
        short: "w",
        usage: "w | w name | w! name",
        help: "Save the picture as PNG",
    },
    CommandSpec {
        name: "clip",
        short: "cl",
        usage: "clip | clip name | clip! name",
        help: "Cut a clip and save it as MP4",
    },
    CommandSpec {
        name: "cancel",
        short: "can",
        usage: "cancel",
        help: "Stop saving a clip or a picture",
    },
    CommandSpec {
        name: "quit",
        short: "q",
        usage: "q",
        help: "Quit",
    },
];

fn number(s: &str) -> Result<f64, String> {
    s.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("{s:?} is not a number"))
}

fn adjust(arg: &str) -> Result<Adjust, String> {
    if let Some(rest) = arg.strip_prefix('+') {
        Ok(Adjust::By(number(rest)?))
    } else if arg.starts_with('-') {
        Ok(Adjust::By(number(arg)?))
    } else {
        Ok(Adjust::To(number(arg)?))
    }
}

pub fn track(arg: &str) -> Result<TrackPick, String> {
    match arg {
        "" | "next" => Ok(TrackPick::Next),
        "off" | "no" | "none" => Ok(TrackPick::Off),
        a if a.chars().all(|c| c.is_ascii_digit()) => a.parse().map(TrackPick::Id).map_err(|e| e.to_string()),
        a if a.chars().all(|c| c.is_alphanumeric() || c == '-') => Ok(TrackPick::Lang(a.to_lowercase())),
        a => Err(format!("{a:?} is not a track number or language")),
    }
}

fn canonical(name: &str) -> &str {
    match name {
        "source" => "reload",
        "colorscheme" => "theme",
        _ => COMMANDS.iter().find(|c| c.accepts(name)).map_or(name, |c| c.name),
    }
}

/// Parse a command line without its leading colon.
pub fn parse(line: &str) -> Result<Command, String> {
    let line = line.trim();
    let (name, arg) = line
        .split_once(char::is_whitespace)
        .map(|(a, b)| (a, b.trim()))
        .unwrap_or((line, ""));
    // As in vi, `!` goes ahead where the command would stop and say why.
    let (name, over) = match name.strip_suffix('!').map(canonical) {
        Some(name @ ("write" | "clip")) => (name, true),
        _ => (canonical(name), false),
    };
    let (name, arg) = if arg.is_empty() && name.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-')) {
        match name.strip_suffix('x') {
            Some(rate) => ("speed", rate),
            None => ("seek", name),
        }
    } else if name == "settings" && !arg.is_empty() {
        let (key, value) = arg.split_once('=').ok_or("expected set option=value")?;
        let value = value.trim();
        match canonical(key.trim()) {
            opt @ ("volume" | "speed" | "sub-delay" | "delay" | "sub" | "sub2" | "audio") if !value.is_empty() => {
                (opt, value)
            }
            _ => return Err("expected set option=value".into()),
        }
    } else {
        (name, arg)
    };
    let want_none = |c: Command| {
        if arg.is_empty() {
            Ok(c)
        } else {
            Err(format!("{name} takes no argument"))
        }
    };
    let need = || {
        if arg.is_empty() {
            Err(format!("{name} needs a value"))
        } else {
            Ok(arg)
        }
    };
    match name {
        "" => Err("type a command".into()),
        "seek" => {
            let a = need()?;
            if let Some(p) = a.strip_suffix('%') {
                let v = number(p)?;
                if !(0.0..=100.0).contains(&v) {
                    return Err("percent must be 0 to 100".into());
                }
                Ok(Command::Seek(SeekTarget::Percent(v)))
            } else if let Some(rest) = a.strip_prefix('+') {
                parse_clock(rest)
                    .map(|v| Command::Seek(SeekTarget::Relative(v)))
                    .ok_or_else(|| format!("{a:?} is not a time"))
            } else if let Some(rest) = a.strip_prefix('-') {
                parse_clock(rest)
                    .map(|v| Command::Seek(SeekTarget::Relative(-v)))
                    .ok_or_else(|| format!("{a:?} is not a time"))
            } else {
                parse_clock(a)
                    .map(|v| Command::Seek(SeekTarget::Absolute(v)))
                    .ok_or_else(|| format!("{a:?} is not a time"))
            }
        }
        "speed" => {
            let a = need()?;
            let a = adjust(a.strip_suffix('x').unwrap_or(a))?;
            if let Adjust::To(v) = a
                && !(0.1..=8.0).contains(&v)
            {
                return Err("speed must be 0.1 to 8".into());
            }
            Ok(Command::Speed(a))
        }
        "volume" | "vol" => Ok(Command::Volume(adjust(need()?)?)),
        "sub-delay" | "delay" => Ok(Command::SubDelay(adjust(need()?)?)),
        "chapter" => match need()? {
            "next" => Ok(Command::Chapter(ChapterPick::Next)),
            "prev" | "previous" => Ok(Command::Chapter(ChapterPick::Prev)),
            n => n
                .parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
                .map(|n| Command::Chapter(ChapterPick::Number(n)))
                .ok_or_else(|| format!("{n:?} is not a chapter number")),
        },
        "audio" => Ok(Command::Track(Slot::Audio, track(arg)?)),
        "sub" | "subs" => Ok(Command::Track(Slot::Subtitles, track(arg)?)),
        "sub2" => Ok(Command::Track(Slot::Second, track(arg)?)),
        "mute" => want_none(Command::Mute),
        "pause" | "play" => want_none(Command::Pause),
        "skip" => want_none(Command::Skip),
        "next" => want_none(Command::Next),
        "previous" | "prev" => want_none(Command::Previous),
        "buffer" => Ok(Command::Episode(need()?.to_string())),
        "episodes" => want_none(Command::Open(Panel::Episodes)),
        "theme" => want_none(Command::Open(Panel::Themes)),
        "settings" => want_none(Command::Open(Panel::Settings)),
        "tracks" => want_none(Command::Open(Panel::Tracks)),
        "stats" => want_none(Command::Open(Panel::Stats)),
        "help" => want_none(Command::Open(Panel::Help)),
        "full-terminal" | "full" => want_none(Command::FullTerminal),
        "reload" => want_none(Command::Reload),
        "profile" => Ok(Command::Profile(need()?.to_string())),
        "write" => Ok(Command::Write(arg.to_string(), over)),
        "clip" => Ok(Command::Clip(arg.to_string(), over)),
        "cancel" => want_none(Command::Cancel),
        "quit" | "q" => want_none(Command::Quit),
        other => Err(format!("command not found: {other}")),
    }
}

/// Command names that start with the first word typed so far.
pub fn complete(line: &str) -> Vec<&'static CommandSpec> {
    let word = line.trim_start();
    if word.contains(char::is_whitespace) {
        let name = word.split_whitespace().next().unwrap_or("");
        return COMMANDS.iter().filter(|c| c.accepts(name)).collect();
    }
    COMMANDS
        .iter()
        .filter(|c| c.name.starts_with(word) || c.short.starts_with(word))
        .collect()
}

/// One way to go on with an argument.
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    /// The whole argument.
    pub word: String,
    /// What a list shows for it.
    pub label: String,
}

impl From<&str> for Choice {
    fn from(word: &str) -> Self {
        Choice {
            word: word.into(),
            label: word.into(),
        }
    }
}

/// The command and its argument, once the command is typed. `!` is no part of
/// the name.
pub fn argument(line: &str) -> Option<(&str, &str)> {
    let (name, arg) = line.trim_start().split_once(char::is_whitespace)?;
    Some((canonical(name.strip_suffix('!').unwrap_or(name)), arg.trim_start()))
}

/// Commands whose argument Tab completes.
pub fn completes(name: &str) -> bool {
    ["audio", "sub", "sub2", "chapter", "profile", "write", "clip"].contains(&name)
}

/// A single-line editor. Every printable key, `q` included, edits text.
#[derive(Clone, Debug, Default)]
pub struct Editor {
    pub text: String,
    /// Cursor as a char index.
    pub cursor: usize,
}

impl Editor {
    pub fn insert(&mut self, s: &str) {
        // Marks that turn the direction of a text could reorder what is around it.
        let turns = |c: char| matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
        let text: String = s.chars().filter(|c| !c.is_control() && !turns(*c)).collect();
        self.text.insert_str(self.byte_at(self.cursor), &text);
        self.cursor += text.chars().count();
    }

    fn byte_at(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }

    pub fn backspace(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        let at = self.byte_at(self.cursor - 1);
        self.text.remove(at);
        self.cursor -= 1;
        true
    }

    pub fn delete(&mut self) {
        if self.cursor < self.text.chars().count() {
            let at = self.byte_at(self.cursor);
            self.text.remove(at);
        }
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.text.chars().count());
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.text.chars().count();
    }

    pub fn clear_word(&mut self) {
        let end = self.byte_at(self.cursor);
        let start = self.text[..end].trim_end_matches(' ').rfind(' ').map_or(0, |at| at + 1);
        self.cursor -= self.text[start..end].chars().count();
        self.text.replace_range(start..end, "");
    }

    /// Go on with an argument as far as all of `choices` that begin like it
    /// agree. Returns those when there are several, or none.
    pub fn complete_argument(&mut self, choices: Vec<Choice>) -> Option<Vec<Choice>> {
        let (_, arg) = argument(&self.text)?;
        let (typed, before) = (arg.to_lowercase(), self.text.len() - arg.len());
        let mut found = choices;
        found.retain(|c| c.word.to_lowercase().starts_with(&typed));
        let all = common_prefix(found.iter().map(|c| c.word.as_str())).unwrap_or_default();
        if found.len() == 1 || all.len() > arg.len() {
            self.text.truncate(before);
            self.text += &all;
        }
        self.end();
        (found.len() != 1).then_some(found)
    }

    /// Complete the command name when exactly one matches.
    pub fn complete(&mut self, aliases: &Aliases) {
        let word = self.text.trim_start();
        if word.contains(' ') {
            return;
        }
        if word.len() < self.text.len() {
            self.text = word.to_owned();
            self.end();
        }
        let matches = names(&self.text, aliases);
        if let [only] = matches.as_slice() {
            self.text = format!("{} ", only);
            self.end();
        } else if let Some(prefix) = common_prefix(matches.iter().copied())
            && prefix.len() > self.text.len()
        {
            self.text = prefix;
            self.end();
        }
    }
}

fn common_prefix<'a>(mut names: impl Iterator<Item = &'a str>) -> Option<String> {
    let first = names.next()?.to_string();
    let mut prefix = first;
    for n in names {
        while !n.starts_with(&prefix) {
            prefix.pop();
        }
    }
    Some(prefix)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seek_forms() {
        assert_eq!(parse("seek +30"), Ok(Command::Seek(SeekTarget::Relative(30.0))));
        assert_eq!(parse("seek -1:30"), Ok(Command::Seek(SeekTarget::Relative(-90.0))));
        assert_eq!(parse("seek 12:34"), Ok(Command::Seek(SeekTarget::Absolute(754.0))));
        assert_eq!(parse(" seek  50% "), Ok(Command::Seek(SeekTarget::Percent(50.0))));
        assert!(parse("seek").is_err());
        assert!(parse("seek +3x").is_err());
        assert!(parse("seek 120%").is_err());
    }

    #[test]
    fn shortcuts_resolve_to_their_own_command() {
        for c in COMMANDS {
            assert_eq!(canonical(c.short), c.name);
            assert_eq!(canonical(c.name), c.name);
        }
    }

    #[test]
    fn ex_commands_share_playback_validation() {
        for (short, long) in [
            ("+30", "seek +30"),
            ("-1:30", "seek -1:30"),
            ("12:34", "seek 12:34"),
            ("50%", "seek 50%"),
            ("1x", "speed 1"),
            ("+0.1x", "speed +0.1"),
            ("speed 1.25x", "speed 1.25"),
            ("sp +0.1x", "speed +0.1"),
            ("set speed=1.5x", "speed 1.5"),
            ("set vol = 80", "volume 80"),
            ("set sub = eng", "sub eng"),
            ("set vol=80", "volume 80"),
            ("sd +0.2", "sub-delay +0.2"),
            ("n", "next"),
            ("N", "previous"),
            ("ls", "episodes"),
            ("so", "reload"),
            ("colo", "theme"),
            ("set", "settings"),
            ("h", "help"),
        ] {
            assert_eq!(parse(short).unwrap(), parse(long).unwrap());
        }
        assert_eq!(parse("b 3.5"), Ok(Command::Episode("3.5".into())));
        for bad in [
            "b",
            "99x",
            "130%",
            "set quit=yes",
            "set sub=",
            "set sub = ",
            "speed x",
            "1x extra",
            "nonsense",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        let aliases = Aliases::from([("n".into(), "1x".into())]);
        validate_aliases(&aliases).unwrap();
        assert_eq!(resolve("n", &aliases), parse("speed 1"));
        assert_eq!(names("ls", &aliases), ["ls"]);
    }

    #[test]
    fn other_commands() {
        assert_eq!(parse("speed 1.25"), Ok(Command::Speed(Adjust::To(1.25))));
        assert_eq!(parse("volume -5"), Ok(Command::Volume(Adjust::By(-5.0))));
        assert_eq!(parse("chapter 3"), Ok(Command::Chapter(ChapterPick::Number(3))));
        assert_eq!(parse("sub off"), Ok(Command::Track(Slot::Subtitles, TrackPick::Off)));
        assert_eq!(parse("sub2 3"), Ok(Command::Track(Slot::Second, TrackPick::Id(3))));
        assert_eq!(
            parse("audio JPN"),
            Ok(Command::Track(Slot::Audio, TrackPick::Lang("jpn".into())))
        );
        assert_eq!(parse("audio"), Ok(Command::Track(Slot::Audio, TrackPick::Next)));
        assert!(parse("speed 99").is_err());
        assert!(parse("quit now").is_err());
        assert!(parse("rm -rf").is_err());
    }

    #[test]
    fn a_long_paste_takes_no_time() {
        let start = std::time::Instant::now();
        let mut e = Editor::default();
        e.insert("é end");
        e.home();
        e.insert(&"è\u{202e} ".repeat(400_000));
        assert_eq!(e.cursor, 800_000);
        assert!(e.text.ends_with("è é end"));
        e.insert(&"à".repeat(400_000));
        e.clear_word();
        assert_eq!((e.cursor, e.text.chars().count()), (800_000, 800_005));
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn spaces_in_front_do_not_keep_a_name_from_completion() {
        let mut e = Editor::default();
        e.insert("  chap");
        e.complete(&Aliases::new());
        assert_eq!((e.text.as_str(), e.cursor), ("chapter ", 8));
    }

    #[test]
    fn editor_keeps_q_and_paste_as_text() {
        let mut e = Editor::default();
        e.insert("seek +30q\x1b[A");
        assert_eq!(e.text, "seek +30q[A");
        e.clear_word();
        assert_eq!(e.text, "seek ");
        e.insert("+1");
        e.home();
        e.delete();
        assert_eq!(e.text, "eek +1");
    }

    #[test]
    fn an_argument_goes_on_as_far_as_the_choices_agree() {
        let after = |line: &str, words: &[&str]| {
            let mut e = Editor::default();
            e.insert(line);
            let left = e.complete_argument(words.iter().map(|w| (*w).into()).collect());
            let labels = left.map(|left| left.into_iter().map(|c| c.label).collect::<Vec<_>>());
            assert_eq!(e.cursor, e.text.chars().count());
            (e.text, labels)
        };
        let list = |words: &[&str]| Some(words.iter().map(|w| (*w).to_owned()).collect::<Vec<_>>());
        assert_eq!(after("sub j", &["en", "ja", "next"]), ("sub ja".into(), None));
        assert_eq!(
            after("w! ", &["a b/", "a c.png"]),
            ("w! a ".into(), list(&["a b/", "a c.png"]))
        );
        // Capitals do not matter, and those of the choice count.
        assert_eq!(
            after("clip films/n", &["Films/Night/"]),
            ("clip Films/Night/".into(), None)
        );
        assert_eq!(after("w f", &["Fa", "fb"]), ("w f".into(), list(&["Fa", "fb"])));
        assert_eq!(after("ch 9", &["1", "2"]), ("ch 9".into(), list(&[])));
        assert_eq!(after("w é", &["éa.png", "éb.png"]).0, "w é");
        assert_eq!(argument(" pro  cin"), Some(("profile", "cin")));
        assert_eq!(argument("cl! ~/a b"), Some(("clip", "~/a b")));
        assert_eq!(argument("clip"), None);
        assert!(
            ["w", "cl", "sub2", "ch", "au", "pro"]
                .iter()
                .all(|short| completes(canonical(short)))
        );
    }

    #[test]
    fn completion_extends_unique_names() {
        let mut e = Editor::default();
        e.insert("se");
        e.complete(&Aliases::new());
        assert_eq!(e.text, "se"); // seek, settings
        e.insert("e");
        e.complete(&Aliases::new());
        assert_eq!(e.text, "seek ");
        let mut e = Editor::default();
        e.insert("su");
        e.complete(&Aliases::new());
        assert_eq!(e.text, "sub");
    }

    #[test]
    fn made_up_commands_hold_numbers_the_player_can_use() {
        let seeds = [
            "seek +1:30",
            "speed 1.25x",
            "set volume=80",
            "sub-delay -0.5",
            "50%",
            "ch 3",
            "w! a b.png",
            "sub en",
            "2x",
        ];
        let words = [
            "seek ",
            "speed ",
            "vol ",
            "ch ",
            "sub2 ",
            "set ",
            "=",
            "+",
            "-",
            "%",
            "x",
            "!",
            ":",
            ".",
            "1e999",
            "NaN",
            "inf",
            "999999999999999999999",
            "é",
        ];
        crate::fuzz::written(8000, &seeds, &words, |line, _| {
            let numbers = match parse(line) {
                Ok(Command::Seek(SeekTarget::Relative(v) | SeekTarget::Absolute(v) | SeekTarget::Percent(v))) => v,
                Ok(Command::Speed(a) | Command::Volume(a) | Command::SubDelay(a)) => a.apply(1.0),
                Ok(Command::Chapter(ChapterPick::Number(n))) => {
                    assert!(n > 0);
                    return;
                }
                _ => return,
            };
            assert!(numbers.is_finite(), "{line:?} gives {numbers}");
        });
    }
}
