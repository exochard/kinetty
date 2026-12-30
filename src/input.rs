//! What the terminal sends: keys, the mouse, pastes, and its own answers.
//!
//! crossterm's reader drops answers it did not ask for, and the player times
//! its pictures by them (see `link.rs`). Its event types stay in use.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Input {
    Event(Event),
    /// The answer to the graphics query with this id: everything sent before
    /// the query has been read.
    Read(u32),
}

/// What to do with the bytes at the front of the buffer.
enum Step {
    /// This many bytes made this input, or nothing the player knows.
    Take(usize, Option<Input>),
    /// The rest has not arrived.
    More,
}

/// Longer than any answer or key; pastes have no limit.
const LONGEST: usize = 4096;
const PASTE: &[u8] = b"\x1b[200~";
const PASTED: &[u8] = b"\x1b[201~";

/// How long an escape byte may wait for the rest of a sequence before it is the
/// Escape key. Over a network the two can come apart.
const ESCAPE: Duration = Duration::from_millis(40);
/// The same for what begins any other sequence.
const SEQUENCE: Duration = Duration::from_secs(1);
/// The same for answers and mouse reports, which nobody types. A link can stall
/// inside one, and taken for keys the rest would act.
const ANSWER: Duration = Duration::from_secs(10);
/// What came of a paste is handed over when nothing followed for this long.
const PAUSE: Duration = Duration::from_secs(3);

#[derive(Default)]
pub struct Decoder {
    held: Vec<u8>,
    /// Bytes of an unfinished paste without its end in them.
    searched: usize,
    /// An escape byte was handed over as the Escape key.
    escaped: bool,
    /// A paste was handed over before its end came. What follows still belongs
    /// to it, until the end does, or a key that no paste holds.
    open: bool,
}

impl Decoder {
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<Input>) {
        // A link can come to a stop right behind the escape byte. What nobody
        // types so fast is the rest of that sequence, late.
        let torn = [b"_G".as_slice(), b"[<", &PASTE[1..]]
            .iter()
            .any(|rest| bytes.starts_with(rest));
        if std::mem::take(&mut self.escaped) && torn {
            self.held.push(0x1b);
        }
        // A Ctrl-C of its own gets through whatever has begun.
        if bytes == [3] && (self.open || !self.held.is_empty()) {
            self.give_up(out);
            self.open = false;
        }
        self.held.extend_from_slice(bytes);
        self.decode(out);
    }

    /// How long to wait for the end of something that began, an escape byte
    /// included.
    pub fn patience(&self) -> Option<Duration> {
        match self.held.as_slice() {
            [] => None,
            paste if paste.starts_with(PASTE) => Some(PAUSE),
            [0x1b] if self.open => Some(SEQUENCE),
            [0x1b, b'[' | b']' | b'_' | b'P' | b'O'] => Some(SEQUENCE),
            [0x1b, b'_', b'G', ..] | [0x1b, b'[', b'<', ..] => Some(ANSWER),
            [0x1b] | [0x1b, _] => Some(ESCAPE),
            _ => Some(SEQUENCE),
        }
    }

    /// Nothing followed: what is held was a key, the paste so far, or the start
    /// of nothing.
    pub fn give_up(&mut self, out: &mut Vec<Input>) {
        self.searched = 0;
        let input = match self.held.as_slice() {
            paste if paste.starts_with(PASTE) => {
                self.open = true;
                Some(pasted(&paste[PASTE.len()..]))
            }
            [0x1b] => {
                self.escaped = true;
                self.open = false;
                Some(key(KeyCode::Esc, KeyModifiers::NONE))
            }
            [0x1b, _] => match with_alt(&self.held) {
                Step::Take(_, input) => input,
                Step::More => None,
            },
            _ => None,
        };
        self.held.clear();
        out.extend(input);
    }

    fn decode(&mut self, out: &mut Vec<Input>) {
        let mut at = 0;
        while at < self.held.len() {
            if self.held[at..].starts_with(PASTE) {
                let text = at + PASTE.len();
                let Some(end) = self.paste_end(text, out) else { break };
                out.push(pasted(&self.held[text..end]));
                self.searched = 0;
                at = end + PASTED.len();
                continue;
            }
            let rest = &self.held[at..];
            if self.open {
                let text = rest.iter().position(|&b| b == 0x1b).unwrap_or(rest.len());
                if text > 0 {
                    out.push(pasted(&rest[..text]));
                    at += text;
                    continue;
                }
                if rest.starts_with(PASTED) {
                    self.open = false;
                    at += PASTED.len();
                    continue;
                }
            }
            match step(rest) {
                Step::Take(n, input) => {
                    self.open &= matches!(input, Some(Input::Read(_)));
                    out.extend(input);
                    at += n;
                }
                Step::More => break,
            }
        }
        self.held.drain(..at);
        if self.held.len() > LONGEST && !self.held.starts_with(PASTE) {
            self.held.clear();
        }
    }

    /// Where the paste ends whose text starts at `text`. The answers that came
    /// before its end are not part of it: pictures wait for them.
    fn paste_end(&mut self, text: usize, out: &mut Vec<Input>) -> Option<usize> {
        let mut from = text + self.searched;
        loop {
            let Some(escape) = self.held[from..].iter().position(|&b| b == 0x1b) else {
                self.searched = self.held.len() - text;
                return None;
            };
            from += escape;
            let rest = &self.held[from..];
            if rest.starts_with(PASTED) {
                return Some(from);
            }
            let answers = rest.starts_with(b"\x1b_G").then(|| step(rest));
            match answers {
                Some(Step::Take(n, Some(read @ Input::Read(_)))) => {
                    out.push(read);
                    self.held.drain(from..from + n);
                    continue;
                }
                Some(Step::More) if rest.len() < 64 => {}
                _ if PASTED.starts_with(rest) || b"\x1b_G".starts_with(rest) => {}
                _ => {
                    from += 1;
                    continue;
                }
            }
            // It came in part.
            self.searched = from - text;
            return None;
        }
    }
}

fn pasted(text: &[u8]) -> Input {
    Input::Event(Event::Paste(String::from_utf8_lossy(text).into_owned()))
}

fn key(code: KeyCode, modifiers: KeyModifiers) -> Input {
    Input::Event(Event::Key(KeyEvent::new(code, modifiers)))
}

fn step(b: &[u8]) -> Step {
    let plain = |code| Step::Take(1, Some(key(code, KeyModifiers::NONE)));
    let ctrl = |c: u8| Step::Take(1, Some(key(KeyCode::Char(c.into()), KeyModifiers::CONTROL)));
    match b[0] {
        0x1b => escape(b),
        b'\r' | b'\n' => plain(KeyCode::Enter),
        b'\t' => plain(KeyCode::Tab),
        0x7f => plain(KeyCode::Backspace),
        0 => ctrl(b' '),
        c @ 0x01..=0x1a => ctrl(c - 1 + b'a'),
        c @ 0x1c..=0x1f => ctrl(c - 0x1c + b'4'),
        first => {
            let len = match first {
                0x00..=0x7f => 1,
                0xc2..=0xdf => 2,
                0xe0..=0xef => 3,
                0xf0..=0xf4 => 4,
                _ => return Step::Take(1, None),
            };
            if b.len() < len {
                return Step::More;
            }
            match std::str::from_utf8(&b[..len]).ok().and_then(|s| s.chars().next()) {
                Some(c) => {
                    let shift = if c.is_uppercase() {
                        KeyModifiers::SHIFT
                    } else {
                        KeyModifiers::NONE
                    };
                    Step::Take(len, Some(key(KeyCode::Char(c), shift)))
                }
                None => Step::Take(1, None),
            }
        }
    }
}

fn escape(b: &[u8]) -> Step {
    let Some(&second) = b.get(1) else {
        return Step::More;
    };
    match second {
        b'[' => csi(b),
        b'O' => match b.get(2) {
            None => Step::More,
            // Another sequence begins, so this one was Alt and a letter.
            Some(0x1b) => with_alt(b),
            Some(&c) => Step::Take(3, letter(c).map(|code| key(code, KeyModifiers::NONE))),
        },
        // Answers of the terminal are strings that end with ESC \, or BEL for
        // a colour. The byte that follows tells them from the key with Alt.
        b'_' | b']' | b'P' => match (second, b.get(2)) {
            (_, None) => Step::More,
            (b'_', Some(b'G')) | (b']', Some(b'0'..=b'9')) | (b'P', Some(b'0'..=b'9' | b'>' | b'!' | b'$' | b'+')) => {
                let end = b[2..].windows(2).position(|w| w == b"\x1b\\").map(|p| p + 4);
                let bell = b.iter().position(|&c| second == b']' && c == 7).map(|p| p + 1);
                match [end, bell].into_iter().flatten().min() {
                    Some(n) => Step::Take(n, answer(&b[2..n]).map(Input::Read)),
                    None => Step::More,
                }
            }
            _ => with_alt(b),
        },
        0x1b => Step::Take(1, Some(key(KeyCode::Esc, KeyModifiers::NONE))),
        _ => with_alt(b),
    }
}

/// ESC and a key is that key with Alt.
fn with_alt(b: &[u8]) -> Step {
    match step(&b[1..]) {
        Step::Take(n, Some(Input::Event(Event::Key(mut k)))) => {
            k.modifiers |= KeyModifiers::ALT;
            Step::Take(n + 1, Some(Input::Event(Event::Key(k))))
        }
        Step::Take(n, other) => Step::Take(n + 1, other),
        Step::More => Step::More,
    }
}

fn csi(b: &[u8]) -> Step {
    // Linux consoles send ESC [ [ A for F1.
    if b.get(2) == Some(&b'[') {
        return match b.get(3) {
            None => Step::More,
            Some(&c @ b'A'..=b'E') => Step::Take(4, Some(key(KeyCode::F(1 + c - b'A'), KeyModifiers::NONE))),
            Some(_) => Step::Take(4, None),
        };
    }
    // Parameters and intermediates, then one final byte.
    let Some(body) = b[2..].iter().position(|c| !(0x20..=0x3f).contains(c)) else {
        return Step::More;
    };
    let (last, len) = (b[2 + body], body + 3);
    if (last, len) == (0x1b, 3) {
        return with_alt(b);
    }
    // Another escape, or a control, where the end should be: cut short.
    if !(0x40..=0x7e).contains(&last) {
        return Step::Take(len - 1, None);
    }
    let body = std::str::from_utf8(&b[2..len - 1]).unwrap_or_default();
    // The three bytes of an old mouse report could read as keys.
    if (body, last) == ("", b'M') {
        return if b.len() < 6 { Step::More } else { Step::Take(6, None) };
    }
    if let Some(mouse) = body.strip_prefix('<') {
        return Step::Take(len, mouse_event(mouse, last).map(|m| Input::Event(Event::Mouse(m))));
    }
    Step::Take(len, key_event(body, last).map(|k| Input::Event(Event::Key(k))))
}

/// The id in `G i=ID ; OK`, whatever the terminal says about it.
fn answer(body: &[u8]) -> Option<u32> {
    let keys = body.strip_prefix(b"G")?.split(|&c| c == b';').next()?;
    let keys = std::str::from_utf8(keys).ok()?;
    keys.split(',').find_map(|k| k.strip_prefix("i="))?.parse().ok()
}

/// The final letter of a cursor or function key.
fn letter(c: u8) -> Option<KeyCode> {
    Some(match c {
        b'A' => KeyCode::Up,
        b'B' => KeyCode::Down,
        b'C' => KeyCode::Right,
        b'D' => KeyCode::Left,
        b'F' => KeyCode::End,
        b'H' => KeyCode::Home,
        b'P'..=b'S' => KeyCode::F(1 + c - b'P'),
        _ => return None,
    })
}

/// `CSI number ; modifiers : kind ~`, the same with a letter, or with a
/// codepoint and `u`.
fn key_event(body: &str, last: u8) -> Option<KeyEvent> {
    let mut fields = body.split(';');
    let first = fields.next().unwrap_or_default();
    let (mask, kind) = match fields.next() {
        Some(field) => {
            let mut parts = field.split(':').map(|p| p.parse::<u8>().ok());
            (parts.next()??, parts.next().flatten().unwrap_or(1))
        }
        None => (1, 1),
    };
    let held = mask.saturating_sub(1);
    let mut modifiers = KeyModifiers::NONE;
    for (bit, name) in [
        (1, KeyModifiers::SHIFT),
        (2, KeyModifiers::ALT),
        (4, KeyModifiers::CONTROL),
        (8, KeyModifiers::SUPER),
    ] {
        if held & bit != 0 {
            modifiers |= name;
        }
    }
    let code = match last {
        b'Z' => {
            modifiers |= KeyModifiers::SHIFT;
            KeyCode::BackTab
        }
        b'~' => match first.parse::<u8>().ok()? {
            1 | 7 => KeyCode::Home,
            2 => KeyCode::Insert,
            3 => KeyCode::Delete,
            4 | 8 => KeyCode::End,
            5 => KeyCode::PageUp,
            6 => KeyCode::PageDown,
            v @ 11..=15 => KeyCode::F(v - 10),
            v @ 17..=21 => KeyCode::F(v - 11),
            v @ 23..=26 => KeyCode::F(v - 12),
            v @ 28..=29 => KeyCode::F(v - 15),
            v @ 31..=34 => KeyCode::F(v - 17),
            _ => return None,
        },
        b'u' => {
            let mut codes = first.split(':').map(|c| c.parse().ok().and_then(char::from_u32));
            let (plain, shifted) = (codes.next()??, codes.next().flatten());
            match (plain, shifted.filter(|_| modifiers.contains(KeyModifiers::SHIFT))) {
                ('\x1b', _) => KeyCode::Esc,
                ('\r' | '\n', _) => KeyCode::Enter,
                ('\x7f', _) => KeyCode::Backspace,
                ('\t', _) if modifiers.contains(KeyModifiers::SHIFT) => KeyCode::BackTab,
                ('\t', _) => KeyCode::Tab,
                // Keys with no letter of their own: keypad, media, modifiers.
                ('\u{e000}'..='\u{f8ff}', _) => return None,
                (_, Some(c)) => {
                    modifiers -= KeyModifiers::SHIFT;
                    KeyCode::Char(c)
                }
                (c, None) => KeyCode::Char(c),
            }
        }
        // F3 with modifiers looks like a cursor position report, and nothing
        // asks for one of those.
        c => letter(c)?,
    };
    let kind = match kind {
        2 => KeyEventKind::Repeat,
        3 => KeyEventKind::Release,
        _ => KeyEventKind::Press,
    };
    Some(KeyEvent::new_with_kind(code, modifiers, kind))
}

/// `CSI < button ; column ; row M`, or `m` for a release.
fn mouse_event(body: &str, last: u8) -> Option<MouseEvent> {
    let mut fields = body.split(';');
    let button = fields.next()?.parse::<u8>().ok()?;
    let mut place = || fields.next()?.parse::<u16>().ok()?.checked_sub(1);
    let (column, row) = (place()?, place()?);
    let named = match button & 0b11 {
        0 => Some(MouseButton::Left),
        1 => Some(MouseButton::Middle),
        2 => Some(MouseButton::Right),
        _ => None,
    };
    let kind = match (button >> 6, button & 0x20 != 0, named) {
        (0, false, Some(b)) if last == b'm' => MouseEventKind::Up(b),
        (0, false, Some(b)) => MouseEventKind::Down(b),
        (0, true, Some(b)) => MouseEventKind::Drag(b),
        (0, true, None) => MouseEventKind::Moved,
        (1, false, _) => match button & 0b11 {
            0 => MouseEventKind::ScrollUp,
            1 => MouseEventKind::ScrollDown,
            2 => MouseEventKind::ScrollLeft,
            _ => MouseEventKind::ScrollRight,
        },
        _ => return None,
    };
    let mut modifiers = KeyModifiers::NONE;
    for (bit, name) in [
        (4, KeyModifiers::SHIFT),
        (8, KeyModifiers::ALT),
        (16, KeyModifiers::CONTROL),
    ] {
        if button & bit != 0 {
            modifiers |= name;
        }
    }
    matches!(last, b'M' | b'm').then_some(MouseEvent {
        kind,
        column,
        row,
        modifiers,
    })
}

/// What came of one wait.
pub enum Heard {
    Inputs(Vec<Input>),
    /// The window changed its size.
    Resized,
    Nothing,
    /// The terminal is gone.
    Closed,
}

/// Reads the terminal, and hears of a new size from the signal's pipe.
pub struct Listener {
    tty: File,
    resized: UnixStream,
    decoder: Decoder,
    early: Vec<Input>,
    /// When the terminal last said something.
    fed: Instant,
    /// The signal's pipe is closed, and asking it again returns at once.
    deaf: bool,
}

impl Listener {
    /// `heard` has been read from the terminal before.
    pub fn new(tty: File, resized: UnixStream, heard: &[u8]) -> Self {
        let (mut decoder, mut early) = (Decoder::default(), Vec::new());
        decoder.feed(heard, &mut early);
        Listener {
            tty,
            resized,
            decoder,
            early,
            fed: Instant::now(),
            deaf: false,
        }
    }

    /// Wait for something, `limit` at most.
    pub fn listen(&mut self, limit: Duration) -> io::Result<Heard> {
        if !self.early.is_empty() {
            return Ok(Heard::Inputs(std::mem::take(&mut self.early)));
        }
        // Who listens may have to leave before a sequence is given up.
        let given_up = self.decoder.patience().map(|patience| self.fed + patience);
        let left = given_up.map(|at| at.saturating_duration_since(Instant::now()));
        let limit = left.map_or(limit, |left| left.min(limit));
        let poll = |fd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // `poll` passes over a negative one.
        let resized = if self.deaf { -1 } else { self.resized.as_raw_fd() };
        let mut fds = [poll(self.tty.as_raw_fd()), poll(resized)];
        // SAFETY: two valid pollfds for the duration of the call.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, limit.as_micros().div_ceil(1000) as i32) };
        if n < 0 {
            let e = io::Error::last_os_error();
            return match e.kind() {
                io::ErrorKind::Interrupted => Ok(Heard::Nothing),
                _ => Err(e),
            };
        }
        let mut inputs = Vec::new();
        if n == 0 {
            if given_up.is_some_and(|at| at <= Instant::now()) {
                self.decoder.give_up(&mut inputs);
            }
            return Ok(if inputs.is_empty() {
                Heard::Nothing
            } else {
                Heard::Inputs(inputs)
            });
        }
        let mut buf = [0; 4096];
        // Nobody is left at the other end when it says anything else.
        if fds[1].revents & libc::POLLIN != 0 && self.resized.read(&mut buf).is_ok_and(|n| n > 0) {
            return Ok(Heard::Resized);
        }
        if fds[0].revents == 0 {
            self.deaf |= fds[1].revents != 0;
            return Ok(Heard::Nothing);
        }
        if fds[0].revents & libc::POLLIN == 0 {
            return Ok(Heard::Closed);
        }
        match self.tty.read(&mut buf) {
            Ok(0) => Ok(Heard::Closed),
            Ok(n) => {
                self.fed = Instant::now();
                self.decoder.feed(&buf[..n], &mut inputs);
                Ok(Heard::Inputs(inputs))
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(Heard::Nothing),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(chunks: &[&[u8]]) -> Vec<Input> {
        let (mut decoder, mut out) = (Decoder::default(), Vec::new());
        for chunk in chunks {
            decoder.feed(chunk, &mut out);
        }
        decoder.give_up(&mut out);
        out
    }

    fn keys(bytes: &[u8]) -> Vec<String> {
        read(&[bytes])
            .iter()
            .map(|i| match i {
                Input::Event(Event::Key(k)) => crate::app::key_name(k).unwrap_or_else(|| format!("{k:?}")),
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn keys_read_as_every_terminal_sends_them() {
        assert_eq!(
            keys(b"jG \r\t\x7f\x03"),
            ["j", "G", "space", "enter", "tab", "backspace", "ctrl-c"]
        );
        assert_eq!(keys("è日".as_bytes()), ["è", "日"]);
        assert_eq!(
            keys(b"\x1b[A\x1bOB\x1b[1;2C\x1b[1;5D"),
            ["up", "down", "shift-right", "ctrl-left"]
        );
        assert_eq!(
            keys(b"\x1b[5~\x1b[6;2~\x1b[Z\x1b[H\x1b[4~"),
            ["pageup", "shift-pagedown", "shift-backtab", "home", "end"]
        );
        assert_eq!(
            keys(b"\x1bOP\x1b[15~\x1b[24~\x1b[1;2R\x1b[[C"),
            ["f1", "f5", "f12", "shift-f3", "f3"]
        );
        assert_eq!(keys(b"\x1bx\x1b\x1b\x1b"), ["alt-x", "esc", "esc", "esc"]);
        assert_eq!(
            keys(b"\x1b[27u\x1b[97;5u\x1b[10u\n"),
            ["esc", "ctrl-a", "enter", "enter"]
        );
        // Alt with a byte that also begins an answer does not eat the next key.
        for c in "_]P^X[O".chars() {
            assert_eq!(keys(format!("\x1b{c}").as_bytes()), [format!("alt-{c}")]);
        }
        assert_eq!(
            keys(b"\x1b_q\x1b]q\x1bPq\x1b^q\x1bXq").concat(),
            "alt-_qalt-]qalt-Pqalt-^qalt-Xq"
        );
    }

    #[test]
    fn what_a_link_delivers_late_is_no_row_of_keys() {
        for (rest, then) in [
            (b"_Gi=7;OK\x1b\\".as_slice(), Some(Input::Read(7))),
            (b"[<35;42;39M", None),
            (b"[200~qG\x1b[201~", Some(Input::Event(Event::Paste("qG".into())))),
        ] {
            let (mut decoder, mut out) = (Decoder::default(), Vec::new());
            decoder.feed(b"\x1b", &mut out);
            decoder.give_up(&mut out);
            assert_eq!(out, [key(KeyCode::Esc, KeyModifiers::NONE)]);
            decoder.feed(rest, &mut out);
            assert_eq!(out.len(), 2, "{out:?}");
            assert!(then.is_none_or(|then| out[1] == then), "{out:?}");
            // The same bytes later on are keys.
            decoder.feed(b"_G", &mut out);
            assert_eq!(out.len(), 4);
        }
    }

    #[test]
    fn a_sequence_cut_anywhere_is_still_one_key() {
        let whole = b"\x1b[1;2C\x1b[<0;12;7M\xe6\x97\xa5\x1b_Gi=7;OK\x1b\\\x1b[200~a\x1b[Ab\x1b[201~q";
        let expected = read(&[whole]);
        assert_eq!(expected.len(), 6);
        for cut in 1..whole.len() {
            assert_eq!(read(&[&whole[..cut], &whole[cut..]]), expected, "cut at {cut}");
        }
        let bytes: Vec<&[u8]> = whole.chunks(1).collect();
        assert_eq!(read(&bytes), expected);
    }

    #[test]
    fn what_an_answer_is_cut_into_waits_longer_than_the_escape_key() {
        let patience = |bytes: &[u8]| {
            let mut decoder = Decoder::default();
            decoder.feed(bytes, &mut Vec::new());
            decoder.patience()
        };
        assert_eq!(patience(b"q"), None);
        assert_eq!(patience(b"\x1b"), Some(ESCAPE));
        let whole = b"\x1b_Gi=3000002;OK\x1b\\";
        assert_eq!(patience(b"\x1b_"), Some(SEQUENCE));
        for cut in 3..whole.len() {
            assert_eq!(patience(&whole[..cut]), Some(ANSWER), "cut at {cut}");
        }
        assert_eq!(patience(b"\x1b[<35;4"), Some(ANSWER));
        for begun in ["\x1b[", "\x1b]", "\x1b]11;rgb:1", "\x1bP", "\x1bO"] {
            assert_eq!(patience(begun.as_bytes()), Some(SEQUENCE), "{begun:?}");
        }
        assert_eq!(patience(b"\x1b[200~some text"), Some(PAUSE));
    }

    #[test]
    fn a_paste_without_an_end_lets_the_keys_through_again() {
        let (mut decoder, mut out) = (Decoder::default(), Vec::new());
        // Large, and read in pieces: each is searched once.
        let piece = [b'a'; 4096];
        decoder.feed(PASTE, &mut out);
        for _ in 0..2048 {
            decoder.feed(&piece, &mut out);
            assert!(decoder.held.len() - decoder.searched < 32);
        }
        assert!(out.is_empty());
        decoder.give_up(&mut out);
        assert!(matches!(&out[..], [Input::Event(Event::Paste(text))] if text.len() == 2048 * 4096));
        decoder.feed(b"\x03", &mut out);
        assert_eq!(out.len(), 2);
    }

    /// What reads as a key or an answer, and the text of the pastes together.
    fn told(inputs: &[Input]) -> (Vec<String>, String) {
        let (mut keys, mut text) = (Vec::new(), String::new());
        for input in inputs {
            match input {
                Input::Event(Event::Paste(t)) => text += t,
                Input::Event(Event::Key(k)) => keys.push(crate::app::key_name(k).unwrap()),
                other => keys.push(format!("{other:?}")),
            }
        }
        (keys, text)
    }

    #[test]
    fn a_paste_that_pauses_is_a_paste_to_its_end() {
        for cut in 0..PASTED.len() {
            let (mut decoder, mut out) = (Decoder::default(), Vec::new());
            decoder.feed(b"\x1b[200~one q", &mut out);
            for _ in 0..3 {
                decoder.give_up(&mut out);
                decoder.feed(b"q :quit\r", &mut out);
            }
            decoder.feed(&PASTED[..cut], &mut out);
            assert!(cut == 0 || decoder.patience() >= Some(SEQUENCE), "cut at {cut}");
            decoder.feed(&PASTED[cut..], &mut out);
            let (keys, text) = told(&out);
            assert_eq!((keys.len(), text.as_str()), (0, "one qq :quit\rq :quit\rq :quit\r"));
            decoder.feed(b"q", &mut out);
            assert_eq!(told(&out).0, ["q"]);
        }
    }

    #[test]
    fn a_paste_without_an_end_has_a_way_out() {
        for (way, key) in [("\x03", "ctrl-c"), ("\x1b", "esc"), ("\x1b[A", "up")] {
            for quiet in [true, false] {
                let (mut decoder, mut out) = (Decoder::default(), Vec::new());
                decoder.feed(b"\x1b[200~abc", &mut out);
                if quiet {
                    decoder.give_up(&mut out);
                } else if way != "\x03" {
                    continue;
                }
                decoder.feed(way.as_bytes(), &mut out);
                if way == "\x1b" {
                    decoder.give_up(&mut out);
                }
                decoder.feed(b"q", &mut out);
                assert_eq!(told(&out), (vec![key.to_string(), "q".into()], "abc".into()));
            }
        }
    }

    #[test]
    fn answers_get_out_of_a_paste() {
        let whole = b"\x1b[200~ab\x1b_Gi=3000001;OK\x1b\\c\x1b[A\x1b_Gx";
        for cut in 1..whole.len() {
            for quiet in [true, false] {
                let (mut decoder, mut out) = (Decoder::default(), Vec::new());
                decoder.feed(&whole[..cut], &mut out);
                decoder.feed(&whole[cut..], &mut out);
                assert_eq!(told(&out).0, ["Read(3000001)"], "cut at {cut}");
                if quiet {
                    decoder.give_up(&mut out);
                }
                decoder.feed(b"\x1b_Gi=3000003;OK\x1b\\d", &mut out);
                decoder.feed(PASTED, &mut out);
                assert_eq!(told(&out).0, ["Read(3000001)", "Read(3000003)"], "cut at {cut}");
            }
        }
    }

    #[test]
    fn alt_and_a_letter_leave_the_answer_behind_them_alone() {
        for c in ["O", "[", "_", "]", "P"] {
            let keys = keys(format!("\x1b{c}\x1b_Gi=3000076;OK\x1b\\").as_bytes());
            assert_eq!(keys, [format!("alt-{c}"), "Read(3000076)".into()]);
        }
    }

    #[test]
    fn answers_never_read_as_keys() {
        let both = b"\x1b_Gi=1;OK\x1b\\\x1b_Gi=3000002,p=1;ENOSPC:no room\x1b\\";
        assert_eq!(read(&[both]), [Input::Read(1), Input::Read(3_000_002)]);
        for answer in [
            "\x1b_Gp=1;OK\x1b\\",
            "\x1b[0n",
            "\x1b]11;rgb:1010/1010/1414\x1b\\",
            "\x1b]11;rgb:1010/1010/1414\x07",
            "\x1b[?62;4c",
            "\x1b[>1;4000;29c",
            "\x1b[?2026;2$y",
            "\x1bP>|kitty(0.51.1)\x1b\\",
            "\x1b[3n",
            "\x1b[I",
        ] {
            assert_eq!(keys(format!("{answer}q").as_bytes()), ["q"], "{answer:?}");
        }
        // One that never ends does not hold up the keys behind it for good.
        assert!(keys(b"\x1b_Gi=1;OK").is_empty());
    }

    #[test]
    fn whoever_listens_is_not_held_by_a_sequence_without_an_end() {
        let (tty, mut terminal) = UnixStream::pair().unwrap();
        let (resized, signal) = UnixStream::pair().unwrap();
        let tty = File::from(std::os::fd::OwnedFd::from(tty));
        let mut listener = Listener::new(tty, resized, b"");
        std::io::Write::write_all(&mut terminal, b"\x1b_Gi=5").unwrap();
        let limit = Duration::from_millis(20);
        assert!(matches!(listener.listen(limit), Ok(Heard::Inputs(i)) if i.is_empty()));
        // The end of the signal's pipe is no news either.
        drop(signal);
        let start = Instant::now();
        for _ in 0..5 {
            assert!(matches!(listener.listen(limit), Ok(Heard::Nothing)));
        }
        assert!((Duration::from_millis(60)..Duration::from_secs(5)).contains(&start.elapsed()));
        std::io::Write::write_all(&mut terminal, b";OK\x1b\\").unwrap();
        assert!(matches!(listener.listen(limit), Ok(Heard::Inputs(i)) if i == [Input::Read(5)]));
        // The Escape key still comes on its own.
        std::io::Write::write_all(&mut terminal, b"\x1b").unwrap();
        assert!(matches!(listener.listen(limit), Ok(Heard::Inputs(i)) if i.is_empty()));
        let next: Vec<_> = (0..20)
            .filter_map(|_| match listener.listen(limit) {
                Ok(Heard::Inputs(i)) => Some(i),
                _ => None,
            })
            .flatten()
            .collect();
        assert_eq!(next, [key(KeyCode::Esc, KeyModifiers::NONE)]);
    }
}
