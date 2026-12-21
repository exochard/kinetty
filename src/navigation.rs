//! Per-file navigation. Read the selected text track only when a search runs.
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Default)]
pub struct Navigation {
    pub jumps: crate::timeline::Jumps,
    pub prefix: Option<Prefix>,
    pub marks: BTreeMap<char, f64>,
    pub changed: BTreeMap<char, f64>,
    pub mark_pending: Option<bool>,
    pub matches: Vec<f64>,
    pub query: String,
    pub track: String,
    pub transcript: Transcript,
    pub loop_start: Option<f64>,
    pub looping: bool,
}

pub enum Prefix {
    Count(u32),
    Beginning,
    Repeat,
}

impl Navigation {
    pub fn search(&mut self, path: &str, query: &str) -> Result<(), String> {
        self.matches.clear();
        self.query = query.trim().to_lowercase();
        if self.query.is_empty() || !Path::new(path).is_file() {
            return Err("Select a local VTT, SRT or ASS subtitle track".into());
        }
        let modified = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if self.track != path || modified.is_none() || self.transcript.modified != modified {
            let text = std::fs::read_to_string(path).map_err(|_| "Cannot read this subtitle track")?;
            self.transcript = Transcript::parse(&text);
            self.transcript.modified = modified;
            self.track = path.into();
        }
        self.matches = self.transcript.find(&self.query);
        if self.matches.is_empty() {
            return Err("No matching dialogue".into());
        }
        Ok(())
    }

    pub fn next(&self, now: f64, backwards: bool) -> Option<(usize, f64)> {
        let n = self.matches.len();
        if n == 0 {
            return None;
        }
        let i = if backwards {
            self.matches
                .partition_point(|&t| t < now)
                .checked_sub(1)
                .unwrap_or(n - 1)
        } else {
            self.matches.partition_point(|&t| t <= now) % n
        };
        Some((i + 1, self.matches[i]))
    }
}

fn timestamp(s: &str) -> Option<f64> {
    let mut time = 0.0;
    for field in s.trim().replace(',', ".").split(':') {
        time = time * 60.0 + field.parse::<f64>().ok()?;
    }
    (time.is_finite() && time >= 0.0).then_some(time)
}

fn plain(text: &str) -> String {
    let mut end = None;
    text.chars()
        .filter(|&c| {
            if let Some(close) = end {
                if c == close {
                    end = None;
                }
                return false;
            }
            end = match c {
                '<' => Some('>'),
                '{' => Some('}'),
                _ => None,
            };
            end.is_none()
        })
        .collect::<String>()
        .replace("\\N", " ")
        .to_lowercase()
}

struct Cue {
    start: f64,
    text: String,
}

#[derive(Default)]
pub struct Transcript {
    modified: Option<std::time::SystemTime>,
    cues: Vec<Cue>,
}

impl Transcript {
    fn parse(text: &str) -> Self {
        let mut cues = Vec::new();
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            if let Some(row) = line.strip_prefix("Dialogue:") {
                let mut fields = row.splitn(10, ',');
                if let Some(start) = fields.nth(1).and_then(timestamp)
                    && let Some(body) = fields.nth(7)
                {
                    cues.push(Cue {
                        start,
                        text: plain(body),
                    });
                }
            } else if let Some((start, _)) = line.split_once("-->")
                && let Some(start) = timestamp(start)
            {
                let body = lines
                    .by_ref()
                    .take_while(|l| !l.trim().is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                cues.push(Cue {
                    start,
                    text: plain(&body),
                });
            }
        }
        cues.sort_by(|a, b| a.start.total_cmp(&b.start));
        Self { cues, modified: None }
    }

    fn find(&self, query: &str) -> Vec<f64> {
        let mut hits: Vec<_> = self
            .cues
            .iter()
            .filter(|cue| cue.text.contains(query))
            .map(|cue| cue.start)
            .collect();
        hits.dedup();
        hits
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
    #[test]
    fn search_timed_text_and_wrap() {
        let text = "WEBVTT\n\n00:03.200 --> 00:04.000\n<i>Who</i>\nare you?\n\n2\n00:00:06,500 --> 00:00:09,000\nWho are you?\n\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\i1}WHO\\Nare you?";
        let hits = Transcript::parse(text).find("who are you");
        assert_eq!(hits, [1.0, 3.2, 6.5]);
        let nav = Navigation {
            matches: hits,
            ..Default::default()
        };
        assert_eq!(nav.next(6.5, false), Some((1, 1.0)));
        assert_eq!(nav.next(1.0, true), Some((3, 6.5)));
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
