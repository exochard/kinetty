//! Per-file navigation. Read the selected text track only when a search runs.
use crate::cues::{Cue, Transcript};
use std::collections::BTreeMap;

#[derive(Default)]
pub struct Navigation {
    pub jumps: crate::timeline::Jumps,
    pub prefix: Option<Prefix>,
    pub marks: BTreeMap<char, f64>,
    pub changed: BTreeMap<char, f64>,
    pub mark_pending: Option<bool>,
    /// Transcript rows the filter kept, in time order.
    pub matches: Vec<usize>,
    pub query: String,
    pub track: Option<crate::dialogue::Source>,
    pub transcript: Transcript,
    /// From where to where the film ran without a gap. mpv has read every
    /// line in between.
    pub heard: (f64, f64),
    pub loop_start: Option<f64>,
    pub loop_end: Option<f64>,
}

pub enum Prefix {
    Count(u32),
    Beginning,
    Repeat,
}

impl Navigation {
    /// The film plays on to `t`.
    pub fn plays(&mut self, t: f64) {
        // A seek tells its time before it lands.
        if t > self.heard.1 && t < self.heard.1 + 2.0 {
            self.heard.1 = t;
        }
    }

    /// The film goes on from `t` after a seek.
    pub fn lands(&mut self, t: f64) {
        if t < self.heard.0 || t > self.heard.1 {
            self.heard = (t, t);
        }
    }

    pub fn filter(&mut self, query: &str) {
        self.query = query.trim().to_owned();
        self.matches = self.transcript.find(&self.query);
    }

    /// The cue behind an entry of the filtered list.
    pub fn cue(&self, entry: usize) -> Option<&Cue> {
        self.transcript.get(*self.matches.get(entry)?)
    }

    fn starts_before(&self, limit: impl Fn(f64) -> bool) -> usize {
        self.matches
            .partition_point(|&row| self.transcript.get(row).is_some_and(|c| limit(c.start)))
    }

    /// The entry spoken at `now`. In a silence, the next one.
    pub fn nearest(&self, now: f64) -> usize {
        let after = self.starts_before(|t| t <= now);
        // A sign or a watermark stays up while other lines come and go. It is
        // not what someone is saying.
        let long = |c: &Cue| c.end - c.start > 10.0;
        // Two speakers overlap for a moment only.
        let beside = |c: &Cue, other: &Cue| other.end > c.start + 2.0 && (other.end <= now || !long(other));
        let sign = |i: usize, c: &Cue| {
            long(c) && (0..after).any(|j| j != i && self.cue(j).is_some_and(|other| beside(c, other)))
        };
        let spoken = |i: &usize| self.cue(*i).is_some_and(|c| c.end > now && !sign(*i, c));
        let Some(last) = (0..after).rev().find(spoken) else {
            return after.min(self.matches.len().saturating_sub(1));
        };
        // Rows that begin together read from the first.
        let start = self.cue(last).map(|c| c.start);
        (0..=last)
            .rev()
            .take_while(|&i| self.cue(i).map(|c| c.start) == start)
            .filter(spoken)
            .last()
            .unwrap_or(last)
    }

    /// The next entry that begins at another time, wrapping at the ends.
    pub fn next(&self, now: f64, backwards: bool) -> Option<(usize, f64)> {
        let n = self.matches.len();
        if n == 0 {
            return None;
        }
        let i = if backwards {
            self.starts_before(|t| t < now).checked_sub(1).unwrap_or(n - 1)
        } else {
            self.starts_before(|t| t <= now) % n
        };
        Some((i, self.cue(i)?.start))
    }
}

#[derive(Default)]
pub struct History {
    pub entries: Vec<String>,
    cursor: Option<usize>,
    draft: String,
}

impl History {
    pub fn reset(&mut self) {
        self.cursor = None;
    }
    pub fn record(&mut self, line: String) {
        self.reset();
        if self.entries.last() != Some(&line) {
            self.entries.push(line);
        }
    }
    pub fn search_back(&mut self, line: &str) -> String {
        if self
            .cursor
            .and_then(|i| self.entries.get(i))
            .is_none_or(|entry| entry != line)
        {
            self.draft = line.into();
            self.cursor = None;
        }
        let end = self.cursor.unwrap_or(self.entries.len());
        if let Some(i) = self.entries[..end].iter().rposition(|s| s.contains(&self.draft)) {
            self.cursor = Some(i);
            self.entries[i].clone()
        } else {
            line.into()
        }
    }

    pub fn recall(&mut self, draft: &str, older: bool) -> String {
        if self.cursor.is_none() {
            self.draft = draft.into();
        }
        let n = self.entries.len();
        let i = self.cursor.unwrap_or(n);
        let at = if older { i.saturating_sub(1) } else { (i + 1).min(n) };
        self.cursor = (at < n).then_some(at);
        self.entries.get(at).unwrap_or(&self.draft).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn nav(query: &str) -> Navigation {
        let mut nav = Navigation {
            transcript: Transcript::parse(
                "1\n00:00:03,000 --> 00:00:08,000\nMeet me\n\n2\n00:00:03,000 --> 00:00:05,000\nPLATFORM\n\n3\n00:00:08,250 --> 00:00:10,000\nTake the train\n\n4\n00:00:15,000 --> 00:00:16,000\nMeet again\n",
            ),
            ..Default::default()
        };
        nav.filter(query);
        nav
    }

    #[test]
    fn what_was_heard_ends_where_the_film_jumped() {
        let mut nav = Navigation::default();
        for t in 0..=20 {
            nav.plays(f64::from(t) / 2.0);
        }
        assert_eq!(nav.heard, (0.0, 10.0));
        // Back into it, and on.
        nav.lands(4.0);
        nav.plays(4.5);
        assert_eq!(nav.heard, (0.0, 10.0));
        // A seek tells its time before it lands.
        nav.plays(60.0);
        nav.lands(60.0);
        nav.plays(61.0);
        assert_eq!(nav.heard, (60.0, 61.0));
    }

    #[test]
    fn focus_follows_the_spoken_line_then_the_next_one() {
        let nav = nav("");
        // 0 and 1 start together; 1 ends first. 2 begins at 8.25.
        for (now, entry) in [(0.0, 0), (3.167, 0), (6.0, 0), (8.1, 2), (9.0, 2), (12.0, 3), (20.0, 3)] {
            assert_eq!(nav.nearest(now), entry, "at {now}");
        }
        assert_eq!(super::Navigation::default().nearest(1.0), 0);
    }

    #[test]
    fn a_sign_that_begins_inside_a_line_takes_no_focus() {
        let mut nav = nav("");
        nav.transcript = Transcript::parse(
            "1\n00:00:10,000 --> 00:00:14,000\nWait here\n\n2\n00:00:11,000 --> 00:00:40,000\nCENTRAL STATION\n\n3\n00:00:16,000 --> 00:00:18,000\nComing\n",
        );
        nav.filter("");
        for (now, entry) in [(10.5, 0), (12.0, 0), (15.0, 2), (17.0, 2)] {
            assert_eq!(nav.nearest(now), entry, "at {now}");
        }
        // A long narration that cuts in on the line before is still speech.
        nav.transcript = Transcript::parse(
            "1\n00:00:08,000 --> 00:00:11,500\nWait\n\n2\n00:00:10,000 --> 00:00:22,000\nIt was a long winter\n",
        );
        nav.filter("");
        assert_eq!(nav.nearest(15.0), 1);
    }

    #[test]
    fn matches_step_by_time_and_wrap() {
        let nav = nav("MEET");
        assert_eq!(nav.next(3.0, false), Some((1, 15.0)));
        assert_eq!(nav.next(15.0, false), Some((0, 3.0)));
        assert_eq!(nav.next(3.0, true), Some((1, 15.0)));
        assert_eq!(self::nav("nobody").next(1.0, false), None);
    }

    #[test]
    fn history_search_keeps_the_query_until_edited() {
        let mut h = History::default();
        for line in ["set vol=30", "pause", "vol 50"] {
            h.record(line.into());
        }
        assert_eq!(h.search_back("vol"), "vol 50");
        assert_eq!(h.search_back("vol 50"), "set vol=30");
        assert_eq!(h.search_back("aus"), "pause");
        assert_eq!(h.search_back("missing"), "missing");
    }
    #[test]
    fn history_preserves_draft() {
        let mut h = History::default();
        h.record("pause".into());
        assert_eq!(h.recall("see", true), "pause");
        assert_eq!(h.recall("pause", false), "see");
    }
}
