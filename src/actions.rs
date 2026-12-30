//! One registry of actions. Key bindings, the help screen and command-line
//! completion all read it, so a remapped key shows up everywhere at once.

use std::fmt;

/// Something a binding can trigger. Parametrized steps come from settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ActionId {
    TogglePause,
    Beginning,
    End,
    Percent,
    Repeat,
    JumpBack,
    JumpForward,
    SeekBack,
    SeekForward,
    SeekBackLong,
    SeekForwardLong,
    VolumeUp,
    VolumeDown,
    Mute,
    CycleAudio,
    CycleSub,
    CycleSecond,
    HideSubs,
    Replay,
    SubDelayDown,
    SubDelayUp,
    UndoDelay,
    ChapterPrev,
    ChapterNext,
    Previous,
    Next,
    Skip,
    SpeedDown,
    SpeedUp,
    SpeedReset,
    Tracks,
    Settings,
    Stats,
    Help,
    Command,
    Precision,
    CopyTime,
    CopyRange,
    Dialogue,
    Search,
    MatchNext,
    MatchPrev,
    Mark,
    Jump,
    Loop,
    Clip,
    Screenshot,
    Frame,
    BackFrame,
    Episodes,

    FullTerminal,
    Back,
    Quit,
}

pub struct Spec {
    pub id: ActionId,
    pub name: &'static str,
    pub help: &'static str,
    pub keys: &'static [&'static str],
}

/// The parts of the help screen.
pub const GROUPS: &[&str] = &[
    "Playback",
    "Sound and subtitles",
    "Dialogue",
    "Marks and loops",
    "Chapters and playlist",
    "Panels and window",
];

/// The registry. Order is the order within each part of the help screen.
pub const ACTIONS: &[Spec] = &[
    Spec {
        id: ActionId::TogglePause,
        name: "pause",
        help: "Play or pause",
        keys: &["space"],
    },
    Spec {
        id: ActionId::SeekBack,
        name: "seek-back",
        help: "Seek back",
        keys: &["h", "left"],
    },
    Spec {
        id: ActionId::SeekForward,
        name: "seek-forward",
        help: "Seek forward",
        keys: &["l", "right"],
    },
    Spec {
        id: ActionId::SeekBackLong,
        name: "seek-back-long",
        help: "Seek back further",
        keys: &["H", "shift-left"],
    },
    Spec {
        id: ActionId::SeekForwardLong,
        name: "seek-forward-long",
        help: "Seek forward further",
        keys: &["L", "shift-right"],
    },
    Spec {
        id: ActionId::Beginning,
        name: "beginning",
        help: "Beginning",
        keys: &["g"],
    },
    Spec {
        id: ActionId::End,
        name: "end",
        help: "End",
        keys: &["G"],
    },
    Spec {
        id: ActionId::Percent,
        name: "percent",
        help: "Go to 35 percent",
        keys: &["%"],
    },
    Spec {
        id: ActionId::JumpBack,
        name: "jump-back",
        help: "Previous position",
        keys: &["alt-h"],
    },
    Spec {
        id: ActionId::JumpForward,
        name: "jump-forward",
        help: "Next position",
        keys: &["alt-l"],
    },
    Spec {
        id: ActionId::Frame,
        name: "frame",
        help: "Next frame",
        keys: &["."],
    },
    Spec {
        id: ActionId::BackFrame,
        name: "back-frame",
        help: "Previous frame",
        keys: &[","],
    },
    Spec {
        id: ActionId::SpeedDown,
        name: "speed-down",
        help: "Slower",
        keys: &["{"],
    },
    Spec {
        id: ActionId::SpeedUp,
        name: "speed-up",
        help: "Faster",
        keys: &["}"],
    },
    Spec {
        id: ActionId::SpeedReset,
        name: "speed-reset",
        help: "Normal speed",
        keys: &["backspace"],
    },
    Spec {
        id: ActionId::Precision,
        name: "precision",
        help: "Preview a position",
        keys: &["p"],
    },
    Spec {
        id: ActionId::VolumeUp,
        name: "volume-up",
        help: "Volume up",
        keys: &["k", "up"],
    },
    Spec {
        id: ActionId::VolumeDown,
        name: "volume-down",
        help: "Volume down",
        keys: &["j", "down"],
    },
    Spec {
        id: ActionId::Mute,
        name: "mute",
        help: "Mute",
        keys: &["m"],
    },
    Spec {
        id: ActionId::CycleAudio,
        name: "cycle-audio",
        help: "Next audio track",
        keys: &["a"],
    },
    Spec {
        id: ActionId::CycleSub,
        name: "cycle-sub",
        help: "Next subtitles",
        keys: &["s"],
    },
    Spec {
        id: ActionId::CycleSecond,
        name: "cycle-second",
        help: "Next second subtitles",
        keys: &["S"],
    },
    Spec {
        id: ActionId::HideSubs,
        name: "hide-subs",
        help: "Hide or show subtitles",
        keys: &["V"],
    },
    Spec {
        id: ActionId::SubDelayDown,
        name: "sub-delay-down",
        help: "Subtitles earlier",
        keys: &["z"],
    },
    Spec {
        id: ActionId::SubDelayUp,
        name: "sub-delay-up",
        help: "Subtitles later",
        keys: &["x"],
    },
    Spec {
        id: ActionId::UndoDelay,
        name: "undo-delay",
        help: "Undo a subtitle delay change",
        keys: &["u"],
    },
    Spec {
        id: ActionId::Dialogue,
        name: "dialogue",
        help: "Browse dialogue",
        keys: &["D"],
    },
    Spec {
        id: ActionId::Search,
        name: "search",
        help: "Search dialogue",
        keys: &["/"],
    },
    Spec {
        id: ActionId::MatchNext,
        name: "match-next",
        help: "Next match",
        keys: &["n"],
    },
    Spec {
        id: ActionId::MatchPrev,
        name: "match-prev",
        help: "Previous match",
        keys: &["N"],
    },
    Spec {
        id: ActionId::Replay,
        name: "replay",
        help: "Replay the spoken line",
        keys: &["r"],
    },
    Spec {
        id: ActionId::Mark,
        name: "mark",
        help: "Set a mark",
        keys: &["M"],
    },
    Spec {
        id: ActionId::Jump,
        name: "jump",
        help: "Go to a mark",
        keys: &["'"],
    },
    Spec {
        id: ActionId::Loop,
        name: "loop",
        help: "Set A, B, clear loop",
        keys: &["v"],
    },
    Spec {
        id: ActionId::Clip,
        name: "clip",
        help: "Cut a clip",
        keys: &["c"],
    },
    Spec {
        id: ActionId::Screenshot,
        name: "screenshot",
        help: "Save the picture",
        keys: &["w"],
    },
    Spec {
        id: ActionId::CopyTime,
        name: "copy-time",
        help: "Copy timestamp",
        keys: &["y"],
    },
    Spec {
        id: ActionId::CopyRange,
        name: "copy-range",
        help: "Copy loop range",
        keys: &["Y"],
    },
    Spec {
        id: ActionId::ChapterPrev,
        name: "chapter-prev",
        help: "Previous chapter",
        keys: &["["],
    },
    Spec {
        id: ActionId::ChapterNext,
        name: "chapter-next",
        help: "Next chapter",
        keys: &["]"],
    },
    Spec {
        id: ActionId::Previous,
        name: "previous",
        help: "Previous item",
        keys: &["<"],
    },
    Spec {
        id: ActionId::Next,
        name: "next",
        help: "Next item",
        keys: &[">"],
    },
    Spec {
        id: ActionId::Skip,
        name: "skip",
        help: "Skip this part",
        keys: &["tab"],
    },
    Spec {
        id: ActionId::Episodes,
        name: "episodes",
        help: "Playlist or episodes",
        keys: &["e"],
    },
    Spec {
        id: ActionId::Tracks,
        name: "tracks",
        help: "Audio and subtitles",
        keys: &["t"],
    },
    Spec {
        id: ActionId::Settings,
        name: "settings",
        help: "Settings",
        keys: &["o"],
    },
    Spec {
        id: ActionId::Stats,
        name: "stats",
        help: "Playback inspector",
        keys: &["i"],
    },
    Spec {
        id: ActionId::Help,
        name: "help",
        help: "Keys and commands",
        keys: &["?"],
    },
    Spec {
        id: ActionId::Command,
        name: "command",
        help: "Type a command",
        keys: &[":"],
    },
    Spec {
        id: ActionId::Repeat,
        name: "repeat",
        help: "Repeat the last command",
        keys: &["@"],
    },
    Spec {
        id: ActionId::FullTerminal,
        name: "full-terminal",
        help: "Toggle fill and fit",
        keys: &["f"],
    },
    Spec {
        id: ActionId::Back,
        name: "back",
        help: "Close a panel",
        keys: &["esc"],
    },
    Spec {
        id: ActionId::Quit,
        name: "quit",
        help: "Quit",
        keys: &["q"],
    },
];

impl ActionId {
    /// The part of the help screen it stands in.
    pub fn group(self) -> &'static str {
        use ActionId::*;
        match self {
            TogglePause | Beginning | End | Percent | JumpBack | JumpForward | SeekBack | SeekForward
            | SeekBackLong | SeekForwardLong | Frame | BackFrame | Precision | SpeedDown | SpeedUp | SpeedReset => {
                "Playback"
            }
            VolumeUp | VolumeDown | Mute | CycleAudio | CycleSub | CycleSecond | HideSubs | SubDelayDown
            | SubDelayUp | UndoDelay => "Sound and subtitles",
            Dialogue | Search | MatchNext | MatchPrev | Replay => "Dialogue",
            Mark | Jump | Loop | Clip | Screenshot | CopyTime | CopyRange => "Marks and loops",
            ChapterPrev | ChapterNext | Previous | Next | Skip | Episodes => "Chapters and playlist",
            Tracks | Settings | Stats | Help | Command | Repeat | FullTerminal | Back | Quit => "Panels and window",
        }
    }

    pub fn spec(self) -> &'static Spec {
        ACTIONS
            .iter()
            .find(|s| s.id == self)
            .expect("every ActionId has a registry entry (checked by a test)")
    }

    pub fn from_name(name: &str) -> Option<Self> {
        ACTIONS.iter().find(|s| s.name == name).map(|s| s.id)
    }
}

impl fmt::Display for ActionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.spec().name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn registry_is_complete_and_unique() {
        let names: HashSet<_> = ACTIONS.iter().map(|s| s.name).collect();
        assert_eq!(names.len(), ACTIONS.len());
        let ids: HashSet<_> = ACTIONS.iter().map(|s| s.id).collect();
        assert_eq!(ids.len(), ACTIONS.len());
        for s in ACTIONS {
            assert_eq!(ActionId::from_name(s.name), Some(s.id));
            assert_eq!(s.id.spec().name, s.name);
            assert!(
                GROUPS.contains(&s.id.group()),
                "{} is on no part of the help screen",
                s.name
            );
        }
    }

    #[test]
    fn default_keys_do_not_collide() {
        let mut seen = HashSet::new();
        for s in ACTIONS {
            for k in s.keys {
                assert!(seen.insert(*k), "{k} bound twice");
            }
        }
    }
}
