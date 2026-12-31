//! A terminal that draws nothing: it answers the player, keeps what it is sent and
//! shows the text a person would see.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(super) const BIN: &str = env!("CARGO_BIN_EXE_kinetty");

pub(super) const SOURCE: &str = "av://lavfi:testsrc2=size=320x180:rate=25:duration=30";

/// A seekable clip with video, audio and two chapters, made once per run.
pub(super) fn clip(seconds: u32) -> String {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("fixture-{seconds}s.mkv"));
    if !path.exists() {
        let tag = format!("{}-{:?}", std::process::id(), std::thread::current().id()).replace(['(', ')'], "");
        let chapters = path.with_extension(format!("ffmeta-{tag}"));
        std::fs::write(
            &chapters,
            format!(";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1\nSTART=0\nEND=2\ntitle=Opening\n[CHAPTER]\nTIMEBASE=1/1\nSTART=2\nEND={seconds}\ntitle=Part A\n"),
        )
        .unwrap();
        // Tests run in parallel and may build the same clip at once; each writes
        // its own file and the last rename wins with identical content.
        let tmp = path.with_extension(format!("part-{tag}.mkv"));
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("testsrc2=size=320x180:rate=25:duration={seconds}"))
            .args(["-f", "lavfi", "-i"])
            .arg(format!("sine=frequency=440:duration={seconds}"))
            .arg("-i")
            .arg(&chapters)
            .args([
                "-map_metadata",
                "2",
                "-map_chapters",
                "2",
                "-c:v",
                "ffv1",
                "-g",
                "25",
                "-c:a",
                "flac",
            ])
            .arg(&tmp)
            .status()
            .expect("ffmpeg is needed for the seekable fixtures");
        assert!(ok.success());
        std::fs::rename(&tmp, &path).unwrap();
    }
    path.to_str().unwrap().to_string()
}

/// Faults of the fake terminal, passed with the environment.
pub(super) const NO_ANSWER: &str = "TEST_TERMINAL_NEVER_ANSWERS";

pub(super) const NO_PIXELS: &str = "TEST_TERMINAL_REPORTS_NO_PIXELS";

pub(super) const NO_HINTS: &str = "TEST_TERMINAL_KNOWS_NO_USAGE_HINTS";

pub(super) const LIGHT: &str = "TEST_TERMINAL_IS_LIGHT";

/// It takes pictures from shared memory and removes each once it has read it.
pub(super) const SHARED: &str = "TEST_TERMINAL_SHARES_MEMORY";

/// Reach the terminal over a link of so many megabytes a second and so many
/// milliseconds there and back, `6 40`. A megabyte is under way, as with ssh.
/// This terminal reads PNG and answers every query.
pub(super) const LINK: &str = "TEST_TERMINAL_LINK";

/// A script for a job-control shell that starts the player as `"$0" "$@"`.
pub(super) const SHELL_JOB: &str = "TEST_SHELL_JOB";

/// Read every complete picture named in `bytes` as kitty does, and remove it.
fn take_shared(bytes: &mut Vec<u8>) {
    use base64::Engine as _;
    while let Some(end) = bytes.windows(2).position(|w| w == b"\x1b\\") {
        let command: Vec<u8> = bytes.drain(..end + 2).collect();
        let command = String::from_utf8_lossy(&command[..end]);
        let Some((head, name)) = command.rsplit("\x1b_G").next().and_then(|c| c.split_once(';')) else {
            continue;
        };
        if head.starts_with("a=T,") && head.contains(",t=s,") {
            let name = base64::engine::general_purpose::STANDARD.decode(name).unwrap();
            let path = Path::new("/dev/shm").join(std::str::from_utf8(&name).unwrap().trim_start_matches('/'));
            let size = head.split(',').find_map(|f| f.strip_prefix("S=")).unwrap();
            let read = std::fs::read(&path).expect("the picture is there until it is read");
            assert_eq!(read.len().to_string(), size);
            std::fs::remove_file(path).unwrap();
        }
    }
}

/// What a link delivers, at its own speed.
struct Link {
    rate: f64,
    under_way: std::sync::mpsc::Receiver<Vec<u8>>,
    due: Instant,
}

impl Link {
    fn new(mut from: std::fs::File, rate: f64) -> Self {
        let (tx, under_way) = std::sync::mpsc::sync_channel(256);
        std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n @ 1..) = from.read(&mut buf) {
                if tx.send(buf[..n].to_vec()).is_err() {
                    return;
                }
            }
        });
        Link {
            rate,
            under_way,
            due: Instant::now(),
        }
    }
}

impl Read for Link {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let Ok(bytes) = self.under_way.recv() else {
            return Ok(0);
        };
        // A sleep is late by some time; the next is shorter by as much.
        let late = Duration::from_millis(5);
        let from = self.due.max(Instant::now().checked_sub(late).unwrap());
        self.due = from + Duration::from_secs_f64(bytes.len() as f64 / self.rate);
        std::thread::sleep(self.due.saturating_duration_since(Instant::now()));
        buf[..bytes.len()].copy_from_slice(&bytes);
        Ok(bytes.len())
    }
}

/// The ids of the graphics queries in `out` after `from`, which moves on.
fn queries(out: &[u8], from: &mut usize) -> Vec<u32> {
    const HEAD: &[u8] = b"\x1b_Gi=";
    let mut ids = Vec::new();
    while let Some(at) = out[*from..].windows(HEAD.len()).position(|w| w == HEAD) {
        let at = *from + at;
        let Some(end) = out[at..].iter().position(|b| *b == b';') else {
            *from = at;
            return ids;
        };
        let head = std::str::from_utf8(&out[at + HEAD.len()..at + end]).unwrap();
        if head.contains("a=q") {
            ids.push(head.split(',').next().unwrap().parse().unwrap());
        }
        *from = at + end;
    }
    *from = (*from).max(out.len().saturating_sub(HEAD.len() - 1));
    ids
}

/// The first thing sent when the player's screen replaces the shell's.
pub(super) const TAKEN: &str = "\x1b[?1049h";

/// How long something that has to happen may take on a busy machine. Nothing
/// that must not happen waits this long.
pub(super) const PATIENCE: Duration = Duration::from_secs(60);

/// The rows of a terminal after these drawing commands.
fn replayed(bytes: &str) -> Vec<Vec<Cell>> {
    let mut rows = vec![vec![Cell::default(); 240]; 80];
    let (mut row, mut col) = (0usize, 0usize);
    let (mut kept, mut look) = ((0, 0), Look::default());
    let mut chars = bytes.chars();
    // What is joined to a picture, or colours its skin, takes no cell.
    let mut joined = false;
    while let Some(c) = chars.next() {
        let part = std::mem::replace(&mut joined, c == '\u{200d}') || ('\u{1f3fb}'..='\u{1f3ff}').contains(&c);
        if part && c != '\x1b' {
            continue;
        }
        if c != '\x1b' {
            let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
            if w > 0 && row < rows.len() && col + w <= rows[row].len() {
                let look = look.clone();
                rows[row][col + 1..col + w].fill(Cell {
                    text: None,
                    look: look.clone(),
                });
                rows[row][col] = Cell { text: Some(c), look };
                col += w;
            }
            continue;
        }
        match chars.next() {
            Some('[') => {
                let mut params = String::new();
                let last = chars.by_ref().find(|c| {
                    let end = ('@'..='~').contains(c);
                    if !end {
                        params.push(*c);
                    }
                    end
                });
                let mut n = params.split(';').map(|p| p.parse::<usize>().unwrap_or(1).max(1) - 1);
                match last {
                    Some('H') => (row, col) = (n.next().unwrap_or(0), n.next().unwrap_or(0)),
                    Some('B') => row += n.next().unwrap_or(0) + 1,
                    Some('J') => rows.iter_mut().for_each(|r| r.fill(Cell::default())),
                    Some('K') => rows[row].fill(Cell::default()),
                    Some('m') => look.change(&params),
                    _ => {}
                }
            }
            Some('7') => kept = (row, col),
            Some('8') => (row, col) = kept,
            // Graphics and clipboard strings run to their terminator.
            Some('_' | ']') => while chars.next().is_some_and(|c| c != '\\' && c != '\x07') {},
            _ => {}
        }
    }
    rows
}

#[test]
fn a_joined_picture_takes_two_cells_of_the_replay() {
    let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
    for name in [family, "\u{1f44d}\u{1f3fd}"] {
        // Drawn over later, in the cells it has and no others.
        let rows = replayed(&format!("\x1b[1;1H{name}{name}|\x1b[1;1HPLAY"));
        let text: String = rows[0].iter().filter_map(|cell| cell.text).collect();
        assert_eq!(text.trim_end(), "PLAY|", "{name}");
    }
}

pub(super) struct Term {
    pub(super) master: std::fs::File,
    pub(super) slave: OwnedFd,
    pub(super) out: Arc<Mutex<Vec<u8>>>,
    pub(super) child: Child,
    pub(super) dir: Scratch,
    pub(super) trace: PathBuf,
    pub(super) loaded_before: usize,
    /// The terminal's modes before the player started.
    pub(super) found: (u32, u32, u32),
}

fn loads(trace: &Path) -> usize {
    let log = std::fs::read_to_string(trace).unwrap_or_default();
    log.lines().filter(|l| *l == "file loaded").count()
}

/// How a cell is drawn.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Look {
    pub(super) text: Option<String>,
    pub(super) ground: Option<String>,
    pub(super) bold: bool,
    pub(super) dim: bool,
    pub(super) underlined: bool,
    pub(super) reversed: bool,
}

impl Look {
    /// Take in the parameters of one `CSI ... m`.
    fn change(&mut self, params: &str) {
        let mut codes = params.split(';');
        while let Some(code) = codes.next() {
            // `38;2;r;g;b` or `38;5;n`.
            let mut colour = || match codes.next() {
                Some("2") => Some(codes.by_ref().take(3).collect::<Vec<_>>().join(";")),
                _ => codes.next().map(str::to_owned),
            };
            match code {
                "" | "0" => *self = Look::default(),
                "1" => self.bold = true,
                "2" => self.dim = true,
                "4" => self.underlined = true,
                "7" => self.reversed = true,
                "22" => (self.bold, self.dim) = (false, false),
                "24" => self.underlined = false,
                "27" => self.reversed = false,
                "38" => self.text = colour(),
                "48" => self.ground = colour(),
                "39" => self.text = None,
                "49" => self.ground = None,
                "58" => drop(colour()),
                "59" => {}
                other => match other.parse() {
                    Ok(30..=37 | 90..=97) => self.text = Some(other.into()),
                    Ok(40..=47 | 100..=107) => self.ground = Some(other.into()),
                    Ok(3 | 5 | 6 | 8 | 9 | 23 | 25 | 28 | 29) => {}
                    _ => panic!("the fake terminal does not know CSI {params} m"),
                },
            }
        }
    }
}

/// One cell of the screen. The second half of a wide letter has no text.
#[derive(Clone, Debug)]
pub(super) struct Cell {
    pub(super) text: Option<char>,
    pub(super) look: Look,
}

impl Default for Cell {
    fn default() -> Self {
        Cell {
            text: Some(' '),
            look: Look::default(),
        }
    }
}

/// A folder for one test. It goes with its owner, also when the test fails.
pub(super) struct Scratch(PathBuf);

impl std::ops::Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A new folder each time: tests run side by side, and two may choose one name.
pub(super) fn scratch(name: &str) -> Scratch {
    static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}-{made}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("config")).unwrap();
    Scratch(dir)
}

pub(super) fn termios(fd: &OwnedFd) -> (u32, u32, u32) {
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::tcgetattr(fd.as_raw_fd(), &mut t) }, 0);
    (t.c_iflag, t.c_oflag, t.c_lflag)
}

// Keep protocol headers and terminal text. Pixel payloads can contain
// apparent key labels and dialogue counts, and dwarf the actual UI trace.
#[derive(Default)]
struct Capture {
    graphics: bool,
    pixels: bool,
}

impl Capture {
    fn append(&mut self, out: &mut Vec<u8>, mut bytes: &[u8]) {
        while let Some((&byte, rest)) = bytes.split_first() {
            if self.pixels {
                let Some(i) = bytes.iter().position(|&b| b == 0x1b) else {
                    return;
                };
                self.pixels = false;
                bytes = &bytes[i..];
                continue;
            }
            out.push(byte);
            if byte == 0x1b {
                self.graphics = false;
            } else if byte == b'G' && out.ends_with(b"\x1b_G") {
                self.graphics = true;
            } else if self.graphics && byte == b';' {
                self.pixels = true;
            }
            bytes = rest;
        }
    }
}

#[test]
fn split_pixels_never_satisfy_text_assertions() {
    let mut trace = Vec::new();
    let mut capture = Capture::default();
    for byte in b"\x1b_Ga=T;ENG1/2\x1b\\\x1b_Gm=0;PAUSE\x1b\\real label" {
        capture.append(&mut trace, &[*byte]);
    }
    assert_eq!(trace, b"\x1b_Ga=T;\x1b\\\x1b_Gm=0;\x1b\\real label");
}

impl Term {
    pub(super) fn spawn(name: &str, kitty: bool, args: &[&str], stdin: Stdio, env: &[(&str, &str)]) -> Term {
        Self::spawn_with_output(name, kitty, args, stdin, Stdio::piped(), false, env)
    }

    pub(super) fn spawn_with_output(
        name: &str,
        kitty: bool,
        args: &[&str],
        stdin: Stdio,
        stdout: Stdio,
        stderr_on_tty: bool,
        env: &[(&str, &str)],
    ) -> Term {
        let dir = scratch(name);
        let quirk = |name| env.contains(&(name, "1"));
        let answers = !quirk(NO_ANSWER);
        let pixels = !quirk(NO_PIXELS);
        let hints = !quirk(NO_HINTS);
        let colours: &[u8] = if quirk(LIGHT) {
            b"\x1b]10;rgb:2020/2020/2020\x1b\\\x1b]11;rgb:fafa/f8f8/f4f4\x1b\\"
        } else {
            b"\x1b]10;rgb:d8d8/d8d8/d8d8\x1b\\\x1b]11;rgb:1010/1010/1414\x1b\\"
        };
        let (mut m, mut s) = (0, 0);
        let ws = libc::winsize {
            ws_row: 40,
            ws_col: 120,
            ws_xpixel: if pixels { 1200 } else { 0 },
            ws_ypixel: if pixels { 800 } else { 0 },
        };
        assert_eq!(
            unsafe { libc::openpty(&mut m, &mut s, std::ptr::null_mut(), std::ptr::null(), &ws) },
            0
        );
        let master = unsafe { std::fs::File::from_raw_fd(m) };
        let slave = unsafe { OwnedFd::from_raw_fd(s) };
        let slave_raw = slave.as_raw_fd();
        let mut cmd = match env.iter().find(|(k, _)| *k == SHELL_JOB) {
            Some((_, script)) => {
                let mut shell = Command::new("bash");
                shell.args(["-mc", script, BIN]);
                shell
            }
            None => Command::new(BIN),
        };
        cmd.args(args)
            .stdin(stdin)
            .stdout(stdout)
            .stderr(if stderr_on_tty {
                Stdio::from(slave.try_clone().unwrap())
            } else {
                Stdio::piped()
            })
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .env("XDG_STATE_HOME", dir.join("state"))
            .env_remove("NO_COLOR")
            .env_remove("SSH_CONNECTION")
            .env_remove("TMUX")
            .env_remove("ZELLIJ")
            .env_remove("STY")
            .env("KINETTY_NO_SHM", "1");
        let shared = quirk(SHARED);
        if shared {
            cmd.env_remove("KINETTY_NO_SHM");
        }
        let trace = match env.iter().find(|(k, _)| *k == "KINETTY_TRACE") {
            Some((_, path)) => PathBuf::from(path),
            None => dir.join("trace"),
        };
        cmd.env("KINETTY_TRACE", &trace);
        for (k, v) in env {
            cmd.env(k, v);
        }
        unsafe {
            cmd.pre_exec(move || {
                if libc::setsid() < 0 || libc::ioctl(slave_raw, libc::TIOCSCTTY, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let loaded_before = loads(&trace);
        let found = termios(&slave);
        let child = cmd.spawn().unwrap();
        let out = Arc::new(Mutex::new(Vec::new()));
        {
            let reader = master.try_clone().unwrap();
            let mut writer = master.try_clone().unwrap();
            let link = env.iter().find(|(k, _)| *k == LINK).map(|(_, v)| {
                let (rate, trip) = v.split_once(' ').unwrap();
                (rate.parse::<f64>().unwrap() * 1e6, trip.parse().unwrap())
            });
            let mut reader: Box<dyn Read + Send> = match link {
                Some((rate, _)) => Box::new(Link::new(reader, rate)),
                None => Box::new(reader),
            };
            let (tell, told) = std::sync::mpsc::channel::<(Instant, Vec<u8>)>();
            std::thread::spawn(move || {
                for (at, answer) in told {
                    std::thread::sleep(at.saturating_duration_since(Instant::now()));
                    if writer.write_all(&answer).is_err() {
                        return;
                    }
                }
            });
            let trip = Duration::from_millis(link.map_or(0, |(_, trip)| trip));
            let out = out.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 65536];
                let mut scanned = 0usize;
                let mut asked = 0usize;
                let mut capture = Capture::default();
                let mut unread = Vec::new();
                loop {
                    let n = match reader.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => n,
                    };
                    if shared {
                        unread.extend_from_slice(&buf[..n]);
                        take_shared(&mut unread);
                    }
                    let mut o = out.lock().unwrap();
                    capture.append(&mut o, &buf[..n]);
                    // Answer each new DA1 probe: graphics OK (no shm), then DA1.
                    let from = scanned.saturating_sub(2);
                    let probes = o[from..].windows(3).filter(|w| w == b"\x1b[c").count();
                    scanned = o.len();
                    let marks = if link.is_some() {
                        queries(&o, &mut asked)
                    } else {
                        Vec::new()
                    };
                    drop(o);
                    let mut answer = Vec::new();
                    let ok = |answer: &mut Vec<u8>, id: u32| write!(answer, "\x1b_Gi={id};OK\x1b\\").unwrap();
                    for id in marks.into_iter().filter(|id| *id >= 3_000_000) {
                        ok(&mut answer, id);
                    }
                    for _ in 0..if answers { probes } else { 0 } {
                        if kitty {
                            for (id, known) in [(1, true), (2, shared), (3, hints), (4, link.is_some())] {
                                // Some terminals say more than they were asked.
                                if known {
                                    write!(answer, "\x1b_Gi={},I=0;OK\x1b\\", 2_000_000 + id).unwrap();
                                }
                            }
                            answer.extend_from_slice(colours);
                        }
                        answer.extend_from_slice(b"\x1b[?62;4c");
                    }
                    if !answer.is_empty() {
                        let _ = tell.send((Instant::now() + trip, answer));
                    }
                }
            });
        }
        Term {
            master,
            slave,
            out,
            child,
            dir,
            trace,
            loaded_before,
            found,
        }
    }

    /// Media is open and on screen. The blank frame drawn before that would
    /// let a test type too early.
    pub(super) fn playing(&mut self) -> bool {
        let start = Instant::now();
        while loads(&self.trace) <= self.loaded_before {
            if start.elapsed() > PATIENCE || self.child.try_wait().unwrap().is_some() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.wait_for("\x1b_Ga=T")
    }

    pub(super) fn output(&self) -> String {
        String::from_utf8_lossy(&self.out.lock().unwrap()).into_owned()
    }

    pub(super) fn wait_for(&self, needle: &str) -> bool {
        self.wait_for_within(needle, PATIENCE)
    }

    /// For what has to come this soon, on a machine that is not busy.
    pub(super) fn wait_for_within(&self, needle: &str, limit: Duration) -> bool {
        let start = Instant::now();
        while start.elapsed() < limit {
            let found = self
                .out
                .lock()
                .unwrap()
                .windows(needle.len())
                .any(|w| w == needle.as_bytes());
            if found {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        false
    }

    /// The text a person sees, row by row.
    pub(super) fn screen(&self) -> Vec<String> {
        let text = |row: Vec<Cell>| row.iter().filter_map(|c| c.text).collect::<String>();
        let rows = self.cells().into_iter().map(text);
        rows.map(|r| r.trim_end().to_owned()).collect()
    }

    /// The screen, replayed from the drawing commands.
    pub(super) fn cells(&self) -> Vec<Vec<Cell>> {
        let mut rows = replayed(&self.output());
        // SAFETY: the slave is open and the call fills a winsize we own.
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::ioctl(self.slave.as_raw_fd(), libc::TIOCGWINSZ, &mut ws) },
            0
        );
        rows.truncate(ws.ws_row.into());
        rows.iter_mut().for_each(|r| r.truncate(ws.ws_col.into()));
        rows
    }

    pub(super) fn see(&self, what: &str, done: impl Fn(&[String]) -> bool) -> Vec<String> {
        let start = Instant::now();
        loop {
            let screen = self.screen();
            if done(&screen) {
                return screen;
            }
            assert!(
                start.elapsed() < PATIENCE,
                "{what} not on screen:\n{}",
                screen.join("\n").trim_end()
            );
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    pub(super) fn sees(&self, text: &str) -> Vec<String> {
        self.see(text, |rows| rows.iter().any(|r| r.contains(text)))
    }

    pub(super) fn resize(&self, cols: u16, rows: u16) {
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: cols * 10,
            ws_ypixel: rows * 20,
        };
        // SAFETY: the slave is open and ws is a complete winsize.
        assert_eq!(unsafe { libc::ioctl(self.slave.as_raw_fd(), libc::TIOCSWINSZ, &ws) }, 0);
    }

    pub(super) fn send(&mut self, bytes: &[u8]) {
        self.master.write_all(bytes).unwrap();
    }

    /// Press Esc, and wait until the player has read it: with a key right
    /// behind, it would be Alt and that key.
    pub(super) fn escape(&mut self) {
        let log = std::fs::read_to_string(&self.trace).unwrap_or_default();
        let before = log.lines().filter(|l| *l == "raw Esc").count();
        self.send(b"\x1b");
        wait_for_trace(&self.trace, "raw Esc", before + 1);
    }

    pub(super) fn wait_exit(&mut self) -> Option<i32> {
        let start = Instant::now();
        while start.elapsed() < PATIENCE {
            if let Some(status) = self.child.try_wait().unwrap() {
                use std::os::unix::process::ExitStatusExt;
                return status.code().or(status.signal().map(|s| 128 + s));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }

    pub(super) fn stderr(&mut self) -> String {
        let mut s = String::new();
        self.child.stderr.take().unwrap().read_to_string(&mut s).unwrap();
        s
    }

    pub(super) fn stdout(&mut self) -> String {
        let mut s = String::new();
        self.child.stdout.take().unwrap().read_to_string(&mut s).unwrap();
        s
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) const QUIET: [&str; 4] = ["--set", "engine.options.ao=null", "--set", "engine.options.hwdec=no"];

pub(super) fn args<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    let mut v: Vec<&str> = QUIET.to_vec();
    v.extend_from_slice(extra);
    v
}

/// Width and height of the newest picture sent.
pub(super) fn picture(t: &Term) -> (u32, u32) {
    let output = t.output();
    let last = output.rsplit("\x1b_Ga=T,").next().unwrap();
    let field = |name: &str| {
        let value = last.split(',').find_map(|f| f.strip_prefix(name)).unwrap();
        value.parse().unwrap()
    };
    (field("s="), field("v="))
}

/// Noise that no compression makes small, at 25 pictures a second.
pub(super) const NOISE: &str = "av://lavfi:testsrc2=size=640x360:rate=25:duration=30,noise=alls=40:allf=t";

/// What waits for whoever reads the terminal next.
pub(super) fn unread(t: &Term) -> String {
    let fd = t.slave.as_raw_fd();
    let mut modes: libc::termios = unsafe { std::mem::zeroed() };
    let mut count = 0;
    // SAFETY: the slave is open, and the structures live through the calls.
    unsafe {
        libc::tcgetattr(fd, &mut modes);
        let found = modes;
        // Unfinished lines count only without line editing.
        modes.c_lflag &= !libc::ICANON;
        libc::tcsetattr(fd, libc::TCSANOW, &modes);
        libc::ioctl(fd, libc::FIONREAD, &mut count);
        let mut buf = vec![0u8; count as usize];
        if count > 0 {
            libc::read(fd, buf.as_mut_ptr().cast(), buf.len());
        }
        libc::tcsetattr(fd, libc::TCSANOW, &found);
        String::from_utf8_lossy(&buf).into_owned()
    }
}

/// The value a player option was last given.
pub(super) fn last_set<'a>(log: &'a str, name: &str) -> Option<&'a str> {
    let set = format!("set {name} ");
    log.lines().rev().find_map(|l| l.strip_prefix(&set))
}

pub(super) fn wait_for_trace(trace: &Path, event: &str, count: usize) {
    let start = Instant::now();
    while std::fs::read_to_string(trace)
        .unwrap_or_default()
        .lines()
        .filter(|l| l.starts_with(event))
        .count()
        < count
    {
        let log = || std::fs::read_to_string(trace).unwrap_or_default();
        assert!(
            start.elapsed() < PATIENCE,
            "missing {event} occurrence {count}\n{}",
            log()
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Wait for so many new pictures, on a machine as busy as it may be.
pub(super) fn more_pictures(t: &Term, count: usize) {
    let pictures = || t.output().matches("a=T,").count();
    let (start, before) = (Instant::now(), pictures());
    while pictures() < before + count {
        let log = std::fs::read_to_string(&t.trace).unwrap_or_default();
        let seen = pictures() - before;
        assert!(start.elapsed() < PATIENCE, "only {seen} pictures\n{log}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn manifest(dir: &Path, source: &str, extra: &str, sock: Option<&Path>) -> (PathBuf, PathBuf) {
    let result = dir.join("result.json");
    let path = dir.join("session.json");
    let body = format!(
        r#"{{"contract":1,"source":"{source}","title":"Fixture","events":{},"result":"{}",
            "options":{{"ao":"null","hwdec":"no"}},
            "skips":[{{"kind":"opening","start":1,"end":3}}],"next":true{extra}}}"#,
        serde_json::to_string(&sock).unwrap(),
        result.display()
    );
    private(&path, &body);
    (path, result)
}

/// Write a file that nobody else can read, whatever is usual here. The player
/// takes no other manifest.
pub(super) fn private(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// Serve a directory over HTTP/1.1 on loopback, one thread per connection.
pub(super) fn serve(dir: &Path) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let dir = dir.to_owned();
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let dir = dir.clone();
            let counter = counter.clone();
            std::thread::spawn(move || {
                use std::io::BufRead;
                let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
                let mut stream = stream;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let path = line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .trim_start_matches('/')
                        .to_string();
                    loop {
                        let mut h = String::new();
                        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                            break;
                        }
                    }
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let body = std::fs::read(dir.join(path.split('?').next().unwrap_or(""))).ok();
                    let (status, body) = match body {
                        Some(b) => ("200 OK", b),
                        None => ("404 Not Found", Vec::new()),
                    };
                    let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n", body.len());
                    if stream
                        .write_all(head.as_bytes())
                        .and_then(|_| stream.write_all(&body))
                        .is_err()
                    {
                        return;
                    }
                }
            });
        }
    });
    (base, hits)
}

/// How much of a film a server sends.
pub(super) enum Arrives {
    Whole,
    /// Its last tenth, where the index is, and its first half. The part between
    /// them never does, and the server keeps the connection.
    WithGap,
    /// Whole at first and then so many hundredths of it, as if that were all,
    /// and the index at its end.
    Until(Arc<std::sync::atomic::AtomicBool>, usize),
    /// Whole, but as long as this holds it stops after so many hundredths.
    Held(Arc<std::sync::atomic::AtomicBool>, usize),
}

/// Serve a film from any place in it.
pub(super) fn serve_film(film: &str, arrives: Arrives) -> String {
    use std::io::BufRead;
    let body = Arc::new(std::fs::read(film).unwrap());
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/film.mkv", listener.local_addr().unwrap());
    let arrives = Arc::new(arrives);
    let answer = move |mut stream: std::net::TcpStream, body: Arc<Vec<u8>>, arrives: Arc<Arrives>| {
        let mut lines = std::io::BufReader::new(stream.try_clone().unwrap()).lines();
        let head = lines.by_ref().map_while(Result::ok).take_while(|l| !l.is_empty());
        let from = head
            .filter_map(|l| {
                let range = l.to_lowercase().strip_prefix("range: bytes=")?.to_owned();
                range.split('-').next()?.parse().ok()
            })
            .last()
            .unwrap_or(0usize);
        let size = body.len();
        let (end, index) = match &*arrives {
            Arrives::WithGap => (50, 90),
            Arrives::Until(gone, end) if gone.load(std::sync::atomic::Ordering::SeqCst) => (*end, 98),
            _ => (100, 100),
        };
        let to = if from >= size / 100 * index {
            size
        } else {
            from.max(size * end / 100)
        };
        let length = size - from;
        let range = format!(
            "Content-Range: bytes {from}-{}/{size}\r\nAccept-Ranges: bytes",
            size - 1
        );
        let head = format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {length}\r\n{range}\r\n\r\n");
        let _ = stream.write_all(head.as_bytes());
        let mut from = from;
        // The index at the end always comes.
        if let Arrives::Held(held, part) = &*arrives
            && from < size * part / 100
        {
            let stop = size * part / 100;
            let _ = stream.write_all(&body[from..stop]);
            while held.load(std::sync::atomic::Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(5));
            }
            from = stop;
        }
        let _ = stream.write_all(&body[from..to]);
        if matches!(*arrives, Arrives::Until(..)) {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        // Ends when the player hangs up.
        let _ = lines.next();
    };
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (body, arrives) = (body.clone(), arrives.clone());
            std::thread::spawn(move || answer(stream, body, arrives));
        }
    });
    base
}

/// A yt-dlp of our own. `found` is what it prints for the page `/watch`; it
/// fails on others. Returns the PATH that finds it, the file it notes its
/// questions in and the folder of both.
pub(super) fn ytdlp(name: &str, found: Option<String>) -> (String, PathBuf, Scratch) {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch(&format!("{name}-bin"));
    let program = dir.join("yt-dlp");
    let log = dir.join("asked");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\ncase \"$*\" in */watch*) {};; esac\nexit 1\n",
            log.display(),
            found.map_or(":".into(), |json| format!("echo '{json}'; exit 0"))
        ),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    (
        format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()),
        log,
        dir,
    )
}

pub(super) fn ffmpeg(args: &[&str], to: &Path) {
    let run = Command::new("ffmpeg")
        .args(["-v", "error", "-y"])
        .args(args)
        .arg(to)
        .status();
    assert!(run.unwrap().success(), "{}", to.display());
}

/// A folder on a disk that never answers, as a server that is gone leaves it.
/// None where nobody may make one, which `CI` accepts only in a container.
pub(super) struct Dead {
    folder: PathBuf,
    /// Holds what the kernel asks of the disk, unread.
    _asked: std::os::unix::net::UnixStream,
}

impl Dead {
    pub(super) fn disk(folder: &Path) -> Option<Self> {
        std::fs::create_dir_all(folder).unwrap();
        let (asked, given) = std::os::unix::net::UnixStream::pair().unwrap();
        // SAFETY: the descriptor is open; the child is to have it.
        assert_eq!(unsafe { libc::fcntl(given.as_raw_fd(), libc::F_SETFD, 0) }, 0);
        let made = Command::new("fusermount3")
            .args(["-o", "fsname=dead", "--"])
            .arg(folder)
            .env("_FUSE_COMMFD", given.as_raw_fd().to_string())
            .stderr(Stdio::null())
            .status();
        let made = made.is_ok_and(|made| made.success());
        // A container has no way to make one.
        let could = std::env::var_os("CI").is_some() && Path::new("/dev/fuse").exists();
        assert!(made || !could, "fusermount3 is missing or refused");
        made.then(|| Dead {
            folder: folder.to_owned(),
            _asked: asked,
        })
    }
}

impl Drop for Dead {
    fn drop(&mut self) {
        let _ = Command::new("fusermount3")
            .args(["-u", "-z"])
            .arg(&self.folder)
            .status();
    }
}

pub(super) fn paused(name: &str, extra: &[&str], cols: u16, rows: u16) -> Term {
    let mut t = Term::spawn(name, true, &args(extra), Stdio::null(), &[]);
    assert!(t.playing());
    t.send(b" ");
    wait_for_trace(&t.trace, "cycle pause", 1);
    let before = (t.sees("PAUSE").len(), t.output().matches("PAUSE").count());
    t.resize(cols, rows);
    // What stands there after a change of size was drawn anew.
    t.see("the resized controls", |s| {
        let drawn = t.output().matches("PAUSE").count();
        (before.0 == s.len() || drawn > before.1) && s.iter().any(|r| r.contains("PAUSE"))
    });
    t
}

/// A clip with a caption file beside it, in the encoding given.
pub(super) fn captioned(name: &str, captions: &[u8]) -> (Scratch, String) {
    let dir = scratch(name);
    let video = dir.join("talk.mkv");
    std::fs::copy(clip(30), &video).unwrap();
    std::fs::write(dir.join("talk.srt"), captions).unwrap();
    let video = video.to_str().unwrap().to_owned();
    (dir, video)
}

pub(super) const STATION: &str = "1\n00:00:03,000 --> 00:00:08,000\nMeet me at the station\n\n\
    2\n00:00:03,000 --> 00:00:05,000\nPLATFORM 3\n\n\
    3\n00:00:08,250 --> 00:00:10,000\nIf 2 < 3 then take the train\n\n\
    4\n00:00:15,000 --> 00:00:16,000\nLast <i>station</i>\n";

/// How bright a film is in each of its pictures: at the place that carries the
/// number of the picture, and at its brightest in the lower part, where captions
/// stand.
pub(super) fn brightness(file: &Path) -> Vec<(u8, u8)> {
    let raw = file.with_extension("gray");
    let small = "scale=64:36:flags=area,format=gray";
    ffmpeg(
        &[
            "-i",
            file.to_str().unwrap(),
            "-vf",
            small,
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
        ],
        &raw,
    );
    let raw = std::fs::read(raw).unwrap();
    let (pictures, _) = raw.as_chunks::<{ 64 * 36 }>();
    let low = |p: &[u8]| *p[64 * 24..].iter().max().unwrap();
    pictures.iter().map(|p| (p[64 * 8 + 32], low(p))).collect()
}

pub(super) fn mp4s(dir: &Path) -> Vec<String> {
    let names = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<String> = names.filter(|n| n.ends_with(".mp4") || n.contains(".part")).collect();
    names.sort();
    names
}
