//! The text of one subtitle track: every row with its interval, in order.
//! A row's index is its identity until the track changes.

use serde::Deserialize;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Cue {
    pub start: f64,
    /// mpv leaves it out when the track does not say.
    #[serde(default)]
    pub end: f64,
    pub text: String,
    /// Put at a place of its own, or written as a row for every step it moves.
    #[serde(skip)]
    sign: bool,
}

/// How long a line counts as only begun.
pub const BEGUN: f64 = 0.5;

impl Cue {
    fn new(start: f64, end: f64, text: String) -> Self {
        Self {
            start,
            end,
            text,
            sign: false,
        }
    }

    fn long(&self) -> bool {
        self.end - self.start > 10.0
    }
}

/// Tells signs and watermarks from what somebody says.
pub struct Speech {
    /// The two lines that stay up longest, by their rows. One of them may be
    /// the row in question, and then the other one answers.
    last: [(f64, usize); 2],
    /// Those that came after all lines without a place are too many for signs:
    /// here what people say has a place as well.
    placed: bool,
}

impl Speech {
    /// `rows` are those that have begun, as far as the film has come.
    pub fn until<'a>(now: f64, rows: impl Iterator<Item = &'a Cue> + Clone) -> Self {
        let plain = rows.clone().filter(|c| !c.sign).count();
        let signs = rows.clone().filter(|c| c.sign);
        let mut last = [(f64::MIN, usize::MAX); 2];
        let spoken = |c: &Cue| !c.sign && (c.end <= now || !c.long());
        for (i, cue) in rows.enumerate().filter(|(_, c)| spoken(c)) {
            if cue.end > last[0].0 {
                last = [(cue.end, i), last[0]];
            } else if cue.end > last[1].0 {
                last[1] = (cue.end, i);
            }
        }
        let after = signs.filter(|c| c.start >= last[0].0).count();
        Speech {
            last,
            placed: after > plain,
        }
    }

    /// One without a place of its own is a watermark when it stays up while
    /// other lines come and go.
    pub fn has(&self, row: usize, cue: &Cue) -> bool {
        let (other, _) = self.last[usize::from(self.last[0].1 == row)];
        if cue.sign {
            return self.placed && other <= cue.start;
        }
        // Two speakers overlap for a moment only.
        !cue.long() || other <= cue.start + 2.0
    }
}

#[derive(Default)]
pub struct Transcript {
    cues: Vec<Cue>,
    /// Their texts in small letters, for the search.
    small: Vec<String>,
}

impl Transcript {
    /// Read SRT, WebVTT or ASS. Rows without a valid time or text are left out.
    pub fn parse(text: &str) -> Self {
        let mut cues = Vec::new();
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            if let Some(row) = line.strip_prefix("Dialogue:") {
                let mut fields = row.splitn(10, ',').skip(1);
                if let Some(start) = fields.next().and_then(timestamp)
                    && let Some(end) = fields.next().and_then(timestamp)
                    && let Some(body) = fields.nth(6)
                {
                    cues.push(Cue {
                        sign: body.contains("\\pos(") || body.contains("\\move("),
                        ..Cue::new(start, end, ass_text(body))
                    });
                }
            } else if let Some((start, rest)) = line.split_once("-->")
                && let Some(start) = timestamp(start)
                && let Some(end) = rest.split_whitespace().next().and_then(timestamp)
            {
                let body: Vec<_> = lines.by_ref().take_while(|l| !l.trim().is_empty()).collect();
                cues.push(Cue::new(start, end, tagged_text(&body.join(" "))));
            }
        }
        // A row that ends before it begins is never seen.
        cues.retain(|c: &Cue| c.end > c.start);
        Self::new(cues)
    }

    /// The rows mpv decoded itself, for files this module cannot decode.
    pub fn from_mpv(sub_lines: &str) -> Option<Self> {
        let t = Self::new(serde_json::from_str(sub_lines).ok()?);
        (!t.cues.is_empty()).then_some(t)
    }

    fn new(mut cues: Vec<Cue>) -> Self {
        for cue in &mut cues {
            let text = crate::text::clean(&cue.text);
            cue.text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        }
        cues.retain(|c| !c.text.is_empty() && c.start.is_finite() && c.end.is_finite());
        cues.sort_by(|a, b| a.start.total_cmp(&b.start));
        let cues = joined(cues);
        let small = cues.iter().map(|c| c.text.to_lowercase()).collect();
        Self { cues, small }
    }

    pub fn get(&self, row: usize) -> Option<&Cue> {
        self.cues.get(row)
    }

    /// The start of the line to hear again at `now`, `lines` of them back.
    /// One that has only begun is not heard yet, and rows that begin together
    /// are one line. Of the rows before `from` only one that is still up
    /// counts. None when they are too few.
    pub fn back(&self, now: f64, lines: usize, from: f64) -> Option<f64> {
        let mut starts: Vec<f64> = Vec::new();
        let begun = &self.cues[..self.cues.partition_point(|c| c.start <= now)];
        let speech = Speech::until(now, begun.iter());
        for (i, cue) in begun.iter().enumerate() {
            let apart = starts.last().is_none_or(|last| cue.start - last >= BEGUN);
            if apart && (cue.start >= from || cue.end > now) && speech.has(i, cue) {
                starts.push(cue.start);
            }
        }
        starts.pop_if(|last| now - *last < BEGUN);
        starts.len().checked_sub(lines).and_then(|i| starts.get(i)).copied()
    }

    /// What somebody says at `now`.
    pub fn spoken(&self, now: f64) -> Vec<&Cue> {
        let begun = &self.cues[..self.cues.partition_point(|c| c.start <= now)];
        let speech = Speech::until(now, begun.iter());
        let said = |(i, c): &(usize, &Cue)| c.end > now && speech.has(*i, c);
        begun.iter().enumerate().filter(said).map(|(_, c)| c).collect()
    }

    /// Where the first line starts.
    pub fn first(&self) -> Option<f64> {
        self.cues.first().map(|c| c.start)
    }

    /// Rows containing the query, in any letter case.
    pub fn find(&self, query: &str) -> Vec<usize> {
        let query = query.to_lowercase();
        let found = self.small.iter().enumerate().filter(|(_, text)| text.contains(&query));
        found.map(|(i, _)| i).collect()
    }
}

/// One text can come as several rows at once, a layer each, or as a row for
/// every step a sign moves, each beginning where the one before it ends.
/// Together they are one row.
fn joined(cues: Vec<Cue>) -> Vec<Cue> {
    let mut whole: Vec<Cue> = Vec::with_capacity(cues.len());
    let mut last: HashMap<String, usize> = HashMap::new();
    for cue in cues {
        let before = last.get(&cue.text).map(|&i| &mut whole[i]);
        let layer = |c: &Cue| cue.start == c.start || cue.start < c.end - 0.05;
        let step = |c: &Cue| cue.start <= c.end + 0.05 && cue.end - cue.start < BEGUN;
        // Somebody reads a sign aloud while it hangs there.
        let aloud = |c: &Cue| c.sign && !cue.sign && cue.start > c.start && cue.end - cue.start >= 0.2;
        if let Some(same) = before.filter(|c| (layer(c) || step(c)) && !aloud(c)) {
            // Nobody says a line in the time one step takes.
            same.sign |= cue.sign || !layer(same) && cue.end - cue.start < 0.2;
            same.end = same.end.max(cue.end);
        } else {
            last.insert(cue.text.clone(), whole.len());
            whole.push(cue);
        }
    }
    whole
}

/// UTF-8, or UTF-16 with a byte order mark, which is left out. mpv decodes anything older.
pub fn decode(bytes: Vec<u8>) -> Option<String> {
    let wide = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        let units = rest.as_chunks::<2>().0.iter().map(|b| unit(*b));
        char::decode_utf16(units).collect::<Result<String, _>>().ok()
    };
    match bytes.as_slice() {
        [0xff, 0xfe, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => wide(rest, u16::from_be_bytes),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8(rest.to_vec()).ok(),
        _ => String::from_utf8(bytes).ok(),
    }
}

fn timestamp(s: &str) -> Option<f64> {
    let mut time = 0.0;
    for field in s.trim().replace(',', ".").split(':') {
        if !field.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
            return None;
        }
        time = time * 60.0 + field.parse::<f64>().ok()?;
    }
    (time.is_finite() && time >= 0.0).then_some(time)
}

/// ASS text without override blocks and vector drawings.
fn ass_text(mut s: &str) -> String {
    let mut out = String::new();
    let mut drawing = false;
    while let Some((before, rest)) = s.split_once('{') {
        let Some((block, after)) = rest.split_once('}') else {
            break;
        };
        if !drawing {
            out.push_str(before);
        }
        for tag in block.split('\\').skip(1) {
            if let Some(level) = tag.strip_prefix('p').and_then(|n| n.trim().parse::<u32>().ok()) {
                drawing = level > 0;
            }
        }
        s = after;
    }
    if !drawing {
        out.push_str(s);
    }
    out.replace("\\N", " ").replace("\\n", " ").replace("\\h", " ")
}

/// SRT or WebVTT text without the tags those formats define. A lone angle
/// bracket or brace is something a person wrote.
fn tagged_text(mut s: &str) -> String {
    const TAGS: [&str; 11] = ["i", "b", "u", "s", "c", "v", "lang", "ruby", "rt", "font", "br"];
    let mut out = String::new();
    while let Some(at) = s.find(['<', '{']) {
        let (before, rest) = s.split_at(at);
        out.push_str(before);
        let close = if rest.starts_with('<') { '>' } else { '}' };
        // No tag is this long, and a search to the end for each bracket adds up.
        let near = rest.char_indices().take(256).find(|(_, c)| *c == close);
        let known = near.map(|(end, _)| end).filter(|&end| {
            let body = &rest[1..end];
            if close == '}' {
                return body.starts_with('\\');
            }
            let name = body.trim_start_matches('/');
            let name = name.split([' ', '.', '\t', '/']).next().unwrap_or("");
            TAGS.iter().any(|t| name.eq_ignore_ascii_case(t)) || body.contains(':') && timestamp(body).is_some()
        });
        if let Some(end) = known {
            s = &rest[end + 1..];
        } else {
            out.push_str(&rest[..1]);
            s = &rest[1..];
        }
    }
    out.push_str(s);
    for (entity, plain) in [
        // Converted from ASS, as mpv reads them too.
        ("\\N", " "),
        ("\\n", " "),
        ("\\h", " "),
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&nbsp;", " "),
        ("&lrm;", ""),
        ("&rlm;", ""),
        ("&amp;", "&"),
    ] {
        out = out.replace(entity, plain);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(t: &Transcript) -> Vec<(f64, f64, &str)> {
        t.cues.iter().map(|c| (c.start, c.end, c.text.as_str())).collect()
    }

    #[test]
    fn a_sign_in_a_silence_is_not_the_line_before() {
        let at = |x: &str, start: f64, end: f64, sign| Cue {
            sign,
            ..Cue::new(start, end, x.into())
        };
        let t = Transcript::new(vec![
            at("Where is she?", 2., 4., false),
            at("TOKYO STATION", 10., 14., true),
        ]);
        assert_eq!(t.back(12., 1, f64::MIN), Some(2.));
        // Here everybody has a place, but for the one who made the captions.
        let row = |i: usize| at(&i.to_string(), i as f64 * 5., i as f64 * 5. + 2., i > 0);
        let t = Transcript::new((0..6).map(row).collect());
        assert_eq!(t.back(18., 1, f64::MIN), Some(15.));
        assert_eq!(t.back(18., 2, f64::MIN), Some(10.));
        // Said twice in a breath, and then somebody else speaks.
        let t = Transcript::new(vec![
            at("No!", 5., 5.4, false),
            at("No!", 5.4, 5.8, false),
            at("Yes.", 7., 8., false),
        ]);
        assert_eq!(t.back(7.2, 1, f64::MIN), Some(5.));
    }

    #[test]
    fn speech_among_very_many_rows_is_found_in_one_go() {
        let row = |i: usize| Cue {
            sign: i % 3 == 0,
            ..Cue::new(0.5 + i as f64 / 1e6, 100.0, format!("Line {i}"))
        };
        let t = Transcript::new((0..150_000).map(row).collect());
        let start = std::time::Instant::now();
        t.back(60.0, 1, f64::MIN);
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn signs_are_told_from_speech_as_by_looking_at_every_pair() {
        // Any numbers will do, as long as they are the same each time.
        let mut state = 7u64;
        let mut some = |below: u64| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (state >> 33) % below
        };
        for _ in 0..500 {
            let count = some(7);
            let cue = |i| {
                let start = some(40) as f64 / 2.0;
                let end = start + 0.5 + some(30) as f64 / 2.0;
                Cue {
                    sign: some(4) == 0,
                    ..Cue::new(start, end, format!("{i}"))
                }
            };
            let cues: Vec<Cue> = (0..count).map(cue).collect();
            let now = some(60) as f64 / 2.0;
            let speech = Speech::until(now, cues.iter());
            for (i, cue) in cues.iter().enumerate() {
                let beside = |other: &Cue| {
                    let apart = if cue.sign { 0.0 } else { 2.0 };
                    (cue.sign || cue.long())
                        && !other.sign
                        && other.end > cue.start + apart
                        && (other.end <= now || !other.long())
                };
                let mut sign = cues.iter().enumerate().any(|(j, other)| j != i && beside(other));
                if cue.sign {
                    let spoken = |c: &&Cue| !c.sign && (c.end <= now || !c.long());
                    let last = cues.iter().filter(spoken).map(|c| c.end).fold(f64::MIN, f64::max);
                    let after = cues.iter().filter(|c| c.sign && c.start >= last).count();
                    sign |= after <= cues.iter().filter(|c| !c.sign).count();
                }
                assert_eq!(speech.has(i, cue), !sign);
            }
        }
    }

    #[test]
    fn a_line_is_heard_again_from_where_it_starts() {
        let cue = |start: f64, end: f64| Cue::new(start, end, format!("{start}"));
        // Two rows of one line, a line that overlaps the next, and a silence.
        let t = Transcript::new(vec![
            cue(3., 8.),
            cue(3.1, 5.),
            cue(8.25, 12.),
            cue(10., 13.),
            cue(20., 21.),
        ]);
        let all = f64::MIN;
        for (now, lines, want) in [
            (2.0, 1, None),
            (3.2, 1, None),
            (5.0, 1, Some(3.0)),
            (5.0, 2, None),
            (8.4, 1, Some(3.0)),
            (9.0, 1, Some(8.25)),
            (10.2, 1, Some(8.25)),
            (11.0, 1, Some(10.0)),
            (11.0, 3, Some(3.0)),
            (15.0, 1, Some(10.0)),
            (15.0, 2, Some(8.25)),
        ] {
            assert_eq!(t.back(now, lines, all), want, "{lines} back at {now}");
        }
        // The film went on from 11, so what was before is not sure to be all
        // there was. The lines still up are known.
        assert_eq!(t.back(12.5, 1, 11.0), Some(10.0));
        assert_eq!(t.back(12.5, 2, 11.0), None);
        assert_eq!(t.back(15.0, 1, 11.0), None);
        assert_eq!(t.back(20.8, 1, 11.0), Some(20.0));
    }

    #[test]
    fn a_sign_is_not_the_line_to_hear_again() {
        let row = |start: f64, end: f64, text: &str| Cue::new(start, end, text.into());
        let mut cues = vec![
            row(3., 5., "Come in"),
            row(8., 14., "Where is she?"),
            row(20., 80., "HARBOUR"),
            row(30., 32., "Gone"),
        ];
        // A sign that moves for four seconds, one row for each picture.
        cues.extend(
            (0..100)
                .map(|i| f64::from(i) / 25.0 + 9.0)
                .map(|t| row(t, t + 0.04, "TOLL")),
        );
        let t = Transcript::new(cues);
        let texts: Vec<&str> = rows(&t).iter().map(|r| r.2).collect();
        assert_eq!(texts, ["Come in", "Where is she?", "TOLL", "HARBOUR", "Gone"]);
        for (now, lines, want) in [(12.0, 1, 8.0), (12.0, 2, 3.0), (40.0, 1, 30.0), (40.0, 2, 8.0)] {
            assert_eq!(t.back(now, lines, f64::MIN), Some(want), "{lines} back at {now}");
        }
        // Neither is what a file puts at a place of its own, in two layers.
        let placed = |layer: u8, tag: &str, text: &str, from: &str, to: &str| {
            format!("Dialogue: {layer},{from},{to},Default,,0,0,0,,{tag}{text}\n")
        };
        let t = Transcript::parse(
            &[
                placed(0, "", "Where is she?", "0:00:08.00", "0:00:14.00"),
                placed(0, "{\\move(1,2,3,4)}", "TOLL", "0:00:09.00", "0:00:13.00"),
                placed(1, "{\\move(1,2,3,4)}", "TOLL", "0:00:09.00", "0:00:13.00"),
            ]
            .concat(),
        );
        assert_eq!(rows(&t), [(8., 14., "Where is she?"), (9., 13., "TOLL")]);
        assert_eq!(t.back(12.0, 1, f64::MIN), Some(8.0));
        // Somebody who says a thing twice is heard twice.
        let twice = Transcript::new(vec![row(1., 2., "No!"), row(2., 3., "No!")]);
        assert_eq!(rows(&twice).len(), 2);
    }

    #[test]
    fn ass_breaks_in_srt_and_loose_brackets_read_as_text() {
        assert_eq!(tagged_text("Meet me\\Nat the\\hstation"), "Meet me at the station");
        assert_eq!(tagged_text(&"<".repeat(200_000)).len(), 200_000);
    }

    #[test]
    fn formats_share_one_ordered_list() {
        let t = Transcript::parse(
            "WEBVTT\n\n00:03.200 --> 00:04.000 line:90%\n<i>Who</i>\nare you?\n\n2\n00:00:06,500 --> 00:00:09,000\n{\\an8}<font color=\"red\">Who are you?</font>\n\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\i1}WHO\\Nare you?",
        );
        assert_eq!(
            rows(&t),
            [
                (1.0, 2.0, "WHO are you?"),
                (3.2, 4.0, "Who are you?"),
                (6.5, 9.0, "Who are you?")
            ]
        );
        assert_eq!(t.find("WHO are"), [0, 1, 2]);
    }

    #[test]
    fn brackets_that_are_not_tags_stay() {
        for (raw, text) in [
            ("If 2 < 3 then 4 > 1", "If 2 < 3 then 4 > 1"),
            ("<v Ana>Hi <00:01.500>there</v>", "Hi there"),
            ("a {note} &lt;b&gt; &amp;lt;", "a {note} <b> &lt;"),
            ("<3 you", "<3 you"),
        ] {
            assert_eq!(tagged_text(raw), text);
        }
    }

    #[test]
    fn simultaneous_rows_stay_and_typeset_repeats_merge() {
        let row = |a: &str, b: &str, text: &str| format!("Dialogue: 0,0:00:0{a},0:00:0{b},S,,0,0,0,,{text}\n");
        let t = Transcript::parse(
            &[
                row("1.00", "1.04", "{\\pos(1,2)}EXIT"),
                row("1.00", "1.04", "{\\bord3}EXIT"),
                row("1.04", "1.08", "{\\pos(1,3)}EXIT"),
                row("1.00", "3.00", "Mind the gap"),
                row("1.00", "3.00", "{\\p1}m 0 0 l 10 0{\\p0}"),
                row("5.00", "6.00", "EXIT"),
            ]
            .concat(),
        );
        assert_eq!(
            rows(&t),
            [(1.0, 1.08, "EXIT"), (1.0, 3.0, "Mind the gap"), (5.0, 6.0, "EXIT")]
        );
    }

    #[test]
    fn byte_order_marks_choose_the_encoding() {
        assert_eq!(decode(b"\xff\xfeH\0i\0".to_vec()).as_deref(), Some("Hi"));
        assert_eq!(decode(b"\xfe\xff\0H\0i".to_vec()).as_deref(), Some("Hi"));
        assert_eq!(decode("Café".into()).as_deref(), Some("Café"));
        assert_eq!(decode(b"Caf\xe9".to_vec()), None);
    }

    #[test]
    fn mpv_lines_become_rows() {
        let t = Transcript::from_mpv(r#"[{"text":"Café\nau lait","start":1,"end":4}]"#).unwrap();
        assert_eq!(rows(&t), [(1.0, 4.0, "Café au lait")]);
        assert!(Transcript::from_mpv("[]").is_none());
    }

    #[test]
    fn a_mark_at_the_front_and_rows_without_a_length_do_no_harm() {
        let text = decode(b"\xef\xbb\xbf00:00:01,000 --> 00:00:02,000\nFirst\n".to_vec()).unwrap();
        assert_eq!(Transcript::parse(&text).get(0).unwrap().text, "First");
        let rows = "00:00:05,000 --> 00:00:04,000\nBack\n\n00:00:06,000 --> 00:00:06,000\nNone\n\n\
                    00:-1:07,000 --> 00:00:08,000\nMinus\n\n1e1 --> 00:00:12,000\nPower\n\n00:00:09.5 --> 00:00:10\nGood\n";
        let t = Transcript::parse(rows);
        assert_eq!((t.cues.len(), &*t.cues[0].text), (1, "Good"));
        // mpv says no end where the track says none.
        assert!(Transcript::from_mpv(r#"[{"start":1,"text":"open"}]"#).is_some());
    }

    #[test]
    fn a_sign_somebody_reads_aloud_is_a_line_too() {
        let t = Transcript::parse(
            "Dialogue: 0,0:00:01.00,0:00:09.00,D,,0,0,0,,{\\pos(1,1)}Closed\n\
             Dialogue: 0,0:00:02.00,0:00:03.00,D,,0,0,0,,A shop\n\
             Dialogue: 0,0:00:04.00,0:00:05.00,D,,0,0,0,,Closed\n",
        );
        assert_eq!(t.cues.len(), 3);
        assert_eq!(t.back(6.0, 1, f64::MIN), Some(4.0));
        assert_eq!(t.find("CLOSED"), [0, 2]);
    }

    #[test]
    fn made_up_captions_have_rows_in_order_with_words_in_them() {
        let seeds = [
            "1\n00:00:03,000 --> 00:00:08,000\nMeet me <i>there</i>\n\n2\n00:00:08,250 --> 00:00:10,000\nIf 2 < 3\n",
            "WEBVTT\n\nNOTE x\n\n00:01.000 --> 00:02.500 line:0\n<v Ann>Hello &amp; bye\n",
            "[Events]\nDialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,{\\pos(1,2)}One\\NTwo\nDialogue: 0,0:00:01.50,0:00:09.00,D,,0,0,0,,Three",
        ];
        let words = [
            "-->",
            "\n\n",
            "{",
            "}",
            "<",
            ">",
            "&",
            "\\N",
            "Dialogue:",
            ",",
            "99:99:99",
            "-1",
            "1e308",
            "NaN",
            "\x1b[2J",
            "\u{202e}",
        ];
        crate::fuzz::written(4000, &seeds, &words, |text, dice| {
            let t = Transcript::parse(text);
            for cue in &t.cues {
                assert!(
                    cue.start.is_finite() && cue.end.is_finite() && cue.start < cue.end,
                    "{cue:?}"
                );
                assert!(!cue.text.is_empty() && !cue.text.contains(char::is_control), "{cue:?}");
            }
            assert!(t.cues.is_sorted_by(|a, b| a.start <= b.start));
            let now = dice.below(12_000) as f64 / 1000.0;
            assert!(t.spoken(now).iter().all(|c| c.start <= now && now < c.end));
            assert!(
                t.back(now, 1 + dice.below(3), f64::MIN)
                    .is_none_or(|start| start <= now)
            );
        });
    }
}
