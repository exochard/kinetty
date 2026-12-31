//! Openings, endings and other parts to skip.

use super::{ActiveSkip, App, Tone};
use crate::config::Controls;
use crate::session::Skip;
use crate::ui;

/// Words that mark a chapter as a skippable part.
fn skip_kind(title: &str) -> Option<&'static str> {
    let title = title.to_lowercase();
    let words: Vec<&str> = title
        .split(|c: char| !c.is_alphanumeric() && !matches!(c, '\'' | '’'))
        // `OP2` is one as well.
        .map(|word| word.trim_end_matches(|c: char| c.is_ascii_digit()))
        .filter(|word| !word.is_empty())
        .collect();
    let has = |names: &[&str]| {
        names.iter().any(|name| {
            let name: Vec<&str> = name.split(' ').collect();
            words.windows(name.len()).any(|part| part == name)
        })
    };
    if has(&["opening", "op", "intro", "openingsong"]) {
        Some("opening")
    } else if has(&["ending", "ed", "credits", "outro"]) {
        Some("ending")
    } else if has(&["recap"]) {
        Some("recap")
    } else if has(&["preview", "next episode"]) {
        Some("preview")
    } else {
        None
    }
}

fn skip_label(kind: &str, label: &str) -> String {
    let label = crate::text::clean(label);
    let label = label.trim();
    if label.is_empty() || label.eq_ignore_ascii_case(kind) {
        format!("Skip {}", crate::text::clean(kind))
    } else if label
        .split_whitespace()
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case("skip"))
    {
        label.to_owned()
    } else {
        format!("Skip {label}")
    }
}

impl App {
    /// All skip ranges: from the caller, then from chapter titles.
    pub fn skip_ranges(&self) -> Vec<Skip> {
        let mut out = self.ctx.skips.clone();
        if out.is_empty() {
            let chapters = self.chapters();
            for (i, c) in chapters.iter().enumerate() {
                let Some(kind) = skip_kind(&c.title) else { continue };
                let end = chapters.get(i + 1).map(|n| n.time).or(self.media.duration);
                if let Some(end) = end.filter(|e| *e > c.time) {
                    out.push(Skip {
                        kind: kind.into(),
                        start: c.time,
                        end,
                        label: String::new(),
                    });
                }
            }
        }
        out
    }

    pub fn active_skip(&self) -> Option<ActiveSkip> {
        let t = self.media.time?;
        self.skip_ranges()
            .iter()
            .enumerate()
            .find(|(_, s)| t >= s.start && t < s.end - 0.5)
            .map(|(index, s)| ActiveSkip {
                index,
                label: skip_label(&s.kind, &s.label),
                end: s.end,
            })
    }

    /// Where a part begins that can be skipped, the controls come up with
    /// the key for it. Without one a message has the words.
    pub(super) fn offer_skip(&mut self) -> bool {
        let Some([offer, _]) = ui::skip_offer(self) else {
            return false;
        };
        self.reveal();
        if self.settings.ui.controls == Controls::Hidden {
            self.say(Tone::Info, offer);
            self.offer_stands = self.ui.message.as_ref().map(|m| m.until);
        }
        true
    }

    /// Whether ranges of this kind are skipped without asking.
    pub fn auto_skips(&self, kind: &str) -> bool {
        self.ctx.auto_skip.iter().any(|k| k == kind) || self.settings.playback.auto_skip.iter().any(|k| k == kind)
    }

    pub(super) fn skip(&mut self) {
        match self.active_skip() {
            Some(a) => {
                if let Some(s) = self.skipped.get_mut(a.index) {
                    *s = true;
                }
                self.seek_to(a.end);
            }
            None => self.say(Tone::Info, "Nothing to skip here"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_actions_keep_custom_titles_and_one_verb() {
        assert_eq!(skip_label("ending", "Ending"), "Skip ending");
        assert_eq!(skip_label("opening", ""), "Skip opening");
        assert_eq!(skip_label("opening", "Skip intro"), "Skip intro");
        assert_eq!(skip_label("recap", "Last week"), "Skip Last week");
    }

    #[test]
    fn chapter_titles_become_skip_kinds() {
        assert_eq!(skip_kind("Opening"), Some("opening"));
        assert_eq!(skip_kind("OP"), Some("opening"));
        for (title, kind) in [
            ("Chapter 2 OP2", Some("opening")),
            ("[ED] Song", Some("ending")),
            ("Next Episode: Fire", Some("preview")),
            ("Grand Opera", None),
            ("The Options", None),
            ("Special Edition", None),
            ("Edward's Cut", None),
            ("Meet Ed's Friends", None),
        ] {
            assert_eq!(skip_kind(title), kind, "{title}");
        }
        assert_eq!(skip_kind("Ending Credits"), Some("ending"));
        assert_eq!(skip_kind("Part A"), None);
        assert_eq!(skip_kind("Episode"), None);
    }
}
