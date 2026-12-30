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
    /// A paste is over.
    Pasted,
    /// A paste was longer than `PASTE_LIMIT`. What came of it before counts
    /// for nothing.
    TooLong,
}

/// What to do with the bytes at the front of the buffer.
enum Step {
    /// This many bytes made this input, or nothing the player knows.
    Take(usize, Option<Input>),
    /// The rest has not arrived.
    More,
}

/// Longer than any answer or key.
const LONGEST: usize = 4096;
/// The longest paste, in bytes.
pub const PASTE_LIMIT: usize = 1 << 20;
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
    /// What was given up although it began a longer sequence, the byte of the
    /// Escape key too.
    lost: Vec<u8>,
    /// A paste was handed over before its end came. What follows still belongs
    /// to it, until the end does, or a key that no paste holds.
    open: bool,
    /// Bytes of the paste that were handed over, or let go.
    pasted: usize,
    /// It was too long, and that was said.
    refused: bool,
}

impl Decoder {
    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<Input>) {
        // A link can come to a stop right behind the escape byte. What nobody
        // types so fast is the rest of that sequence, late.
        let mut lost = std::mem::take(&mut self.lost);
        if !lost.is_empty() {
            let known = lost.len();
            lost.extend_from_slice(bytes);
            let begins = |all: &[u8]| lost.starts_with(all);
            let further = |all: &[u8]| all.starts_with(&lost) && (known > 2 || bytes.len() > 1);
            if [b"\x1b_G".as_slice(), b"\x1b[<", PASTE, PASTED].into_iter().any(begins)
                || [PASTE, PASTED].into_iter().any(further)
            {
                self.held.extend_from_slice(&lost[..known]);
            }
        }
        // A Ctrl-C gets through whatever has begun, also with keys typed just
        // before it. In a paste, text before it says that it may be text too.
        let typed = bytes.len() - bytes.iter().rev().take_while(|&&b| b == 3).count();
        let begun = self.open || !self.held.is_empty();
        let alone = typed == 0 || (!self.open && !self.held.starts_with(PASTE) && !bytes.contains(&0x1b));
        if typed < bytes.len() && begun && alone {
            self.give_up(out);
            self.close(out);
            self.held.extend_from_slice(&bytes[typed..]);
        } else {
            self.held.extend_from_slice(bytes);
        }
        self.decode(out);
    }

    /// How long to wait for the end of something that began, an escape byte
    /// included.
    pub fn patience(&self) -> Option<Duration> {
        match self.held.as_slice() {
            [] => None,
            paste if paste.starts_with(PASTE) => Some(PAUSE),
            // Nobody types these either.
            begun if begun.len() > 2 && [PASTE, PASTED].iter().any(|all| all.starts_with(begun)) => Some(ANSWER),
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
        if self.held.starts_with(PASTE) {
            let mut held = std::mem::take(&mut self.held);
            self.open = true;
            let text = &held[PASTE.len()..];
            // An answer or the end has begun, or a letter: the rest is to come.
            let begun = text.iter().rposition(|&b| b == 0x1b).filter(|&at| {
                let rest = &text[at..];
                PASTED.starts_with(rest) || rest.starts_with(b"\x1b_Gi=") || b"\x1b_Gi=".starts_with(rest)
            });
            let end = PASTE.len() + begun.unwrap_or_else(|| whole(text));
            self.paste(&held[PASTE.len()..end], out);
            held.drain(..end);
            self.held = held;
            return;
        }
        if self.open && !self.held.starts_with(b"\x1b") {
            let held = std::mem::take(&mut self.held);
            // Nothing came after it, so somebody wants out.
            if held.first() == Some(&3) {
                self.close(out);
                return out.push(key(KeyCode::Char('c'), KeyModifiers::CONTROL));
            }
            // The start of a letter that never came whole.
            return self.paste(&held, out);
        }
        if [PASTE, PASTED].iter().any(|all| all.starts_with(&self.held)) {
            self.lost = self.held.clone();
        }
        let input = match self.held.as_slice() {
            [0x1b] => {
                self.close(out);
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
                if self.open {
                    // The end of the one before never came.
                    self.close(out);
                }
                let text = at + PASTE.len();
                let Some(end) = self.paste_end(text, out) else {
                    // More than anybody gets to see is not kept.
                    if self.searched > PASTE_LIMIT {
                        self.pasted += self.searched;
                        self.paste(b"", out);
                        self.held.drain(text..text + self.searched);
                        self.searched = 0;
                    }
                    break;
                };
                let pasted = self.held[text..end].to_vec();
                self.paste(&pasted, out);
                self.close(out);
                self.searched = 0;
                at = end + PASTED.len();
                continue;
            }
            let rest = &self.held[at..];
            if self.open {
                let end = rest.iter().position(|&b| b == 0x1b);
                // A Ctrl-C at the end shows by what follows what it is.
                let kept = |text: &[u8]| text.len() - text.iter().rev().take_while(|&&b| b == 3).count();
                let text = end.unwrap_or_else(|| kept(&rest[..whole(rest)]));
                if text > 0 {
                    let pasted = rest[..text].to_vec();
                    self.paste(&pasted, out);
                    at += text;
                    continue;
                }
                // Half a letter, or that: the rest comes with the next bytes.
                if end.is_none() {
                    break;
                }
                if rest.starts_with(PASTED) {
                    self.close(out);
                    at += PASTED.len();
                    continue;
                }
            }
            match step(rest) {
                Step::Take(n, input) => {
                    // Reports, the mouse and a key let go say nothing about
                    // the paste.
                    let pressed = |k: &KeyEvent| k.kind != KeyEventKind::Release;
                    if matches!(&input, Some(Input::Event(Event::Key(k))) if pressed(k)) {
                        self.close(out);
                    }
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

    /// Hand over a part of a paste, unless there was too much of it.
    fn paste(&mut self, text: &[u8], out: &mut Vec<Input>) {
        self.pasted += text.len();
        if self.pasted <= PASTE_LIMIT {
            if text.is_empty() {
                return;
            }
            let text = String::from_utf8_lossy(text).into_owned();
            out.push(Input::Event(Event::Paste(text)));
        } else if !std::mem::replace(&mut self.refused, true) {
            out.push(Input::TooLong);
        }
    }

    /// The paste is over.
    fn close(&mut self, out: &mut Vec<Input>) {
        self.open = false;
        if std::mem::take(&mut self.pasted) > 0 {
            out.push(Input::Pasted);
        }
        self.refused = false;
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

/// How much of a text is there without the letter that its end cuts in two.
fn whole(text: &[u8]) -> usize {
    let cut = (1..=text.len().min(3)).find_map(|n| {
        let len = match text[text.len() - n] {
            0x80..=0xbf => return None,
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => 1,
        };
        Some(if len > n { n } else { 0 })
    });
    text.len() - cut.unwrap_or(0)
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
    let body = body.strip_suffix(b"\x1b\\").unwrap_or(body);
    let keys = body.strip_prefix(b"G")?.split(|&c| c == b';').next()?;
    answered(std::str::from_utf8(keys).ok()?)
}

/// The image id among the keys of a graphics answer. Terminals may add keys of
/// their own, in any order.
pub fn answered(keys: &str) -> Option<u32> {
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
/// codepoint and `u`. What xterm sends for the same is `CSI 27 ; modifiers ;
/// codepoint ~`.
fn key_event(body: &str, last: u8) -> Option<KeyEvent> {
    let mut fields = body.split(';');
    let first = fields.next().unwrap_or_default();
    let (mask, kind) = match fields.next() {
        Some(field) => {
            let mut parts = field.split(':').map(|p| p.parse::<u32>().ok());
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
        (16, KeyModifiers::HYPER),
        (32, KeyModifiers::META),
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
        b'~' if first == "27" => typed(fields.next()?, &mut modifiers)?,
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
        b'u' => typed(first, &mut modifiers)?,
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

/// The key of a codepoint, which may have the shifted one behind it.
fn typed(codes: &str, modifiers: &mut KeyModifiers) -> Option<KeyCode> {
    let mut codes = codes.split(':').map(|c| c.parse().ok().and_then(char::from_u32));
    let (plain, shifted) = (codes.next()??, codes.next().flatten());
    let shift = modifiers.contains(KeyModifiers::SHIFT);
    // With Ctrl it is the key that counts, and not what it types.
    let ctrl = modifiers.contains(KeyModifiers::CONTROL);
    Some(match plain {
        '\x1b' => KeyCode::Esc,
        '\r' | '\n' => KeyCode::Enter,
        '\x7f' | '\x08' => KeyCode::Backspace,
        '\t' if shift => KeyCode::BackTab,
        '\t' => KeyCode::Tab,
        // Keys with no letter of their own: keypad, media, modifiers.
        '\u{e000}'..='\u{f8ff}' => return None,
        c if !shift || ctrl => KeyCode::Char(c),
        c => match shifted {
            Some(c) => {
                *modifiers -= KeyModifiers::SHIFT;
                KeyCode::Char(c)
            }
            None => {
                let mut upper = c.to_uppercase();
                KeyCode::Char(upper.next().filter(|_| upper.next().is_none()).unwrap_or(c))
            }
        },
    })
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
        out.retain(|input| *input != Input::Pasted);
        out
    }

    fn keys(bytes: &[u8]) -> Vec<String> {
        read(&[bytes])
            .iter()
            .map(|i| match i {
                Input::Event(Event::Key(k)) => crate::app::keys::key_name(k).unwrap_or_else(|| format!("{k:?}")),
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
        // What xterm and the like send, and every modifier at once.
        assert_eq!(
            keys(b"\x1b[27;5;105~\x1b[27;6;65~\x1b[27;2;13~\x1b[27;5;9~\x1b[27;2;9~"),
            ["ctrl-i", "ctrl-shift-a", "shift-enter", "ctrl-tab", "shift-backtab"]
        );
        assert_eq!(
            keys(b"\x1b[113;256u\x1b[1;193C"),
            ["meta-hyper-super-ctrl-alt-shift-q", "right"]
        );
        assert_eq!(
            keys(b"\x1b[113;9u\x1b[104;9u\x1b[97;7u\x1b[97;4u\x1b[97;6u\x1b[97:65;2u\x1b[97;2u"),
            ["super-q", "super-h", "ctrl-alt-a", "alt-A", "ctrl-shift-a", "A", "A"]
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
            out.retain(|input| *input != Input::Pasted);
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
        for _ in 0..256 {
            decoder.feed(&piece, &mut out);
            assert!(decoder.held.len() - decoder.searched < 32);
        }
        assert!(out.is_empty());
        decoder.give_up(&mut out);
        assert!(matches!(&out[..], [Input::Event(Event::Paste(text))] if text.len() == PASTE_LIMIT));
        decoder.feed(b"\x03", &mut out);
        assert_eq!(told(&out).0, ["ctrl-c"]);
    }

    /// What reads as a key or an answer, and the text of the pastes together.
    fn told(inputs: &[Input]) -> (Vec<String>, String) {
        let (mut keys, mut text) = (Vec::new(), String::new());
        for input in inputs {
            match input {
                Input::Event(Event::Paste(t)) => text += t,
                Input::Pasted => {}
                Input::Event(Event::Key(k)) => keys.push(crate::app::keys::key_name(k).unwrap()),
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
    fn a_paste_past_the_limit_is_refused_whole() {
        let long = vec![b'q'; PASTE_LIMIT + 1];
        for size in [4096, long.len()] {
            for pauses in [false, true] {
                let (mut decoder, mut out) = (Decoder::default(), Vec::new());
                decoder.feed(PASTE, &mut out);
                for piece in long.chunks(size).chain(long.chunks(size)) {
                    decoder.feed(piece, &mut out);
                    assert!(decoder.held.len() < PASTE_LIMIT + 8192);
                    if pauses {
                        decoder.give_up(&mut out);
                    }
                }
                decoder.feed(b"\x1b_Gi=9;OK\x1b\\", &mut out);
                decoder.feed(PASTED, &mut out);
                assert!(out.contains(&Input::Read(9)));
                assert_eq!(out.iter().filter(|i| **i == Input::TooLong).count(), 1);
                assert!(!out.iter().any(|i| matches!(i, Input::Event(Event::Key(_)))));
                // The one after it counts from the start.
                out.clear();
                decoder.feed(b"\x1b[200~ab\x1b[201~q", &mut out);
                assert_eq!(told(&out), (vec!["q".into()], "ab".into()));
            }
        }
    }

    #[test]
    fn a_paste_counts_for_itself_when_the_one_before_had_no_end() {
        let (mut decoder, mut out) = (Decoder::default(), Vec::new());
        decoder.feed(PASTE, &mut out);
        decoder.feed(&vec![b'q'; PASTE_LIMIT + 1], &mut out);
        decoder.give_up(&mut out);
        assert!(out.contains(&Input::TooLong));
        out.clear();
        decoder.feed(b"\x1b[200~ab\x1b[201~", &mut out);
        assert_eq!(told(&out), (vec![], "ab".into()));
    }

    #[test]
    fn an_answer_that_a_pause_cuts_does_not_end_a_paste() {
        let whole = b"\x1b[200~qq\x1b_Gi=3000001;OK\x1b\\qq\x1b[201~";
        for cut in 10..24 {
            let (mut decoder, mut out) = (Decoder::default(), Vec::new());
            decoder.feed(&whole[..cut], &mut out);
            decoder.give_up(&mut out);
            assert!(decoder.patience() >= Some(SEQUENCE));
            decoder.feed(&whole[cut..], &mut out);
            assert_eq!(
                told(&out),
                (vec!["Read(3000001)".into()], "qqqq".into()),
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn a_paste_whose_marks_come_in_pieces_is_still_one() {
        let ends = PASTE.len() + 3;
        let whole = b"\x1b[200~qqq\x1b[201~";
        for cut in (1..PASTE.len()).chain(ends + 3..whole.len()) {
            let (mut decoder, mut out) = (Decoder::default(), Vec::new());
            decoder.feed(&whole[..cut], &mut out);
            // The link stands still for longer than anybody waits, twice.
            decoder.give_up(&mut out);
            for byte in &whole[cut..whole.len() - 1] {
                if cut > 2 {
                    decoder.feed(&[*byte], &mut out);
                }
            }
            if cut > 2 {
                decoder.feed(b"~", &mut out);
            } else {
                decoder.feed(&whole[cut..], &mut out);
            }
            decoder.feed(b"x", &mut out);
            let (keys, text) = told(&out);
            assert_eq!(text, "qqq", "cut at {cut}");
            assert_eq!(keys.last().unwrap(), "x");
            assert!(!keys.contains(&"q".into()), "cut at {cut}: {keys:?}");
        }
    }

    #[test]
    fn a_letter_cut_in_two_is_whole_in_a_paste_that_paused() {
        let text = "é日🎬é".repeat(3);
        for cut in 0..text.len() {
            for next in cut..text.len() {
                let (mut decoder, mut out) = (Decoder::default(), Vec::new());
                decoder.feed(PASTE, &mut out);
                decoder.feed(&text.as_bytes()[..cut], &mut out);
                decoder.give_up(&mut out);
                decoder.feed(&text.as_bytes()[cut..next], &mut out);
                decoder.feed(&text.as_bytes()[next..], &mut out);
                decoder.feed(PASTED, &mut out);
                assert_eq!(told(&out), (vec![], text.clone()), "cut at {cut} and {next}");
            }
        }
    }

    #[test]
    fn reports_do_not_end_a_paste_that_paused() {
        for report in [
            "\x1b[I",
            "\x1b[0n",
            "\x1b[<35;4;5M",
            "\x1b]11;rgb:1/1/1\x07",
            "\x1b[118;1:3u",
        ] {
            let (mut decoder, mut out) = (Decoder::default(), Vec::new());
            decoder.feed(b"\x1b[200~one ", &mut out);
            decoder.give_up(&mut out);
            decoder.feed(report.as_bytes(), &mut out);
            decoder.feed(b"q\r", &mut out);
            assert!(
                matches!(out.last(), Some(Input::Event(Event::Paste(t))) if t == "q\r"),
                "{report:?} {out:?}"
            );
        }
    }

    #[test]
    fn a_ctrl_c_with_keys_before_it_gets_through() {
        for (begun, text) in [("\x1b[200~one", "onea"), ("\x1b_Gi=1", "")] {
            let (mut decoder, mut out) = (Decoder::default(), Vec::new());
            decoder.feed(begun.as_bytes(), &mut out);
            if !text.is_empty() {
                decoder.give_up(&mut out);
            }
            decoder.feed(b"a\x03", &mut out);
            if !text.is_empty() {
                assert!(told(&out).0.is_empty() && decoder.patience() == Some(SEQUENCE));
                decoder.give_up(&mut out);
            }
            assert_eq!(told(&out), (vec!["ctrl-c".into()], text.into()));
        }
        // It can be in a text that still arrives.
        let whole = read(&[b"\x1b[200~a", b"b\x03", b"c\x1b[201~"]);
        assert_eq!(told(&whole), (vec![], "ab\x03c".into()));
        let (mut decoder, mut out) = (Decoder::default(), Vec::new());
        decoder.feed(b"\x1b[200~a", &mut out);
        decoder.give_up(&mut out);
        decoder.feed(b"b\x03", &mut out);
        decoder.feed(b"q\x1b[201~", &mut out);
        assert_eq!(told(&out), (vec![], "ab\x03q".into()));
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
        assert_eq!(read(&[b"\x1b_Gi=42\x1b\\"]), [Input::Read(42)]);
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

    /// The text of every paste, and the keys beside them.
    fn pasted(inputs: &[Input]) -> (String, Vec<&Input>) {
        let text = inputs.iter().filter_map(|input| match input {
            Input::Event(Event::Paste(text)) => Some(text.as_str()),
            _ => None,
        });
        let rest = |i: &&Input| !matches!(i, Input::Event(Event::Paste(_)) | Input::Pasted);
        (text.collect(), inputs.iter().filter(rest).collect())
    }

    fn whole_paste(input: &[u8]) -> Vec<Input> {
        let (mut decoder, mut out) = (Decoder::default(), Vec::new());
        decoder.feed(input, &mut out);
        for _ in 0..3 {
            decoder.give_up(&mut out);
        }
        out
    }

    #[test]
    fn made_up_input_reads_the_same_in_any_pieces_and_a_paste_is_no_key() {
        let seeds: [&[u8]; 6] = [
            b"abc \x1b[A\x1b[1;5C\x1bOP",
            b"\x1b[200~two words\n\x1b[201~q",
            b"\x1b[<35;60;39M\x1b[<0;1;1m",
            b"\x1b_Gi=3000001;OK\x1b\\j",
            "ä漢 é".as_bytes(),
            b"\x1b[27;5;99~\x1b[97;5u",
        ];
        let words: [&[u8]; 9] = [
            PASTE,
            PASTED,
            b"\x1b",
            b"\x1b[",
            b"\x1b[<",
            b"\x1b_G",
            b";OK\x1b\\",
            b"\r",
            b"9999999999",
        ];
        crate::fuzz::grown(6000, &seeds, &words, |input, dice| {
            // Ctrl-C gets through whatever has begun, so there the pieces count.
            let input: Vec<u8> = input.iter().copied().filter(|b| *b != 3).collect();
            let (mut decoder, mut out) = (Decoder::default(), Vec::new());
            for piece in dice.pieces(&input) {
                decoder.feed(piece, &mut out);
            }
            // Whatever has begun is given up in the end.
            for _ in 0..3 {
                decoder.give_up(&mut out);
            }
            assert!(
                decoder.held.is_empty(),
                "{:?} is held",
                decoder.held.escape_ascii().to_string()
            );
            assert_eq!(pasted(&out), pasted(&whole_paste(&input)));
        });
    }
}
