//! The player against a fake terminal: a PTY whose master side answers the
//! Kitty graphics query the way kitty does. Media comes from libavfilter
//! test sources, so no fixture files are needed.

use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const BIN: &str = env!("CARGO_BIN_EXE_kinetty");
const SOURCE: &str = "av://lavfi:testsrc2=size=320x180:rate=25:duration=30";

/// A seekable clip with video, audio and two chapters, made once per run.
fn clip(seconds: u32) -> String {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("fixture-{seconds}s.mkv"));
    if !path.exists() {
        let tag = format!("{:?}", std::thread::current().id()).replace(['(', ')'], "");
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
const NO_ANSWER: &str = "TEST_TERMINAL_NEVER_ANSWERS";
const NO_PIXELS: &str = "TEST_TERMINAL_REPORTS_NO_PIXELS";
const NO_HINTS: &str = "TEST_TERMINAL_KNOWS_NO_USAGE_HINTS";
const LIGHT: &str = "TEST_TERMINAL_IS_LIGHT";
/// It takes pictures from shared memory and removes each once it has read it.
const SHARED: &str = "TEST_TERMINAL_SHARES_MEMORY";
/// Reach the terminal over a link of so many megabytes a second and so many
/// milliseconds there and back, `6 40`. A megabyte is under way, as with ssh.
/// This terminal reads PNG and answers every query.
const LINK: &str = "TEST_TERMINAL_LINK";
/// A script for a job-control shell that starts the player as `"$0" "$@"`.
const SHELL_JOB: &str = "TEST_SHELL_JOB";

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
const TAKEN: &str = "\x1b[?1049h";

/// How long something that has to happen may take on a busy machine. Nothing
/// that must not happen waits this long.
const PATIENCE: Duration = Duration::from_secs(30);

struct Term {
    master: std::fs::File,
    slave: OwnedFd,
    out: Arc<Mutex<Vec<u8>>>,
    child: Child,
    dir: PathBuf,
    trace: PathBuf,
    loaded_before: usize,
    /// The terminal's modes before the player started.
    found: (u32, u32, u32),
}

fn loads(trace: &Path) -> usize {
    let log = std::fs::read_to_string(trace).unwrap_or_default();
    log.lines().filter(|l| *l == "file loaded").count()
}

/// A new folder each time: tests run side by side, and two may choose one name.
fn scratch(name: &str) -> PathBuf {
    static MADE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let made = MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}-{made}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("config")).unwrap();
    dir
}

fn termios(fd: &OwnedFd) -> (u32, u32, u32) {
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
    fn spawn(name: &str, kitty: bool, args: &[&str], stdin: Stdio, env: &[(&str, &str)]) -> Term {
        Self::spawn_with_output(name, kitty, args, stdin, Stdio::piped(), false, env)
    }

    fn spawn_with_output(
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
                                if known {
                                    ok(&mut answer, 2_000_000 + id);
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
    fn playing(&self, limit: Duration) -> bool {
        let limit = limit.max(PATIENCE);
        let start = Instant::now();
        while loads(&self.trace) <= self.loaded_before {
            if start.elapsed() > limit {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        self.wait_for("\x1b_Ga=T", limit)
    }

    fn output(&self) -> String {
        String::from_utf8_lossy(&self.out.lock().unwrap()).into_owned()
    }

    fn wait_for(&self, needle: &str, limit: Duration) -> bool {
        let limit = limit.max(PATIENCE);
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

    /// The text a person sees, row by row, replayed from the drawing commands.
    fn screen(&self) -> Vec<String> {
        let bytes = self.output();
        let mut rows = vec![vec![' '; 240]; 80];
        let (mut row, mut col) = (0usize, 0usize);
        let mut chars = bytes.chars();
        while let Some(c) = chars.next() {
            if c != '\x1b' {
                let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                if w > 0 && row < rows.len() && col + w <= rows[row].len() {
                    rows[row][col] = c;
                    rows[row][col + 1..col + w].fill('\0');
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
                        Some('J') => rows.iter_mut().for_each(|r| r.fill(' ')),
                        Some('K') => rows[row].fill(' '),
                        _ => {}
                    }
                }
                // Graphics and clipboard strings run to their terminator.
                Some('_' | ']') => while chars.next().is_some_and(|c| c != '\\' && c != '\x07') {},
                _ => {}
            }
        }
        // SAFETY: the slave is open and the call fills a winsize we own.
        let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::ioctl(self.slave.as_raw_fd(), libc::TIOCGWINSZ, &mut ws) },
            0
        );
        rows.iter()
            .take(ws.ws_row.into())
            .map(|r| {
                let cells = r.iter().take(ws.ws_col.into()).filter(|c| **c != '\0');
                cells.collect::<String>().trim_end().to_owned()
            })
            .collect()
    }

    fn see(&self, what: &str, done: impl Fn(&[String]) -> bool) -> Vec<String> {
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

    fn sees(&self, text: &str) -> Vec<String> {
        self.see(text, |rows| rows.iter().any(|r| r.contains(text)))
    }

    fn resize(&self, cols: u16, rows: u16) {
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: cols * 10,
            ws_ypixel: rows * 20,
        };
        // SAFETY: the slave is open and ws is a complete winsize.
        assert_eq!(unsafe { libc::ioctl(self.slave.as_raw_fd(), libc::TIOCSWINSZ, &ws) }, 0);
    }

    fn send(&mut self, bytes: &[u8]) {
        self.master.write_all(bytes).unwrap();
    }

    fn wait_exit(&mut self, limit: Duration) -> Option<i32> {
        let limit = limit.max(PATIENCE);
        let start = Instant::now();
        while start.elapsed() < limit {
            if let Some(status) = self.child.try_wait().unwrap() {
                use std::os::unix::process::ExitStatusExt;
                return status.code().or(status.signal().map(|s| 128 + s));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        None
    }

    fn stderr(&mut self) -> String {
        let mut s = String::new();
        self.child.stderr.take().unwrap().read_to_string(&mut s).unwrap();
        s
    }

    fn stdout(&mut self) -> String {
        let mut s = String::new();
        self.child.stdout.take().unwrap().read_to_string(&mut s).unwrap();
        s
    }
}

impl Drop for Term {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const QUIET: [&str; 4] = ["--set", "engine.options.ao=null", "--set", "engine.options.hwdec=no"];

fn args<'a>(extra: &[&'a str]) -> Vec<&'a str> {
    let mut v: Vec<&str> = QUIET.to_vec();
    v.extend_from_slice(extra);
    v
}

#[test]
fn refuses_a_terminal_without_graphics_and_restores_it() {
    let mut t = Term::spawn("nographics", false, &args(&[SOURCE]), Stdio::null(), &[]);
    let before = termios(&t.slave);
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(1));
    let err = t.stderr();
    assert!(err.contains("Kitty graphics"), "{err}");
    assert!(err.contains("windowed player"), "recovery hint missing: {err}");
    assert_eq!(termios(&t.slave), before);
    assert!(!t.output().contains(TAKEN), "the shell's screen was touched");
    assert_eq!(t.stdout(), "");
}

#[test]
fn help_shows_jump_keys_over_video() {
    let source = clip(30);
    let mut t = Term::spawn("help", true, &args(&[&source]), Stdio::null(), &[]);
    let wait = Duration::from_secs(5);
    assert!(t.wait_for("skip opening", wait));
    t.send(b" ?");
    assert!(t.wait_for("Keys and commands", wait));
    // The panel stands beside the picture, which keeps its own columns.
    let screen = t.sees("Previous position");
    let line = |r: &String| r.chars().nth(73) == Some('│');
    assert!(screen[1..39].iter().all(line), "{screen:?}");
    assert!(t.wait_for("Alt-h", wait));
    assert!(t.wait_for("Alt-l", wait));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
}

#[test]
fn theme_picker_previews_cancels_and_applies() {
    let source = clip(30);
    let mut t = Term::spawn("theme", true, &args(&[&source]), Stdio::null(), &[]);
    let wait = Duration::from_secs(5);
    assert!(t.wait_for("skip opening", wait));
    t.send(b":colo\r");
    assert!(t.wait_for("tokyo-night", wait));
    t.send(b"j");
    assert!(t.wait_for("38;2;136;57;239", wait));
    t.send(b"h");
    t.send(b":theme\rk");
    assert!(t.wait_for("38;2;122;162;247", wait));
    t.send(b"\r?");
    assert!(t.wait_for("38;2;192;202;245", wait));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));

    // The pick is saved, and the next launch opens with it.
    let config = t.dir.join("config");
    let saved = std::fs::read_to_string(config.join("kinetty/config.toml")).unwrap();
    assert_eq!(saved, "[theme]\nname = \"tokyo-night\"\n");
    let home = config.to_str().unwrap().to_owned();
    let mut t = Term::spawn(
        "theme-again",
        true,
        &args(&[&source]),
        Stdio::null(),
        &[("XDG_CONFIG_HOME", &home)],
    );
    assert!(t.wait_for("skip opening", wait));
    t.send(b"?");
    assert!(t.wait_for("38;2;192;202;245", wait));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
}

#[test]
fn a_refused_save_still_applies_and_the_next_one_replaces_it() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("refused-save");
    let config = dir.join("config.toml");
    std::fs::write(&config, "# mine\n").unwrap();
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o444)).unwrap();
    let file = config.to_str().unwrap().to_owned();
    let mut t = Term::spawn(
        "refused-tty",
        true,
        &args(&["--config", &file, &clip(30)]),
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.wait_for("skip opening", wait));
    // tokyo-night is the last row; help shows its text colour.
    t.send(b":theme\rk\r");
    assert!(t.wait_for("is read-only", wait));
    t.send(b"?");
    t.sees("Keys and commands");
    assert!(t.wait_for("38;2;192;202;245", wait));
    t.send(b"\x1b");
    t.see("help closed", |s| !s.iter().any(|r| r.contains("Keys and commands")));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "# mine\n");

    // Neither pick nor step is in the file, and reading it again keeps both.
    t.send(b"o");
    t.sees("Subtitles");
    t.send(b"l");
    wait_for_trace(&t.trace, "say Not saved", 2);
    t.send(b"\x1b");
    t.see("the panel closed", |s| !s.iter().any(|r| r.contains("Subtitles")));
    t.send(b":so\r");
    wait_for_trace(&t.trace, "say Settings reloaded", 1);
    let log = std::fs::read_to_string(&t.trace).unwrap();
    assert_eq!(last_set(&log, "sub-scale"), Some("1.1"), "{log}");
    t.send(b":theme\r");
    t.see("tokyo-night is active", |s| {
        s.iter().any(|r| r.contains("* ■ tokyo-night"))
    });
    t.send(b"\x1b");
    t.see("the menu closed", |s| !s.iter().any(|r| r.contains("tokyo-night")));

    // Once the file can be written, the next pick goes in and a reload keeps it.
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o644)).unwrap();
    // The menu opens on the active theme, one row below solarized-light.
    t.send(b":theme\rk\r");
    becomes(&config, "# mine\n\n[theme]\nname = \"solarized-light\"\n");
    t.send(b":so\r");
    wait_for_trace(&t.trace, "say Settings reloaded", 2);
    t.send(b":theme\r");
    t.see("solarized-light is active", |s| {
        s.iter().any(|r| r.contains("* ■ solarized-light"))
    });
    t.send(b"\x1b");
    t.see("the menu closed", |s| !s.iter().any(|r| r.contains("tokyo-night")));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_edit_to_a_file_the_player_cannot_write_is_read_again() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("read-only");
    let config = dir.join("config.toml");
    let mode = |mode| std::fs::set_permissions(&config, std::fs::Permissions::from_mode(mode)).unwrap();
    let write = |text: &str| {
        if config.exists() {
            mode(0o644);
        }
        std::fs::write(&config, text).unwrap();
        mode(0o444);
    };
    std::fs::write(&config, "[subtitles]\nscale = 1.0\n").unwrap();
    let file = config.to_str().unwrap().to_owned();
    let film = clip(30);
    let all = args(&["--config", &file, &film]);
    let mut t = Term::spawn("read-only-tty", true, &all, Stdio::null(), &[]);
    let wait = Duration::from_secs(8);
    assert!(t.playing(wait));
    // Saved from here, and taken back in an editor.
    t.send(b"o");
    t.sees("Subtitles");
    t.send(b"l");
    wait_for_trace(&t.trace, "set sub-scale", 1);
    let start = Instant::now();
    while std::fs::read_to_string(&config).unwrap().contains("= 1.0\n") {
        assert!(start.elapsed() < wait, "the size was never saved");
        std::thread::sleep(Duration::from_millis(20));
    }
    t.send(b"\x1b");
    t.see("the panel closed", |s| !s.iter().any(|r| r.contains("Subtitles")));
    write("[subtitles]\nscale = 1.0\n");
    t.send(b":so\r");
    wait_for_trace(&t.trace, "say Settings reloaded", 1);
    let log = std::fs::read_to_string(&t.trace).unwrap();
    assert_eq!(last_set(&log, "sub-scale"), Some("1"), "{log}");
    // Edited, and then the player fails to save something else.
    write("[subtitles]\nscale = 2.0\n");
    t.send(b":theme\rk\r");
    wait_for_trace(&t.trace, "say Not saved", 1);
    t.send(b"o");
    t.sees("Subtitles");
    t.send(b"jl");
    wait_for_trace(&t.trace, "say Not saved", 2);
    t.send(b"\x1b");
    t.see("the panel closed", |s| !s.iter().any(|r| r.contains("Subtitles")));
    t.send(b":so\r");
    wait_for_trace(&t.trace, "say Settings reloaded", 2);
    let log = std::fs::read_to_string(&t.trace).unwrap();
    assert_eq!(last_set(&log, "sub-scale"), Some("2"), "{log}");
    // The theme that was not saved gives way to one written by hand.
    write("[subtitles]\nscale = 2.0\n[theme]\nname = \"by hand\"\n");
    t.send(b":so\r");
    wait_for_trace(&t.trace, "say No theme named \"by hand\"", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

/// Settings are written beside the interface, so a key returns before the file has changed.
fn becomes(file: &Path, want: &str) {
    let start = Instant::now();
    while std::fs::read_to_string(file).unwrap() != want && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(std::fs::read_to_string(file).unwrap(), want);
}

#[test]
fn a_setting_changed_just_before_quitting_is_in_the_file() {
    let dir = scratch("quit-save");
    let config = dir.join("config.toml");
    std::fs::write(&config, "").unwrap();
    let file = config.to_str().unwrap().to_owned();
    let mut t = Term::spawn(
        "quit-save-tty",
        true,
        &args(&["--config", &file, &clip(30)]),
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    t.send(b"o");
    t.sees("Subtitles");
    t.send(b"lll\x03");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "[subtitles]\nscale = 1.3\n");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_theme_somebody_deleted_does_not_stop_the_player() {
    let dir = scratch("no-theme");
    let config = dir.join("config.toml");
    std::fs::write(&config, "[theme]\nname = \"mine\"\n").unwrap();
    let mut t = Term::spawn(
        "no-theme-tty",
        true,
        &args(&["--config", config.to_str().unwrap(), &clip(30)]),
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.wait_for("No theme named \"mine\"", wait), "{}", t.output());
    assert!(t.playing(wait));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn output_into_a_closed_pipe_ends_quietly() {
    for flag in ["--print-config", "--sample-config", "--capabilities"] {
        let (reader, writer) = std::io::pipe().unwrap();
        drop(reader);
        let dir = scratch("closed-pipe");
        let out = Command::new(BIN)
            .arg(flag)
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .stdout(writer)
            .output()
            .unwrap();
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(out.status.signal(), Some(libc::SIGPIPE), "{flag}: {out:?}");
        assert!(out.stderr.is_empty(), "{flag}: {out:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// Width and height of the newest picture sent.
fn picture(t: &Term) -> (u32, u32) {
    let output = t.output();
    let last = output.rsplit("\x1b_Ga=T,").next().unwrap();
    let field = |name: &str| {
        let value = last.split(',').find_map(|f| f.strip_prefix(name)).unwrap();
        value.parse().unwrap()
    };
    (field("s="), field("v="))
}

/// Noise that no compression makes small, at 25 pictures a second.
const NOISE: &str = "av://lavfi:testsrc2=size=640x360:rate=25:duration=30,noise=alls=40:allf=t";

#[test]
fn over_a_slow_link_the_picture_shrinks_until_it_keeps_up() {
    let env = [(LINK, "6 40"), ("SSH_CONNECTION", "1")];
    let mut t = Term::spawn("slow-link", true, &args(&[NOISE]), Stdio::null(), &env);
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    // Whole and uncompressed, each would take half a second.
    more_pictures(&t, 60);
    let output = t.output();
    let last = output.rsplit("\x1b_Ga=T,").next().unwrap();
    // Stretched over whole cells, and in its place by its margins.
    assert!(
        last.starts_with("f=100,") && last.contains(",X=0,Y=0,"),
        "{}",
        &last[..90]
    );
    assert!(last.contains(",c=120,r=34,"), "{}", &last[..90]);
    let moving = picture(&t);
    assert!(moving.0 < 700, "{moving:?}");
    // Nothing follows a paused picture, so it may take its time.
    t.send(b" ");
    t.sees("PAUSE");
    let start = Instant::now();
    while picture(&t).0 <= moving.0 {
        assert!(start.elapsed() < wait, "still {:?}", picture(&t));
        std::thread::sleep(Duration::from_millis(20));
    }
    let count = t.output().matches("a=T,").count();
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(t.output().matches("a=T,").count(), count, "it is sent once");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
}

/// What waits for whoever reads the terminal next.
fn unread(t: &Term) -> String {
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

#[test]
fn no_answer_of_the_terminal_reaches_the_shell() {
    // A distant link, and one so slow that a picture takes a while.
    for (link, trip) in [("20 300", 300), ("0.5 400", 400)] {
        let late = Duration::from_millis(trip + 300);
        let env = [
            (LINK, link),
            ("SSH_CONNECTION", "1"),
            (
                SHELL_JOB,
                "\"$0\" \"$@\"; echo STOPPED >/dev/tty; sleep 2; fg >/dev/null",
            ),
        ];
        // Job control needs the shell's stderr on the terminal.
        let media = args(&[NOISE]);
        let mut t = Term::spawn_with_output("answers", true, &media, Stdio::null(), Stdio::piped(), true, &env);
        let wait = Duration::from_secs(5);
        assert!(t.playing(wait));
        more_pictures(&t, 6);
        t.send(b"\x1a");
        assert!(t.wait_for("STOPPED", wait));
        std::thread::sleep(late);
        assert_eq!(unread(&t), "", "{link}: stopped");
        // Back in front, it goes on.
        more_pictures(&t, 6);
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
        std::thread::sleep(late);
        assert_eq!(unread(&t), "", "{link}: closed");
    }
}

#[test]
fn what_is_typed_before_the_terminal_answers_is_heard() {
    let film = clip(30);
    let env = [(LINK, "20 700"), ("SSH_CONNECTION", "1")];
    for (key, code) in [("\x03", 130), ("q", 0)] {
        let mut t = Term::spawn("typed-early", true, &args(&[&film]), Stdio::null(), &env);
        assert!(t.wait_for("\x1b[c", PATIENCE));
        t.send(key.as_bytes());
        assert_eq!(t.wait_exit(PATIENCE), Some(code), "{key:?}");
        std::thread::sleep(Duration::from_millis(900));
        assert_eq!(unread(&t), "", "{key:?}");
    }
}

/// The size of the preview a line of the trace tells of.
fn preview_size(line: &str) -> Option<(u32, u32)> {
    let (w, h) = line.strip_prefix("thumbnail ")?.split_once(' ')?.1.split_once('x')?;
    Some((w.parse().ok()?, h.parse().ok()?))
}

#[test]
fn a_preview_on_the_screen_follows_a_film_that_changes_its_shape() {
    let dir = scratch("reshaped-film");
    let film = dir.join("film.ts");
    let mut parts = Vec::new();
    for (size, offset) in [("320x180", "0"), ("180x320", "1.6")] {
        let source = format!("testsrc2=size={size}:rate=25:duration=1.6");
        let made = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &source,
                "-c:v",
                "mpeg2video",
                "-g",
                "5",
            ])
            .args(["-output_ts_offset", offset, "-f", "mpegts", "-"])
            .output()
            .unwrap();
        assert!(made.status.success());
        parts.extend(made.stdout);
    }
    std::fs::write(&film, parts).unwrap();
    let film = film.to_str().unwrap();
    let mut t = Term::spawn("reshaped", true, &args(&[film]), Stdio::null(), &[]);
    assert!(t.playing(Duration::from_secs(5)));
    // The pointer comes to rest and stays until the controls hide.
    t.send(b"\x1b[<35;42;39M");
    wait_for_trace(&t.trace, "thumbnail ", 1);
    let start = Instant::now();
    loop {
        let log = std::fs::read_to_string(&t.trace).unwrap();
        let sizes: Vec<_> = log.lines().filter_map(preview_size).collect();
        assert!(sizes[0].0 > sizes[0].1, "{sizes:?}");
        if sizes.iter().any(|(w, h)| w < h) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(8), "{sizes:?}\n{log}");
        std::thread::sleep(Duration::from_millis(20));
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
}

#[test]
fn a_film_shot_upright_stands_upright_in_every_renderer() {
    let dir = scratch("turned");
    let film = dir.join("turned.mp4");
    let made = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=30",
        ])
        // With sound the GPU's failure costs the track, not the item.
        .args(["-f", "lavfi", "-i", "sine=duration=30", "-c:a", "aac"])
        .args(["-c:v", "mpeg4", "-g", "25"])
        .arg(dir.join("flat.mp4"))
        .status()
        .unwrap();
    assert!(made.success());
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-display_rotation", "90", "-i"])
        .arg(dir.join("flat.mp4"))
        .args(["-c", "copy"])
        .arg(&film)
        .status()
        .unwrap();
    assert!(made.success());
    let film = film.to_str().unwrap();
    let wait = Duration::from_secs(10);
    let run = |name: &str, env: &[(&str, &str)], software: bool| {
        let mut t = Term::spawn(name, true, &args(&[film]), Stdio::null(), env);
        assert!(t.playing(wait));
        let trace = t.trace.clone();
        let log = || std::fs::read_to_string(&trace).unwrap();
        let start = Instant::now();
        // Drawn by the software renderer, the picture has been through the filter.
        let settled = || {
            let (w, h) = picture(&t);
            w * 16 / h == 9 && (!software || log().contains("turned by a filter"))
        };
        while !settled() {
            assert!(start.elapsed() < wait, "{name}: {:?}\n{}", picture(&t), log());
            std::thread::sleep(Duration::from_millis(20));
        }
        // A preview has the shape of the picture.
        t.send(b" ");
        t.sees("PAUSE");
        t.send(b"\x1b[<35;42;39M");
        let start = Instant::now();
        let upright = || log().lines().filter_map(preview_size).any(|(w, h)| w < h);
        while !upright() {
            assert!(start.elapsed() < wait, "{name}\n{}", log());
            std::thread::sleep(Duration::from_millis(20));
        }
        // So has a saved one, at the size of the film.
        let shot = dir.join("shot.png");
        t.send(format!(":w! {}\r", shot.display()).as_bytes());
        wait_for_trace(&t.trace, "say Saved", 1);
        let size = [180u32.to_be_bytes(), 320u32.to_be_bytes()].concat();
        assert_eq!(std::fs::read(&shot).unwrap()[16..24], size, "{name}");
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
    };
    run("turned-default", &[], false);
    run("turned-software", &[("KINETTY_RENDERER", "software")], true);
    run("turned-gpu-fails", &[("KINETTY_FAIL_GPU", "10")], true);
    // Of two pictures in a file, the one that was asked for decides.
    let both = dir.join("both.mp4");
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(dir.join("flat.mp4"))
        .args(["-i", film, "-map", "0:v", "-map", "1:v", "-c", "copy"])
        .arg(&both)
        .status();
    assert!(made.unwrap().success());
    let both = both.to_str().unwrap();
    let second = args(&["--set", "engine.options.vid=\"2\"", both]);
    let env = [("KINETTY_RENDERER", "software")];
    let mut t = Term::spawn("turned-second", true, &second, Stdio::null(), &env);
    assert!(t.playing(wait));
    wait_for_trace(&t.trace, "turned by a filter", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_name_that_is_not_utf8_plays_and_is_remembered() {
    use std::os::unix::ffi::OsStrExt;
    let dir = scratch("odd-name");
    let state = dir.join("state");
    let film = dir.join(std::ffi::OsStr::from_bytes(b"Part: caf\xe9.mkv"));
    let captions = dir.join("talk.srt");
    std::fs::write(&captions, "1\n00:00:04,000 --> 00:00:06,000\nHello world\n").unwrap();
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-i", &clip(30), "-i"])
        .arg(&captions)
        .args([
            "-map",
            "0:v",
            "-map",
            "1:s",
            "-c",
            "copy",
            "-disposition:s:0",
            "default",
        ])
        .arg(format!("file:{}", dir.join("talk.mkv").display()))
        .status()
        .unwrap();
    assert!(made.success());
    std::fs::remove_file(captions).unwrap();
    std::fs::rename(dir.join("talk.mkv"), &film).unwrap();
    let wait = Duration::from_secs(5);
    let script = format!("cd '{}' && exec \"$0\" \"$@\" $'Part: caf\\xe9.mkv'", dir.display());
    let mut t = Term::spawn(
        "odd-name-tty",
        true,
        &QUIET,
        Stdio::null(),
        &[("XDG_STATE_HOME", state.to_str().unwrap()), (SHELL_JOB, &script)],
    );
    assert!(t.playing(wait), "{}", t.output());
    t.send(b" ");
    t.sees("Part: caf\u{fffd}.mkv");
    t.send(b"50%Ma");
    wait_for_trace(&t.trace, "say Mark a", 1);
    t.send(b"\x1b[<35;42;39M");
    wait_for_trace(&t.trace, "thumbnail ", 1);
    t.send(b"D");
    t.sees("Hello world");
    t.send(b"\x1b");
    t.see("the panel closed", |s| !s.iter().any(|r| r.contains("Hello world")));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));

    let marks = Command::new(BIN)
        .arg("--list-marks")
        .arg(&film)
        .env("XDG_STATE_HOME", &state)
        .output()
        .unwrap();
    assert!(marks.status.success(), "{marks:?}");
    let marks: serde_json::Value = serde_json::from_slice(&marks.stdout).unwrap();
    assert_eq!(marks["marks"]["a"], 15.0, "{marks}");
    let mut again = Term::spawn(
        "odd-name-again",
        true,
        &args(&["--resume"]),
        Stdio::null(),
        &[("XDG_STATE_HOME", state.to_str().unwrap())],
    );
    assert!(again.playing(wait), "{}", again.output());
    again.send(b"q");
    assert_eq!(again.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_caller_session_never_writes_settings() {
    let dir = scratch("session-settings");
    let (path, _) = manifest(&dir, &clip(30), "", None);
    let mut t = Term::spawn(
        "session-settings-tty",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    t.send(b":theme\rk\r");
    t.see("the menu closed", |s| !s.iter().any(|r| r.contains("tokyo-night")));
    t.send(b"o");
    t.sees("Timeline previews");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    let written: Vec<_> = std::fs::read_dir(t.dir.join("config")).unwrap().collect();
    assert!(written.is_empty(), "{written:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn choices_a_profile_controls_last_for_the_run() {
    let dir = scratch("profile-choice");
    let config = dir.join("config.toml");
    let text = "profile = \"night\"\n[profiles.night.theme]\nname = \"dracula\"\n";
    std::fs::write(&config, text).unwrap();
    let file = config.to_str().unwrap().to_owned();
    let mut t = Term::spawn(
        "profile-tty",
        true,
        &args(&["--config", &file, &clip(30)]),
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.wait_for("skip opening", wait));
    t.send(b":theme\rk\r");
    assert!(t.wait_for("For this run only: profile night sets theme.name", wait));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert_eq!(std::fs::read_to_string(&config).unwrap(), text);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn paused_controls_show_only_contextual_actions() {
    let source = clip(30);
    let mut t = Term::spawn("controls", true, &args(&[&source]), Stdio::null(), &[]);
    assert!(t.wait_for("skip opening", Duration::from_secs(10)));
    t.send(b" ");
    t.sees("PAUSE");
    let output = t.output();
    assert!(!output.contains("quit"));
    assert!(output.contains("38;2;"), "expected coloured text");
    // The name stands above the picture and the rest below it: the state and
    // the time on the play head, the timeline and the offer.
    let screen = t.see("the offer", |s| s[39].contains("Tab skip opening"));
    assert!(screen[0].ends_with("fixture-30s.mkv"), "{screen:?}");
    assert!(screen[1..37].iter().all(String::is_empty), "{screen:?}");
    assert!(
        screen[37].contains("  PAUSE  0:0") && screen[37].ends_with("0:30") && screen[38].contains('╋'),
        "{screen:?}"
    );
    // The test terminal is 1200x800. A 16:9 clip fits in 1200x675.
    assert!(t.wait_for("s=1200,v=675,", Duration::from_secs(5)));
    t.send(b"f");
    assert!(t.wait_for("s=1200,v=800,", Duration::from_secs(5)));
    t.sees("Fill · crop to terminal");
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
}

#[test]
fn plays_quits_and_leaves_the_terminal_as_found() {
    let mut t = Term::spawn("quit", true, &args(&[SOURCE]), Stdio::null(), &[]);
    let before = termios(&t.slave);
    assert!(
        t.wait_for("\x1b_Ga=T,f=24", Duration::from_secs(10)),
        "no frame: {:?}",
        t.output().get(..300)
    );
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    let out = t.output();
    let tail = &out[out.rfind("\x1b_Ga=d").expect("images deleted on exit")..];
    assert!(tail.contains("\x1b[?1003l") && tail.contains("\x1b[?25h") && tail.ends_with("\x1b[?1049l"));
    assert_eq!(termios(&t.slave), before);
    assert_eq!(t.stdout(), "", "stdout must stay clean for callers");
}

/// The value a player option was last given.
fn last_set<'a>(log: &'a str, name: &str) -> Option<&'a str> {
    let set = format!("set {name} ");
    log.lines().rev().find_map(|l| l.strip_prefix(&set))
}

fn wait_for_trace(trace: &Path, event: &str, count: usize) {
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

#[test]
fn pictures_are_marked_short_lived_only_where_the_terminal_knows_the_hint() {
    let source = clip(2);
    for (name, env, marked) in [("hints", &[][..], true), ("no-hints", &[(NO_HINTS, "1")][..], false)] {
        let mut t = Term::spawn(name, true, &args(&[&source]), Stdio::null(), env);
        assert!(t.playing(Duration::from_secs(5)));
        assert!(t.wait_for("a=T,", Duration::from_secs(5)));
        t.send(b"q");
        assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
        let output = t.output();
        let heads: Vec<&str> = output.split("\x1b_G").filter(|h| h.starts_with("a=T,")).collect();
        assert!(!heads.is_empty());
        let marks = |h: &&&str| h.split(';').next().unwrap().ends_with(",N=1") || h.contains(",N=1,");
        assert_eq!(
            heads.iter().filter(marks).count(),
            if marked { heads.len() } else { 0 },
            "{}",
            heads[0]
        );
    }
}

/// The interface stays with the terminal's own colours, greys and one violet;
/// amber means attention and red an error.
#[test]
fn the_default_look_keeps_to_its_few_colours() {
    let source = clip(30);
    for (name, env) in [("dark-look", &[][..]), ("light-look", &[(LIGHT, "1")][..])] {
        let mut t = Term::spawn(name, true, &args(&[&source]), Stdio::null(), env);
        assert!(t.playing(Duration::from_secs(5)));
        t.see("the clock", |s| s.iter().any(|r| r.contains("PLAY")));
        let from = t.output().len();
        for keys in [
            &b" "[..],
            b"o",
            b"\x1bt",
            b"\x1b?",
            b"\x1bi",
            b"\x1b:vol 80",
            b"\x1bMav",
        ] {
            t.send(keys);
            std::thread::sleep(Duration::from_millis(250));
        }
        let output = t.output();
        t.send(b"q");
        assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
        let mut seen = std::collections::BTreeSet::new();
        for part in output[from..].split("8;2;").skip(1) {
            let mut n = part.split([';', 'm']).map_while(|v| v.parse::<i32>().ok());
            seen.insert([n.next().unwrap(), n.next().unwrap(), n.next().unwrap()]);
        }
        assert!(seen.len() > 5, "{seen:?}");
        for c @ [r, g, b] in seen {
            let grey = c.iter().max().unwrap() - c.iter().min().unwrap() <= 14;
            assert!(grey || (b > r && r > g), "{name}: {c:?} is neither grey nor violet");
        }
    }
}

#[test]
fn the_picture_goes_on_when_the_gpu_stops_drawing() {
    let mut t = Term::spawn(
        "gpu-fails",
        true,
        &args(&[&clip(30)]),
        Stdio::null(),
        &[("KINETTY_FAIL_GPU", "10")],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    let trace = || std::fs::read_to_string(&t.trace).unwrap_or_default();
    if trace().contains("GPU renderer unavailable") {
        eprintln!("no OpenGL here: nothing to fail");
        return;
    }
    let start = Instant::now();
    while !trace().contains("GPU rendering failed") {
        assert!(start.elapsed() < wait, "{}", trace());
        std::thread::sleep(Duration::from_millis(20));
    }
    more_pictures(&t, 10);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
}

/// Wait for so many new pictures, on a machine as busy as it may be.
fn more_pictures(t: &Term, count: usize) {
    let pictures = || t.output().matches("a=T,").count();
    let (start, before) = (Instant::now(), pictures());
    while pictures() < before + count {
        let log = std::fs::read_to_string(&t.trace).unwrap_or_default();
        let seen = pictures() - before;
        assert!(start.elapsed() < PATIENCE, "only {seen} pictures\n{log}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Wait for the software renderer; false where there was no OpenGL to fail.
fn gpu_failed(t: &Term) -> bool {
    let trace = || std::fs::read_to_string(&t.trace).unwrap_or_default();
    let start = Instant::now();
    while !trace().contains("GPU rendering failed") {
        if trace().contains("GPU renderer unavailable") {
            eprintln!("no OpenGL here: nothing to fail");
            return false;
        }
        assert!(start.elapsed() < PATIENCE, "{}", trace());
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

#[test]
fn a_silent_film_goes_on_where_it_was_when_the_gpu_stops_drawing() {
    let dir = scratch("silent");
    let silent = |seconds: u32| {
        let film = dir.join(format!("silent-{seconds}.mkv"));
        let made = Command::new("ffmpeg")
            .args(["-v", "error", "-i", &clip(30), "-an", "-c", "copy"])
            .args(["-t", &seconds.to_string()])
            .arg(&film)
            .status();
        assert!(made.unwrap().success());
        film.to_str().unwrap().to_owned()
    };
    let (film, short, next) = (silent(30), silent(1), clip(6));
    let wait = Duration::from_secs(8);
    let state = dir.join("state");
    let state = state.to_str().unwrap();
    // Leave the place at the eighth second.
    let mut t = Term::spawn(
        "silent-before",
        true,
        &args(&["--start", "8", &film]),
        Stdio::null(),
        &[("XDG_STATE_HOME", state)],
    );
    assert!(t.playing(wait));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));

    // At the first picture, later, and between two films.
    for (name, media, after, loads) in [
        ("silent-first", [&film, &next], "0", 1),
        ("silent-later", [&film, &next], "40", 1),
        ("silent-between", [&short, &film], "24", 2),
    ] {
        let env = [("KINETTY_FAIL_GPU", after), ("XDG_STATE_HOME", state)];
        let mut t = Term::spawn(name, true, &args(&[media[0], media[1]]), Stdio::null(), &env);
        assert!(t.playing(wait), "{name}");
        if !gpu_failed(&t) {
            return;
        }
        wait_for_trace(&t.trace, "file loaded", loads);
        // Two at most were on their way before.
        more_pictures(&t, 4);
        t.send(b" ");
        t.sees("PAUSE");
        t.see("a place in the film, past where it was left", |rows| {
            let past = |r: &String| (8..30).any(|at| r.contains(&format!("0:{at:02}"))) && r.contains("0:30");
            rows.iter().any(past)
        });
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
        let log = std::fs::read_to_string(&t.trace).unwrap();
        assert_eq!(log.matches("file loaded").count(), loads, "{name}: {log}");
    }

    // A caller hears of a mark set before the renderer changed.
    let (path, result) = manifest(&dir, &film, "", None);
    let paused = dir.join("paused");
    std::fs::create_dir_all(paused.join("kinetty")).unwrap();
    std::fs::write(
        paused.join("kinetty/config.toml"),
        "[engine.options]\npause = \"yes\"\n",
    )
    .unwrap();
    let mut t = Term::spawn(
        "silent-session",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        // A paused film draws nothing, so the mark comes first.
        &[
            ("KINETTY_FAIL_GPU", "50"),
            ("XDG_CONFIG_HOME", paused.to_str().unwrap()),
        ],
    );
    assert!(t.playing(wait));
    t.send(b"Mb");
    wait_for_trace(&t.trace, "say Mark b", 1);
    t.send(b" ");
    assert!(gpu_failed(&t));
    let log = std::fs::read_to_string(&t.trace).unwrap();
    assert!(log.find("say Mark b") < log.find("GPU rendering failed"), "{log}");
    std::thread::sleep(Duration::from_millis(500));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    let result: serde_json::Value = serde_json::from_slice(&std::fs::read(result).unwrap()).unwrap();
    assert_eq!(result["reason"], "quit", "{result}");
    assert!(result["marks"]["b"].is_f64(), "{result}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_film_on_standard_input_outlives_the_gpu() {
    // It arrives slowly, so nothing is known of its tracks at first, and it
    // could not be opened a second time.
    let script = format!(
        "exec \"$0\" \"$@\" < <(head -c 4096 '{0}'; sleep 0.3; tail -c +4097 '{0}')",
        clip(30)
    );
    let env = [(SHELL_JOB, &*script), ("KINETTY_FAIL_GPU", "0")];
    let mut t = Term::spawn("stdin-gpu", true, &args(&["-"]), Stdio::null(), &env);
    let wait = Duration::from_secs(8);
    if !gpu_failed(&t) {
        return;
    }
    wait_for_trace(&t.trace, "file loaded", 1);
    more_pictures(&t, 10);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
}

#[test]
fn a_live_stream_keeps_its_sound_when_the_gpu_stops_drawing() {
    let dir = scratch("live");
    let made = |args: &[&str], to: &Path| {
        let made = Command::new("ffmpeg").args(["-v", "error"]).args(args).arg(to).status();
        assert!(made.unwrap().success());
    };
    // A key frame every two seconds, as on the air.
    let (film, turned, both) = (dir.join("live.mp4"), dir.join("turned.mp4"), dir.join("both.mkv"));
    let inputs = [
        "testsrc2=size=320x180:rate=25:duration=20",
        "sine=frequency=440:duration=20",
    ];
    let mut flat = vec!["-f", "lavfi", "-i", inputs[0], "-f", "lavfi", "-i", inputs[1]];
    flat.extend(["-c:v", "mpeg4", "-g", "50", "-c:a", "aac"]);
    made(&flat, &film);
    let film = film.to_str().unwrap();
    made(&["-display_rotation", "90", "-i", film, "-c", "copy"], &turned);
    let turned = turned.to_str().unwrap();
    made(
        &["-i", film, "-i", turned, "-map", "0", "-map", "1:v", "-c", "copy"],
        &both,
    );
    let wait = Duration::from_secs(8);
    // The second picture of the last one lies on its side.
    for (name, media, track) in [("live-flat", film, "1"), ("live-turned", both.to_str().unwrap(), "2")] {
        let log = dir.join(format!("{name}.log"));
        // It comes no faster than it plays, and has no end yet.
        let script = format!(
            "exec \"$0\" \"$@\" < <(exec ffmpeg -v error -re -i '{media}' -map 0 -c copy -f matroska -live 1 - 2>/dev/null)"
        );
        let env = [(SHELL_JOB, &*script), ("KINETTY_FAIL_GPU", "60")];
        let kept = format!("engine.options.log-file={:?}", log.to_str().unwrap());
        let chosen = format!("engine.options.vid={track:?}");
        // With this cache mpv goes back to what it still has, when it has it.
        let gone = "engine.options.demuxer-seekable-cache=\"no\"";
        let all = args(&["--set", &kept, "--set", &chosen, "--set", gone, "-"]);
        let mut t = Term::spawn(name, true, &all, Stdio::null(), &env);
        if !gpu_failed(&t) {
            return;
        }
        wait_for_trace(&t.trace, &format!("set file-local-options/vid {track}"), 1);
        more_pictures(&t, 10);
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
        let trace = std::fs::read_to_string(&t.trace).unwrap();
        assert_eq!(trace.contains("turned by a filter"), name == "live-turned", "{trace}");
        let said = std::fs::read_to_string(&log).unwrap();
        let since = &said[said
            .find("name=\"file-local-options/vid\", value=\"no\"")
            .expect("put aside")..];
        assert!(!since.contains("Enter buffering"), "{name}: the sound waited");
        // Another decoder in the middle of a seek takes it back.
        assert!(!since.contains("name=\"hwdec\""), "{name}: a new decoder");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn pictures_in_shared_memory_are_all_read_and_none_is_left() {
    let mut t = Term::spawn("shared", true, &args(&[&clip(30)]), Stdio::null(), &[(SHARED, "1")]);
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    let start = Instant::now();
    while t.output().matches(",t=s,").count() < 30 {
        assert!(start.elapsed() < wait, "{}", t.output().matches(",t=s,").count());
        std::thread::sleep(Duration::from_millis(20));
    }
    let ours = format!("kinetty-{}-", t.child.id());
    let held = || {
        let files = std::fs::read_dir("/dev/shm").unwrap().flatten();
        files
            .filter(|f| f.file_name().to_string_lossy().starts_with(&ours))
            .count()
    };
    // One being drawn, one being read and one spare, however long it plays. A
    // busy machine reads late, and catches up.
    let start = Instant::now();
    while !(1..=5).contains(&held()) {
        assert!(start.elapsed() < wait, "{} files", held());
        std::thread::sleep(Duration::from_millis(5));
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert_eq!(held(), 0);
}

#[test]
fn separate_hovers_render_both_previews_with_one_decoder() {
    let dir = scratch("hover-trace");
    let trace = dir.join("trace.txt");
    let media = clip(30);
    let mut t = Term::spawn(
        "hover",
        true,
        &args(&[&media]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    assert!(t.playing(Duration::from_secs(10)));
    t.send(b" ");
    t.sees("PAUSE");
    for (count, col) in [(1, 42), (2, 87)] {
        t.send(format!("\x1b[<35;{col};39M").as_bytes());
        wait_for_trace(&trace, "thumbnail ", count);
        t.send(b"\x1b[<35;65;20M");
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    let log = std::fs::read_to_string(&trace).unwrap();
    assert_eq!(log.lines().filter(|l| *l == "thumbnails ready").count(), 1, "{log}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_prompt_keeps_q_and_enter_sends_one_seek() {
    let dir = scratch("prompt-trace");
    let trace = dir.join("trace.txt");
    let trace_s = trace.to_str().unwrap().to_string();
    let media = clip(30);
    let mut t = Term::spawn(
        "prompt",
        true,
        &args(&["--set", "aliases.jump='seek +5'", &media]),
        Stdio::null(),
        &[("KINETTY_TRACE", &trace_s)],
    );
    assert!(t.playing(Duration::from_secs(10)));
    t.send(b" ");
    std::thread::sleep(Duration::from_millis(400));
    t.send(b":bogus\r");
    assert!(t.wait_for("command not found", Duration::from_secs(5)));
    t.send(b":speed 99\r");
    assert!(t.wait_for("speed must be", Duration::from_secs(5)));
    t.send(b":seek +5q");
    std::thread::sleep(Duration::from_millis(400));
    assert!(t.child.try_wait().unwrap().is_none(), "q in the prompt quit playback");
    t.send(b"\x1b");
    std::thread::sleep(Duration::from_millis(300));
    t.send(b":jum\t\r");
    std::thread::sleep(Duration::from_millis(500));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    let log = std::fs::read_to_string(&trace).unwrap();
    let seeks: Vec<&str> = log.lines().filter(|l| l.starts_with("seek ")).collect();
    assert_eq!(seeks.len(), 1, "{log}");
    assert!(seeks[0].ends_with(" absolute"), "{log}");
    assert_eq!(log.lines().filter(|l| *l == "cycle pause").count(), 1, "{log}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_signal_ends_playback_and_restores_the_terminal() {
    let mut t = Term::spawn("signal", true, &args(&[SOURCE]), Stdio::null(), &[]);
    let before = termios(&t.slave);
    assert!(t.playing(Duration::from_secs(10)));
    unsafe { libc::kill(t.child.id() as i32, libc::SIGTERM) };
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(130));
    assert_eq!(termios(&t.slave), before);
    assert!(t.output().ends_with("\x1b[?1049l"));
}

#[test]
fn a_signal_or_ctrl_c_before_the_terminal_answers_restores_it() {
    for (name, extra) in [("play", SOURCE), ("check", "--check")] {
        for stop in ["TERM", "INT", "HUP", "ctrl-c"] {
            let tag = format!("probe-{name}-{stop}");
            let mut t = Term::spawn(&tag, true, &args(&[extra]), Stdio::null(), &[(NO_ANSWER, "1")]);
            let before = termios(&t.slave);
            assert!(t.wait_for("\x1b[c", Duration::from_secs(5)), "{tag}: no probe");
            let sent = Instant::now();
            let signal = match stop {
                "TERM" => libc::SIGTERM,
                "INT" => libc::SIGINT,
                "HUP" => libc::SIGHUP,
                _ => 0,
            };
            if signal == 0 {
                t.send(b"\x03");
            } else {
                unsafe { libc::kill(t.child.id() as i32, signal) };
            }
            assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(130), "{tag}");
            assert!(
                sent.elapsed() < Duration::from_millis(1200),
                "{tag} waited for the answer"
            );
            assert_eq!(termios(&t.slave), before, "{tag}");
            assert!(!t.output().contains(TAKEN), "{tag}: the shell's screen was touched");
        }
    }
}

#[test]
fn a_terminal_without_pixel_sizes_is_refused_before_playback() {
    let mut t = Term::spawn("nopixels", true, &args(&[SOURCE]), Stdio::null(), &[(NO_PIXELS, "1")]);
    let before = termios(&t.slave);
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(1));
    let err = t.stderr();
    assert!(err.contains("size in pixels"), "{err}");
    assert_eq!(termios(&t.slave), before);
}

#[test]
fn ctrl_z_without_a_shell_to_resume_it_keeps_playing() {
    let mut t = Term::spawn("ctrlz", true, &args(&[SOURCE]), Stdio::null(), &[]);
    assert!(t.playing(Duration::from_secs(10)));
    t.send(b"\x1a");
    assert!(
        t.wait_for("\x1b[?1049l", Duration::from_secs(5)),
        "did not leave the screen"
    );
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
}

#[test]
fn library_messages_stay_off_the_picture() {
    let spawn = |name: &str, source: &str| {
        let media = args(&[source]);
        Term::spawn_with_output(name, true, &media, Stdio::null(), Stdio::piped(), true, &[])
    };
    let mut t = spawn("quiet", SOURCE);
    assert!(t.playing(Duration::from_secs(10)));
    // Drivers print to the player's stderr, which is this terminal.
    let stderr = std::fs::read_link(format!("/proc/{}/fd/2", t.child.id())).unwrap();
    assert_eq!(stderr, std::path::Path::new("/dev/null"));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    // The player's own words still arrive, on the shell's own screen.
    let broken = scratch("quiet-broken").join("film.mkv");
    std::fs::write(&broken, "not a film").unwrap();
    let mut t = spawn("quiet-error", broken.to_str().unwrap());
    assert_eq!(t.wait_exit(PATIENCE), Some(1));
    let out = t.output();
    assert!(out.contains("kinetty: ") && !out.contains(TAKEN), "{out:?}");
}

#[test]
fn ctrl_z_stops_the_whole_job_and_fg_brings_it_back() {
    // The player's parent is a script, as when a program starts it.
    let script = r#"bash -c '"$@"; exit $?' script "$0" "$@"; echo "stopped $?"; fg >/dev/null; echo "ended $?""#;
    let shell = [(SHELL_JOB, script)];
    // Job control needs the shell's stderr on the terminal.
    let mut t = Term::spawn_with_output(
        "job",
        true,
        &args(&[SOURCE]),
        Stdio::null(),
        Stdio::piped(),
        true,
        &shell,
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(Duration::from_secs(10)));
    t.send(b" ");
    t.sees("PAUSE");
    t.send(b"\x1a");
    assert!(t.wait_for("\x1b[?1049l", wait));
    // Nothing new is decoded while paused, so the picture has to be asked for.
    let start = Instant::now();
    let drawn = |out: &str| {
        let (away, back) = out.split_once("\x1b[?1049l")?.1.split_once("\x1b[?1049h")?;
        assert!(!away.contains("\x1b_Ga=T"), "a picture landed on the shell's screen");
        back.contains("\x1b_Ga=T").then_some(())
    };
    while drawn(&t.output()).is_none() {
        assert!(start.elapsed() < wait, "no picture after fg");
        std::thread::sleep(Duration::from_millis(20));
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert_eq!(t.stdout(), "stopped 148\nended 0\n");
}

#[test]
fn a_loop_ends_with_its_file() {
    let dir = scratch("loop-next");
    let trace = dir.join("trace.txt");
    let (first, second) = (clip(6), clip(30));
    let mut t = Term::spawn(
        "loop-next-tty",
        true,
        &args(&["--no-history", &first, &second]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    wait_for_trace(&trace, "file loaded", 1);
    assert!(t.wait_for("0:06", wait));
    t.send(b" :1\rv:2\rv");
    wait_for_trace(&trace, "say Loop 0:01", 1);
    t.send(b">");
    wait_for_trace(&trace, "file loaded", 2);
    t.send(b":4x\r ");
    // Two seconds of media at this speed would have wrapped several times.
    std::thread::sleep(Duration::from_millis(1500));
    t.send(b" y");
    wait_for_trace(&trace, "say Copy requested", 1);
    let log = std::fs::read_to_string(&trace).unwrap();
    let at = log
        .lines()
        .find_map(|l| l.strip_prefix("say Copy requested · 0:"))
        .unwrap();
    assert!(at.parse::<f64>().unwrap() > 2.2, "still looping at {at}\n{log}");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn signed_addresses_stay_out_of_every_output() {
    let dir = scratch("signed");
    std::fs::copy(clip(6), dir.join("part.mkv")).unwrap();
    std::fs::write(dir.join("en.srt"), "1\n00:00:00,000 --> 00:00:05,000\nHello\n").unwrap();
    let (base, _) = serve(dir.clone());
    let host = base.trim_start_matches("http://");
    let captions = format!("engine.options.sub-files={base}/en.srt?ticket=QA_SAMPLE");
    let trace = dir.join("trace.txt");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let play = format!("http://user:QA_SAMPLE@{host}/part.mkv?ticket=QA_SAMPLE&x=1#QA_SAMPLE");
    let mut t = Term::spawn(
        "signed-tty",
        true,
        &args(&["--set", &captions, &play]),
        Stdio::null(),
        &env,
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    assert!(t.wait_for("part.mkv", wait), "no name with the controls");
    t.send(b" i");
    assert!(t.wait_for("Playback inspector", wait));
    for (panel, title) in [
        (b":tracks\r".as_slice(), "Audio and subtitles"),
        (b":episodes\r", "Playlist"),
    ] {
        t.send(b"\x1b");
        std::thread::sleep(Duration::from_millis(60));
        t.send(panel);
        t.sees(title);
    }
    std::thread::sleep(Duration::from_millis(200));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    let seen = [t.output(), t.stderr(), std::fs::read_to_string(&trace).unwrap()].concat();
    let lead = seen.split("QA_SAMPLE").next().unwrap();
    let from = lead.char_indices().rev().nth(200).map_or(0, |(i, _)| i);
    assert!(!seen.contains("QA_SAMPLE"), "leaked after {:?}", &lead[from..]);

    let gone = format!("{base}/missing.mkv?ticket=QA_SAMPLE");
    let mut t = Term::spawn("signed-gone", true, &args(&[&gone]), Stdio::null(), &env);
    assert_eq!(t.wait_exit(wait), Some(1));
    let seen = [t.output(), t.stderr(), std::fs::read_to_string(&trace).unwrap()].concat();
    assert!(!seen.contains("QA_SAMPLE"), "leaked on failure");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn media_on_stdin_with_keys_from_the_terminal() {
    let dir = scratch("stdin-media");
    let clip = dir.join("clip.mkv");
    let made = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=20",
            "-c:v",
            "ffv1",
        ])
        .arg(&clip)
        .status();
    if !made.is_ok_and(|s| s.success()) {
        eprintln!("ffmpeg unavailable; skipping the stdin case");
        return;
    }
    let mut t = Term::spawn("stdin", true, &args(&["-"]), Stdio::piped(), &[]);
    let mut stdin = t.child.stdin.take().unwrap();
    let bytes = std::fs::read(&clip).unwrap();
    let feeder = std::thread::spawn(move || stdin.write_all(&bytes).map_err(|e| e.kind()));
    assert!(t.playing(Duration::from_secs(10)));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    // The producer sees either a full write or a broken pipe, never a hang.
    let fed = feeder.join().unwrap();
    assert!(fed.is_ok() || fed == Err(std::io::ErrorKind::BrokenPipe), "{fed:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn manifest(dir: &Path, source: &str, extra: &str, sock: Option<&Path>) -> (PathBuf, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let result = dir.join("result.json");
    let path = dir.join("session.json");
    let body = format!(
        r#"{{"contract":1,"source":"{source}","title":"Fixture","events":{},"result":"{}",
            "options":{{"ao":"null","hwdec":"no"}},
            "skips":[{{"kind":"opening","start":1,"end":3}}],"next":true{extra}}}"#,
        serde_json::to_string(&sock).unwrap(),
        result.display()
    );
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    (path, result)
}

fn collect_events(stream: std::os::unix::net::UnixStream) -> std::thread::JoinHandle<Vec<serde_json::Value>> {
    std::thread::spawn(move || {
        let reader = std::io::BufReader::new(stream);
        use std::io::BufRead;
        reader
            .lines()
            .map_while(Result::ok)
            .filter_map(|l| serde_json::from_str(&l).ok())
            .collect()
    })
}

#[test]
fn navigation_keeps_marks_and_requests_an_episode() {
    let dir = scratch("nav");
    let path = dir.join("session.json");
    let result = dir.join("result.json");
    let sub = dir.join("main.vtt");
    std::fs::write(
        &sub,
        "WEBVTT\n\n00:04.000 --> 00:06.000\nHello\n\n00:09.000 --> 00:12.000\nHello\n",
    )
    .unwrap();
    let body = serde_json::json!({
        "contract":1,"source":clip(30),"result":result,
        "options":{"ao":"null","hwdec":"no"},"sub_files":[{"path":sub,"lang":"eng"}],
        "episodes":[["1","First"],["2","Second"]],"episode":"1","marks":{"a":2.0}
    });
    std::fs::write(&path, body.to_string()).unwrap();
    let trace = dir.join("trace.txt");
    let mut t = Term::spawn(
        "nav-tty",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    let wait = Duration::from_secs(5);
    assert!(!t.sees("subs en").is_empty());
    t.send(b" /hello\r");
    assert!(
        t.wait_for("1/2", wait),
        "{}",
        t.output().chars().rev().take(180).collect::<String>()
    );
    t.send(b"Mb");
    assert!(t.wait_for("Mark b", wait));
    t.send(b"vnvv'a:b 99\r");
    assert!(t.wait_for("no such episode", wait));
    t.send(b":ls\r");
    assert!(t.wait_for("Second", wait));
    t.send(b":b 2\r");
    assert_eq!(t.wait_exit(wait), Some(0));
    let r: serde_json::Value = serde_json::from_slice(&std::fs::read(result).unwrap()).unwrap();
    assert_eq!(r["reason"], "episode");
    assert_eq!(r["episode"], "2");
    assert_eq!(r["marks"]["b"], 4.0);
    assert!(!t.dir.join("state/kinetty").exists());
    let log = std::fs::read_to_string(trace).unwrap();
    for event in [
        "set ab-loop-a 4",
        "set ab-loop-b 9",
        "set ab-loop-b no",
        "set ab-loop-a no",
        "seek 2.000 absolute",
    ] {
        assert!(log.lines().any(|line| line == event), "{event} missing from {log}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn session_selects_primary_captions_without_input() {
    let dir = scratch("captions");
    let path = dir.join("session.json");
    let primary = dir.join("main.vtt");
    let alt = dir.join("alt.vtt");
    for sub in [&primary, &alt] {
        std::fs::write(sub, "WEBVTT\n\n00:00.000 --> 00:25.000\nCaption\n").unwrap();
    }
    let body = serde_json::json!({
        "contract": 1, "source": clip(30), "result": dir.join("result.json"),
        "options": {"ao":"null","hwdec":"no"},
        "sub_files": [{"path":primary,"lang":"eng"}, {"path":alt,"lang":"ita"}]
    });
    std::fs::write(&path, body.to_string()).unwrap();
    let mut t = Term::spawn(
        "primary",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        &[],
    );
    assert!(!t.sees("subs en").is_empty());
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_inspector_distinguishes_the_stream_rate_and_video_clock() {
    let dir = scratch("inspector");
    let (path, _) = manifest(&dir, &clip(30), r#","stream_bps":2160000"#, None);
    let mut t = Term::spawn(
        "inspector-term",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    t.send(b"i");
    for expected in [
        "Playback inspector",
        "320×180",
        "25.000 fps",
        "Measured video",
        "Declared stream",
        "2.16 Mb/s",
        "Written",
        "Encode + flush",
    ] {
        assert!(t.wait_for(expected, wait), "missing {expected}");
    }
    t.send(b"l");
    t.sees("Player RSS");
    t.send(b"h");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_session_reports_events_and_a_result() {
    let dir = scratch("session-quit");
    let (reader, writer) = std::os::unix::net::UnixStream::pair().unwrap();
    let (path, result) = manifest(&dir, &clip(30), "", Some(Path::new("-")));
    let events = collect_events(reader);
    let mut t = Term::spawn_with_output(
        "session",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        Stdio::from(OwnedFd::from(writer)),
        false,
        &[],
    );
    assert!(t.playing(Duration::from_secs(10)));
    std::thread::sleep(Duration::from_millis(2500));
    t.send(b">");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    let r: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&result).unwrap()).unwrap();
    assert_eq!(r["reason"], "next");
    assert!(r["position"].as_f64().unwrap() > 0.5, "{r}");
    let ev = events.join().unwrap();
    assert_eq!(ev[0]["event"], "hello");
    assert_eq!(ev[0]["contract"], 1);
    assert!(
        ev.iter()
            .any(|e| e["event"] == "progress" && e["duration"].as_f64().is_some_and(|d| (d - 30.0).abs() < 0.1)),
        "{ev:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_session_that_plays_to_the_end_reports_eof_once_and_skips_on_request() {
    let dir = scratch("session-eof");
    let (path, result) = manifest(&dir, &clip(5), r#","auto_skip":["opening"]"#, None);
    let trace = dir.join("trace.txt");
    let mut t = Term::spawn(
        "session-eof-term",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    let code = t.wait_exit(Duration::from_secs(15));
    assert_eq!(code, Some(0), "{}", t.stderr());
    let r: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&result).unwrap()).unwrap();
    assert_eq!(r["reason"], "eof");
    let log = std::fs::read_to_string(&trace).unwrap();
    assert_eq!(log.lines().filter(|l| l.starts_with("seek 3.000")).count(), 1, "{log}");
    assert!(
        log.contains("say Skipped opening"),
        "the confirmed skip was not announced"
    );
    assert!(r["position"].as_f64().is_some_and(|p| p >= 3.0), "{r}");
    assert_eq!(r["duration"], 5.0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_film_that_stands_still_is_not_skipped_ahead() {
    let dir = scratch("session-still");
    let (path, _) = manifest(&dir, &clip(30), r#","auto_skip":["opening"]"#, None);
    let trace = dir.join("trace.txt");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let session = ["--session", path.to_str().unwrap()];
    let mut t = Term::spawn("session-still-term", true, &session, Stdio::null(), &env);
    assert!(t.playing(Duration::from_secs(20)));
    t.send(b" :20\r");
    wait_for_trace(&trace, "seek 20.000", 1);
    let skips = || std::fs::read_to_string(&trace).unwrap().matches("say Skipped").count();
    let before = skips();
    t.send(b":2\r");
    t.see("a part to skip", |s| {
        s.iter().any(|r| r.contains("PAUSE  0:02")) && s.concat().contains("skip opening")
    });
    std::thread::sleep(Duration::from_millis(700));
    assert_eq!(skips(), before);
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(20)).is_some());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_automatic_skip_on_a_stream_that_cannot_seek_is_not_announced() {
    let dir = scratch("session-noseek");
    let (path, result) = manifest(&dir, "-", r#","auto_skip":["opening"]"#, None);
    let trace = dir.join("trace.txt");
    let mut t = Term::spawn(
        "session-noseek-term",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::piped(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    let mut stdin = t.child.stdin.take().unwrap();
    let bytes = std::fs::read(clip(5)).unwrap();
    let feeder = std::thread::spawn(move || {
        let _ = stdin.write_all(&bytes);
    });
    let code = t.wait_exit(Duration::from_secs(15));
    assert_eq!(code, Some(0), "{}", t.stderr());
    let r: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&result).unwrap()).unwrap();
    assert_eq!(r["reason"], "eof");
    let log = std::fs::read_to_string(&trace).unwrap_or_default();
    assert!(!log.lines().any(|l| l.starts_with("seek ")), "{log}");
    let screen = t.output();
    assert!(
        !screen.contains("Skipped") && !screen.contains("cannot seek"),
        "a skip was claimed"
    );
    let _ = feeder.join();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_incompatible_caller_is_refused_before_the_terminal_is_touched() {
    let dir = scratch("session-v2");
    let path = dir.join("session.json");
    std::fs::write(&path, r#"{"contract":2,"source":"x","result":"/tmp/x"}"#).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let mut t = Term::spawn("v2", true, &["--session", path.to_str().unwrap()], Stdio::null(), &[]);
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(1));
    assert!(t.stderr().contains("contract 2"));
    assert_eq!(t.output(), "", "the screen was touched");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn capabilities_name_the_contract() {
    let out = Command::new(BIN).arg("--capabilities").output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["contract"], 1);
    assert!(v["features"].as_array().unwrap().iter().any(|f| f == "result-file"));
}

/// Serve a directory over HTTP/1.1 on loopback, one thread per connection.
fn serve(dir: PathBuf) -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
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

#[test]
fn a_playlist_with_a_device_in_it_goes_on_to_the_next_item() {
    let dir = scratch("device-list");
    let link = dir.join("film.mkv");
    std::os::unix::fs::symlink("/dev/tty", &link).unwrap();
    let list = dir.join("list.m3u");
    let body = format!(
        "/dev/tty\nfile:///dev/tty\nedl:///dev/tty\n{}\n{}\n",
        link.display(),
        clip(30)
    );
    std::fs::write(&list, body).unwrap();
    let wait = Duration::from_secs(5);
    let mut t = Term::spawn("device-tty", true, &args(&[list.to_str().unwrap()]), Stdio::null(), &[]);
    assert!(t.wait_for("not a media file", wait));
    assert!(t.playing(wait), "the film after the devices never opened");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
}

/// How much of a film a server sends.
enum Arrives {
    Whole,
    /// Its last tenth, where the index is, and its first half. The part between
    /// them never does, and the server keeps the connection.
    WithGap,
    /// Whole at first and then half of it, as if that were all.
    Until(Arc<std::sync::atomic::AtomicBool>),
}

/// Serve a film from any place in it.
fn serve_film(film: &str, arrives: Arrives) -> String {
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
        let half = match &*arrives {
            Arrives::Whole => false,
            Arrives::WithGap => true,
            Arrives::Until(gone) => gone.load(std::sync::atomic::Ordering::SeqCst),
        };
        let to = if !half || from >= size / 10 * 9 {
            size
        } else {
            from.max(size / 2)
        };
        let length = size - from;
        let range = format!(
            "Content-Range: bytes {from}-{}/{size}\r\nAccept-Ranges: bytes",
            size - 1
        );
        let head = format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {length}\r\n{range}\r\n\r\n");
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&body[from..to]);
        if matches!(*arrives, Arrives::Until(_)) {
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

#[test]
fn a_seek_to_what_has_not_arrived_says_that_it_waits() {
    let film = serve_film(&clip(30), Arrives::WithGap);
    let hide = ["--set", "ui.hide_after=1"];
    let mut t = Term::spawn(
        "gap",
        true,
        &args(&[&[film.as_str()][..], &hide].concat()),
        Stdio::null(),
        &[],
    );
    assert!(t.playing(Duration::from_secs(8)), "{}", t.output());
    let state = |screen: &[String]| {
        let waits = |row: &String| row.contains("WAIT  0:21  seeking") && row.ends_with("0:30");
        screen.iter().any(waits)
    };
    t.see("the end of the opening", |screen| !state(screen));
    t.send(b"70%");
    t.see("WAIT", state);
    // It stays for as long as nothing comes, whatever the controls do.
    std::thread::sleep(Duration::from_secs(3));
    assert!(state(&t.screen()), "{}", t.screen().join("\n"));
    // Back where the film is there, the controls go as they always do.
    t.send(b"gg");
    t.see("no controls", |screen| screen.iter().all(|row| !row.contains("0:30")));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
}

#[test]
fn an_item_that_did_not_play_is_named_and_marked() {
    let dir = scratch("unplayable");
    let notes = dir.join("notes.mp4");
    std::fs::write(&notes, "not a film").unwrap();
    let film = clip(30);
    let mut t = Term::spawn(
        "unplayable-tty",
        true,
        &args(&[notes.to_str().unwrap(), &film]),
        Stdio::null(),
        &[],
    );
    t.sees("notes.mp4 did not play: unrecognized file format");
    t.send(b"e");
    t.see("the mark", |rows| {
        rows.iter()
            .any(|r| r.contains("notes.mp4") && r.contains("did not play: unrec"))
    });
    // Once it plays the mark goes.
    std::fs::copy(&film, &notes).unwrap();
    t.send(b"e<");
    wait_for_trace(&t.trace, "file loaded", 2);
    t.send(b">");
    wait_for_trace(&t.trace, "file loaded", 3);
    t.send(b"e");
    let list = t.see("the list", |rows| rows.iter().any(|r| r.contains("  1  notes.mp4")));
    assert!(!list.iter().any(|r| r.contains("did not")), "{}", list.join("\n"));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_page_that_ytdlp_cannot_read_says_why() {
    let dir = scratch("page-gone");
    std::fs::write(dir.join("watch"), "<!doctype html><title>One</title>").unwrap();
    let (base, _) = serve(dir.clone());
    let (path, log) = ytdlp("page-gone", None);
    let says = "#!/bin/sh\necho 'ERROR: [site] One: Video unavailable' >&2\nexit 1\n";
    std::fs::write(log.with_file_name("yt-dlp"), says).unwrap();
    let page = format!("{base}/watch");
    let page = args(&[&page]);
    let mut t = Term::spawn("page-gone-tty", true, &page, Stdio::null(), &[("PATH", &path)]);
    assert_eq!(t.wait_exit(Duration::from_secs(10)), Some(1));
    let told = t.stderr();
    let why = "Playback failed: [site] One: Video unavailable";
    assert!(told.contains(why), "{told}");
    // The same where the page sends mpv away.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let page = format!("http://{}/watch", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        }
    });
    let page = args(&[&page]);
    let mut t = Term::spawn("page-shut-tty", true, &page, Stdio::null(), &[("PATH", &path)]);
    assert_eq!(t.wait_exit(Duration::from_secs(10)), Some(1));
    assert!(t.stderr().contains(why), "{}", t.stderr());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_address_that_does_not_open_says_why() {
    let dir = scratch("nothing-here");
    let (base, _) = serve(dir.clone());
    let (path, log) = ytdlp("nothing-here", None);
    let says = "#!/bin/sh\necho 'ERROR: [generic] Unable to download webpage' >&2\nexit 1\n";
    std::fs::write(log.with_file_name("yt-dlp"), says).unwrap();
    let address = format!("{base}/film.mkv?key=secret");
    let mut t = Term::spawn(
        "nothing-tty",
        true,
        &args(&[&address]),
        Stdio::null(),
        &[("PATH", &path)],
    );
    assert_eq!(t.wait_exit(Duration::from_secs(10)), Some(1));
    let told = t.stderr();
    assert!(
        told.contains("Playback failed: HTTP error 404") && !told.contains("secret"),
        "{told}"
    );
    // In a list the next item plays.
    let list = dir.join("list.m3u");
    std::fs::write(&list, format!("{address}\n{}\n", clip(30))).unwrap();
    let list = args(&[list.to_str().unwrap()]);
    let mut t = Term::spawn("nothing-next", true, &list, Stdio::null(), &[("PATH", &path)]);
    t.sees("film.mkv did not play: HTTP error 404");
    assert!(t.playing(Duration::from_secs(8)));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn dialogue_says_when_there_is_none() {
    let mut t = Term::spawn("no-dialogue", true, &args(&[&clip(30)]), Stdio::null(), &[]);
    assert!(t.playing(Duration::from_secs(8)));
    t.send(b"D");
    wait_for_trace(&t.trace, "say No subtitles", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
}

/// A yt-dlp of our own. `found` is what it prints for the page `/watch`; it
/// fails on others. Returns the PATH that finds it and the file it notes its
/// questions in.
fn ytdlp(name: &str, found: Option<String>) -> (String, PathBuf) {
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
    (format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()), log)
}

/// Runs a player until it gives up, and returns what yt-dlp was asked for.
fn asked_of_ytdlp(name: &str, args: &[&str], found: Option<String>) -> String {
    let (path, log) = ytdlp(name, found);
    let mut t = Term::spawn(name, true, args, Stdio::null(), &[("PATH", &path)]);
    assert_eq!(t.wait_exit(Duration::from_secs(10)), Some(1));
    std::fs::read_to_string(&log).unwrap_or_default()
}

#[test]
fn a_page_plays_with_the_captions_ytdlp_found() {
    let dir = scratch("page-captions");
    std::fs::write(dir.join("watch"), "<html>no media here</html>").unwrap();
    std::fs::copy(clip(30), dir.join("film.mkv")).unwrap();
    std::fs::write(dir.join("c.srt"), "1\n00:00:00,000 --> 00:00:29,000\nHello\n").unwrap();
    let (base, _) = serve(dir.clone());
    let page = format!("{base}/watch");
    let found = serde_json::json!({"extractor": "x", "webpage_url": page, "title": "One", "ext": "mkv",
        "protocol": "http", "url": format!("{base}/film.mkv"),
        "requested_subtitles": {"en": {"ext": "srt", "url": format!("{base}/c.srt")}}});
    let (path, _) = ytdlp("page-captions", Some(found.to_string()));
    let mut t = Term::spawn("page-tty", true, &args(&[&page]), Stdio::null(), &[("PATH", &path)]);
    assert!(t.playing(Duration::from_secs(10)), "{}", t.output());
    t.send(b" t");
    t.sees("en · Stream");
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn only_a_page_somebody_typed_goes_to_ytdlp() {
    let dir = scratch("pages");
    std::fs::write(dir.join("watch"), "<html>no media here</html>").unwrap();
    std::fs::write(dir.join("list.m3u8"), "http://127.0.0.1:9/inner\n").unwrap();
    let (base, _) = serve(dir.clone());
    let page = format!("{base}/watch");
    assert!(asked_of_ytdlp("typed-page", &args(&[&page]), None).contains(&page));
    // What yt-dlp finds on that page is part of what was asked for.
    std::fs::write(dir.join("episode"), "<html>no media here</html>").unwrap();
    let episode = format!("{base}/episode");
    let found = serde_json::json!({"_type": "playlist", "extractor": "x", "webpage_url": page,
        "entries": [{"_type": "url", "url": episode, "ie_key": "Generic", "title": "One"}]});
    let asked = asked_of_ytdlp("typed-channel", &args(&[&page]), Some(found.to_string()));
    assert!(asked.contains(&episode), "{asked}");

    for (name, source) in [("session-page", "watch"), ("session-list", "list.m3u8")] {
        let (session, result) = manifest(&scratch(&format!("{name}-in")), &format!("{base}/{source}"), "", None);
        assert_eq!(
            asked_of_ytdlp(name, &["--session", session.to_str().unwrap()], None),
            "",
            "{source}"
        );
        let ended = std::fs::read_to_string(result).unwrap();
        assert!(ended.contains(r#""reason":"error""#), "{ended}");
    }
    // A list on disk is no page either, whoever wrote its lines.
    let local = dir.join("local.m3u");
    std::fs::write(&local, format!("{page}\n")).unwrap();
    let local = local.to_str().unwrap();
    assert_eq!(asked_of_ytdlp("local-list", &args(&[local]), None), "");
    // Nor when a page is typed beside it and yt-dlp is to come first.
    let first = ["--set", "engine.options.script-opts=ytdl_hook-try_ytdl_first=yes"];
    std::fs::write(local, format!("{episode}\n")).unwrap();
    let asked = asked_of_ytdlp("first", &args(&[&[local, &*page][..], &first].concat()), None);
    assert!(asked.contains(&page) && !asked.contains(&episode), "{asked}");
    // Nor when a page is typed beside it.
    std::fs::write(
        local,
        format!("{episode}\nytdl://ytsearch:anything\n{base}/list.m3u8\n"),
    )
    .unwrap();
    for (name, order) in [("page-first", [&*page, local]), ("list-first", [local, &*page])] {
        let asked = asked_of_ytdlp(name, &args(&order), None);
        let pages = asked.lines().map(|l| l.rsplit(' ').next().unwrap());
        assert_eq!(pages.collect::<Vec<_>>(), [page.as_str()], "{name}: {asked}");
    }
    // A list a server keeps is no page yt-dlp found.
    let served = format!("{base}/list.m3u8");
    assert_eq!(asked_of_ytdlp("served-list", &args(&[&served]), None), "");
    // And a film on a server plays from a list, with a page typed beside it.
    std::fs::copy(clip(30), dir.join("film.mkv")).unwrap();
    std::fs::write(local, format!("{base}/film.mkv\n")).unwrap();
    let mut t = Term::spawn("listed-film", true, &args(&[local, &page]), Stdio::null(), &[]);
    assert!(t.playing(Duration::from_secs(8)), "{}", t.output());
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
}

/// A pipe that holds a line; whoever opens and reads it takes the line away.
struct Marked(std::fs::File);

impl Marked {
    fn at(path: &Path) -> Self {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::OpenOptionsExt;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let open = std::fs::File::options()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path);
        let mut pipe = open.unwrap();
        pipe.write_all(b"not to be read").unwrap();
        Marked(pipe)
    }

    fn fill(&mut self) {
        self.0.write_all(b"not to be read").unwrap();
    }

    fn waiting(&self) -> i32 {
        let mut bytes = 0;
        // SAFETY: FIONREAD writes one int.
        assert_eq!(
            unsafe { libc::ioctl(self.0.as_raw_fd(), libc::FIONREAD, &mut bytes) },
            0
        );
        bytes
    }

    fn untouched(&mut self) -> bool {
        let mut left = [0; 64];
        self.0.read(&mut left).is_ok_and(|n| n == 14)
    }
}

#[test]
fn nothing_opens_a_pipe_that_lies_beside_a_film() {
    let dir = scratch("beside");
    std::fs::copy(clip(30), dir.join("film.mkv")).unwrap();
    // Found by its name, as captions; and named by a stream list.
    let mut captions = Marked::at(&dir.join("film.srt"));
    let mut part = Marked::at(&dir.join("part.ts"));
    let stream = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\npart.ts\n#EXT-X-ENDLIST\n";
    std::fs::write(dir.join("stream.m3u8"), stream).unwrap();
    std::fs::write(
        dir.join("sheet.cue"),
        "FILE \"part.ts\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n",
    )
    .unwrap();
    std::fs::write(dir.join("list.m3u"), "stream.m3u8\nsheet.cue\nfilm.mkv\n").unwrap();
    let list = dir.join("list.m3u");
    let wait = Duration::from_secs(5);
    let mut t = Term::spawn("beside-tty", true, &args(&[list.to_str().unwrap()]), Stdio::null(), &[]);
    assert!(t.playing(wait), "{}", std::fs::read_to_string(&t.trace).unwrap());
    t.send(b" ");
    t.sees("PAUSE");
    t.send(b"\x1b[<35;42;39M");
    wait_for_trace(&t.trace, "thumbnail ", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert!(captions.untouched(), "the captions were opened");
    assert!(part.untouched(), "the list reached the pipe");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_pipe_somebody_typed_plays_under_any_name() {
    let dir = scratch("typed-pipe");
    for (i, typed) in ["in.mkv", "./in.mkv", "$PWD/in.mkv", "file://$PWD/in.mkv"]
        .iter()
        .enumerate()
    {
        let script = format!(
            "cd '{}' && rm -f in.mkv && mkfifo in.mkv && {{ cat '{}' > in.mkv & }}; exec \"$0\" \"$@\" \"{typed}\"",
            dir.display(),
            clip(6)
        );
        let mut t = Term::spawn(
            &format!("typed-pipe-{i}"),
            true,
            &QUIET,
            Stdio::null(),
            &[(SHELL_JOB, &script)],
        );
        assert!(t.playing(Duration::from_secs(5)), "{typed}: {}", t.output());
        t.send(b"q");
        assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0), "{typed}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_file_that_never_answers_does_not_hold_the_player() {
    // Only a list somebody typed gets this far.
    let dir = scratch("never");
    let _pipe = Marked::at(&dir.join("part.ts"));
    let list = dir.join("stream.m3u8");
    std::fs::write(&list, stream_of("part.ts")).unwrap();
    let mut t = Term::spawn("never-tty", true, &args(&[list.to_str().unwrap()]), Stdio::null(), &[]);
    assert!(t.wait_for(TAKEN, Duration::from_secs(5)));
    let before = termios(&t.slave);
    std::thread::sleep(Duration::from_millis(700));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
    assert_eq!(termios(&t.slave), t.found);
    assert_ne!(before, t.found);
    assert!(
        t.output().trim_end().ends_with("\x1b[?1049l"),
        "the shell's screen is not back"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_read_that_holds_the_c_library_does_not_hold_the_exit() {
    // The keys an address names are read through a buffered file, which
    // `exit` waits for.
    let dir = scratch("buffered");
    let pipe = dir.join("keys");
    let keys = Marked::at(&pipe);
    let (base, _) = serve(dir.clone());
    let address = format!("tls://{}?cafile={}", base.trim_start_matches("http://"), pipe.display());
    let mut t = Term::spawn("buffered-tty", true, &args(&[&address]), Stdio::null(), &[]);
    let start = Instant::now();
    while keys.waiting() > 0 {
        assert!(start.elapsed() < Duration::from_secs(8), "the keys were never read");
        std::thread::sleep(Duration::from_millis(20));
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(9)), Some(0));
    assert_eq!(termios(&t.slave), t.found);
    std::fs::remove_dir_all(dir).unwrap();
}

fn stream_of(part: &str) -> String {
    format!("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\n{part}\n#EXT-X-ENDLIST\n")
}

/// Files that name a pipe in every way a reader follows, called `name.*`.
fn reaching(dir: &Path, name: &str, pipe: &Path) -> Vec<String> {
    let pipe = pipe.to_str().unwrap();
    let sheet = format!("FILE \"{pipe}\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n");
    let files = [
        ("edl", format!("# mpv EDL v0\n{pipe},0,10\n")),
        ("cue", format!("\u{feff}{sheet}")),
        (
            "late.cue",
            format!("TITLE \"x\"\n{}{sheet}", "REM nothing\n".repeat(6000)),
        ),
        ("ffconcat", format!("ffconcat version 1.0\nfile '{pipe}'\n")),
        ("m3u8", stream_of(pipe)),
    ];
    let write = |(end, text): (&str, String)| {
        let path = dir.join(format!("{name}.{end}"));
        std::fs::write(&path, text).unwrap();
        path.to_str().unwrap().to_owned()
    };
    files.into_iter().map(write).collect()
}

#[test]
fn a_list_reaches_only_what_it_names_itself() {
    let (dir, other) = (scratch("reach"), scratch("reach-other"));
    let mut pipe = Marked::at(&other.join("part.ts"));
    let part = other.join("part.ts");
    let film = dir.join("film.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    // Beside the film, under the name of its captions and its sound.
    for (file, end) in reaching(&dir, "x", &part)
        .iter()
        .zip(["srt", "en.srt", "de.ass", "fr.srt", "mka"])
    {
        std::fs::copy(file, dir.join(format!("film.{end}"))).unwrap();
    }
    let named = reaching(&dir, "named", &part);
    let list = dir.join("list.m3u");
    std::fs::write(&list, format!("{}\n{}\n", named.join("\n"), film.display())).unwrap();
    let wait = Duration::from_secs(8);
    let state = dir.join("state");
    let env = [("XDG_STATE_HOME", state.to_str().unwrap())];
    let sound = ["--set", "engine.options.audio-file-auto=fuzzy"];
    let mut runs = [
        vec![list.to_str().unwrap()],
        vec!["--resume"],
        vec![film.to_str().unwrap()],
    ];
    for (i, run) in runs.iter_mut().enumerate() {
        run.extend(sound);
        let mut t = Term::spawn(&format!("reach-{i}"), true, &args(run), Stdio::null(), &env);
        assert!(
            t.playing(wait),
            "{run:?}: {}",
            std::fs::read_to_string(&t.trace).unwrap()
        );
        // The previews open the film once more.
        t.send(b" ");
        t.sees("PAUSE");
        t.send(b"\x1b[<35;42;39M");
        wait_for_trace(&t.trace, "thumbnail ", 1);
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
        assert!(pipe.untouched(), "{run:?} read the pipe");
        pipe.fill();
    }
    // Under a film's name nobody expects more than a film.
    for (file, end) in named[..2].iter().zip(["mkv", "VOB"]) {
        let film = dir.join(format!("disguised.{end}"));
        std::fs::copy(file, &film).unwrap();
        let mut t = Term::spawn(
            "reach-disguised",
            true,
            &args(&[film.to_str().unwrap()]),
            Stdio::null(),
            &[],
        );
        assert_eq!(t.wait_exit(wait), Some(1), "{file}");
        assert!(pipe.untouched(), "{file} read the pipe under a film's name");
        pipe.fill();
    }
    // Typed by name each of them may do what it says.
    let mut t = Term::spawn("reach-typed", true, &args(&[&named[0]]), Stdio::null(), &[]);
    let start = Instant::now();
    while pipe.waiting() > 0 {
        assert!(start.elapsed() < wait, "the pipe is out of reach for everybody");
        std::thread::sleep(Duration::from_millis(20));
    }
    t.send(b"q");
    t.wait_exit(wait);
    for dir in [dir, other] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_caller_reaches_nothing_through_a_file_or_a_server() {
    let (dir, other) = (scratch("caller"), scratch("caller-other"));
    let part = other.join("part.ts");
    let mut pipe = Marked::at(&part);
    let files = reaching(&dir, "x", &part);
    let (base, hits) = serve(dir.clone());
    std::fs::write(dir.join("far.m3u8"), stream_of(&format!("file://{}", part.display()))).unwrap();
    let mut sources = files.clone();
    sources.push(format!("{base}/far.m3u8"));
    sources.push(format!("tls://127.0.0.1:9?cafile={}", part.display()));
    let tracks = |files: &[String]| {
        let subs: Vec<_> = files.iter().map(|f| serde_json::json!({"path": f})).collect();
        format!(
            r#","sub_files":{},"audio_files":{}"#,
            serde_json::json!(subs),
            serde_json::json!(files)
        )
    };
    let wait = Duration::from_secs(8);
    for (i, source) in sources.iter().enumerate() {
        let (session, result) = manifest(&dir, source, "", None);
        let session = ["--session", session.to_str().unwrap()];
        let mut t = Term::spawn(&format!("caller-{i}"), true, &session, Stdio::null(), &[]);
        assert_eq!(t.wait_exit(wait), Some(1), "{source}");
        assert!(pipe.untouched(), "{source} read the pipe");
        pipe.fill();
        let ended = std::fs::read_to_string(result).unwrap();
        assert!(ended.contains(r#""reason":"error""#), "{ended}");
    }
    assert!(
        hits.load(std::sync::atomic::Ordering::SeqCst) > 0,
        "the server was never asked"
    );
    let film = clip(30);
    std::fs::copy(&film, dir.join("film.mkv")).unwrap();
    for (i, source) in [film, format!("{base}/film.mkv")].iter().enumerate() {
        let (session, _) = manifest(&dir, source, &tracks(&files), None);
        let session = ["--session", session.to_str().unwrap()];
        let mut t = Term::spawn(&format!("caller-tracks-{i}"), true, &session, Stdio::null(), &[]);
        assert!(t.playing(wait), "{source}");
        wait_for_trace(&t.trace, "say Tracks not opened: x.edl", 1);
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
        assert!(pipe.untouched(), "a track beside {source} read the pipe");
        pipe.fill();
    }
    for dir in [dir, other] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// The names under which mpv looks for a disc in a folder.
const DISCS: [&str; 3] = ["VIDEO_TS.IFO", "VIDEO_TS/VIDEO_TS.IFO", "BDMV/MovieObject.bdmv"];

#[test]
fn a_folder_opens_nothing_under_the_names_of_a_disc() {
    let (dir, other) = (scratch("folders"), scratch("folders-other"));
    let part = other.join("part.ts");
    let mut pipe = Marked::at(&part);
    let wait = Duration::from_secs(8);
    let mut count = 0;
    let mut plays = |args: &[&str], what: &str| {
        count += 1;
        let mut t = Term::spawn(&format!("folders-{count}"), true, args, Stdio::null(), &[]);
        let trace = || std::fs::read_to_string(&t.trace).unwrap();
        assert!(t.playing(wait), "{what}: {}", trace());
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0), "{what}");
        assert!(pipe.untouched(), "{what} read the pipe");
        pipe.fill();
    };
    let linked = |folder: &Path, name: &str| {
        let place = folder.join(name);
        std::fs::create_dir_all(place.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&part, place).unwrap();
    };
    // Folders with the names of captions and of sound beside a film.
    for (i, (beside, disc)) in ["film.srt", "film.en.idx", "film.mka"]
        .into_iter()
        .zip(DISCS)
        .enumerate()
    {
        let home = dir.join(format!("beside-{i}"));
        linked(&home.join(beside), disc);
        let film = home.join("film.mkv");
        std::fs::copy(clip(30), &film).unwrap();
        let film = film.to_str().unwrap();
        let sound = ["--set", "engine.options.audio-file-auto=exact"];
        plays(&args(&[&[film][..], &sound].concat()), beside);
        let list = home.join("list.m3u");
        std::fs::write(&list, film).unwrap();
        plays(&args(&[&[list.to_str().unwrap()][..], &sound].concat()), beside);
        let (session, _) = manifest(&dir, film, "", None);
        plays(&["--session", session.to_str().unwrap()], beside);
    }
    // The folder itself, typed or named by a caller. With files alone under
    // these names it plays what lies in it.
    for (i, disc) in DISCS.into_iter().enumerate() {
        let home = dir.join(format!("disc-{i}"));
        linked(&home, disc);
        std::fs::copy(clip(30), home.join("film.mkv")).unwrap();
        let folder = home.to_str().unwrap();
        let (session, result) = manifest(&dir, folder, "", None);
        let session = ["--session", session.to_str().unwrap()];
        for args in [args(&[folder]), session.to_vec()] {
            let mut t = Term::spawn(&format!("disc-refused-{i}"), true, &args, Stdio::null(), &[]);
            assert_eq!(t.wait_exit(wait), Some(1), "{disc}");
        }
        let ended = std::fs::read_to_string(&result).unwrap();
        assert!(ended.contains("is not a media file"), "{ended}");
        std::fs::remove_file(home.join(disc)).unwrap();
        std::fs::write(home.join(disc), "nothing of a disc").unwrap();
        plays(&args(&[folder]), disc);
        plays(&session, disc);
    }
    // Behind mpv the name of an image leads to the same names in any case.
    let image = dir.join("disc.iso");
    linked(&image, "video_ts/video_ts.ifo");
    let mut t = Term::spawn(
        "disc-image",
        true,
        &args(&[image.to_str().unwrap()]),
        Stdio::null(),
        &[],
    );
    assert_eq!(t.wait_exit(wait), Some(1));
    assert!(pipe.untouched(), "the image read the pipe");
    for dir in [dir, other] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

fn ffmpeg(args: &[&str], to: &Path) {
    let run = Command::new("ffmpeg")
        .args(["-v", "error", "-y"])
        .args(args)
        .arg(to)
        .status();
    assert!(run.unwrap().success(), "{}", to.display());
}

#[test]
fn standard_input_plays_only_for_who_typed_it() {
    let dir = scratch("dash");
    let film = clip(30);
    let refused = |name: &str, script: String| {
        let mut t = Term::spawn(name, true, &QUIET, Stdio::null(), &[(SHELL_JOB, &script)]);
        assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(1), "{name}");
        assert!(!t.output().contains("\x1b_Ga=T"), "{name}: standard input played");
    };
    for (i, entry) in ["-", "file://-", "FILE://%2D", "file://file://-"].iter().enumerate() {
        std::fs::write(dir.join("list.m3u"), format!("{entry}\n")).unwrap();
        // The name of the list has no folder that would become part of the entry.
        let script = format!("cd '{}' && exec \"$0\" \"$@\" list.m3u < '{film}'", dir.display());
        refused(&format!("dash-{i}"), script);
    }
    let (session, _) = manifest(&dir, "file://-", "", None);
    let script = format!("exec \"$0\" --session '{}' < '{film}'", session.display());
    refused("dash-session", script);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_picture_beside_sound_is_read_as_nothing_else() {
    let (dir, other) = (scratch("cover"), scratch("cover-other"));
    let mut pipe = Marked::at(&other.join("part.ts"));
    let sound = dir.join("song.flac");
    ffmpeg(&["-f", "lavfi", "-i", "sine=duration=20"], &sound);
    let cover = dir.join("cover.png");
    let edits = format!("# mpv EDL v0\n{},0,10\n", other.join("part.ts").display());
    std::fs::write(&cover, edits).unwrap();
    let list = dir.join("list.m3u");
    std::fs::write(&list, "song.flac\n").unwrap();
    let wait = Duration::from_secs(8);
    for (i, source) in [&sound, &list].into_iter().enumerate() {
        let args = args(&[source.to_str().unwrap()]);
        let mut t = Term::spawn(&format!("cover-{i}"), true, &args, Stdio::null(), &[]);
        wait_for_trace(&t.trace, "file loaded", 1);
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
        assert!(pipe.untouched(), "{} read the pipe", source.display());
        pipe.fill();
    }
    ffmpeg(
        &["-f", "lavfi", "-i", "testsrc=size=320x180:duration=1", "-frames:v", "1"],
        &cover,
    );
    for (i, source) in [&sound, &list].into_iter().enumerate() {
        let args = args(&[source.to_str().unwrap()]);
        let mut t = Term::spawn(&format!("cover-real-{i}"), true, &args, Stdio::null(), &[]);
        assert!(t.playing(wait), "no picture beside {}", source.display());
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
    }
    for dir in [dir, other] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

/// The index of captions that are pictures; those lie in the `.sub` beside it.
const INDEX: &str = "# VobSub index file, v7 (do not modify this line!)\nsize: 320x240\nid: it, index: 0\ntimestamp: 00:00:01:000, filepos: 000000000\n";

#[test]
fn an_index_of_pictures_does_not_lead_to_a_pipe() {
    let dir = scratch("index");
    std::fs::write(dir.join("x.idx"), INDEX).unwrap();
    std::fs::write(dir.join("list.m3u"), "x.idx\n").unwrap();
    let mut pipe = Marked::at(&dir.join("x.sub"));
    let wait = Duration::from_secs(8);
    let list = dir.join("list.m3u");
    let mut t = Term::spawn("index-list", true, &args(&[list.to_str().unwrap()]), Stdio::null(), &[]);
    assert_eq!(t.wait_exit(wait), Some(1));
    assert!(pipe.untouched(), "the list read the pipe");
    // The name says nothing about what it is.
    std::fs::write(dir.join("c"), INDEX).unwrap();
    let mut pipe = Marked::at(&dir.join("c.sub"));
    let film = scratch("index-film").join("film.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    let subs = format!(r#","sub_files":[{{"path":"{}"}}]"#, dir.join("c").display());
    let (session, _) = manifest(&dir, film.to_str().unwrap(), &subs, None);
    let session = ["--session", session.to_str().unwrap()];
    let mut t = Term::spawn("index-caller", true, &session, Stdio::null(), &[]);
    assert!(t.playing(wait));
    wait_for_trace(&t.trace, "say Tracks not opened: c", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert!(pipe.untouched(), "the caller's captions read the pipe");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_index_does_not_lead_out_of_its_folder() {
    // mpv takes the dot in the folder's name for the one before an ending.
    let dir = scratch("dotted");
    std::fs::create_dir(dir.join("v.1")).unwrap();
    let index = dir.join("v.1/a");
    std::fs::write(&index, INDEX).unwrap();
    let mut pipe = Marked::at(&dir.join("v.sub"));
    let film = dir.join("film.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    let list = dir.join("list.m3u");
    std::fs::write(&list, "v.1/a\nfilm.mkv\n").unwrap();
    let wait = Duration::from_secs(8);
    let track = |kind: &str, file: serde_json::Value| format!(r#","{kind}":[{file}]"#);
    let path = index.to_str().unwrap();
    let (captions, sound) = (
        track("sub_files", serde_json::json!({"path": path})),
        track("audio_files", serde_json::json!(path)),
    );
    // Nothing beside this one gives the pipe away.
    let far = scratch("dotted-film").join("film.mkv");
    std::fs::copy(clip(30), &far).unwrap();
    let film = far.to_str().unwrap();
    for (name, source, extra, plays) in [
        ("dotted-list", None, "", true),
        ("dotted-source", Some(path), "", false),
        ("dotted-captions", Some(film), &*captions, true),
        ("dotted-sound", Some(film), &*sound, true),
    ] {
        let session = source.map(|source| manifest(&dir, source, extra, None).0);
        let all = match &session {
            Some(session) => vec!["--session", session.to_str().unwrap()],
            None => args(&[list.to_str().unwrap()]),
        };
        let mut t = Term::spawn(name, true, &all, Stdio::null(), &[]);
        if plays {
            assert!(t.playing(wait), "{name}");
            t.send(b"q");
        }
        assert_eq!(t.wait_exit(wait), Some(i32::from(!plays)), "{name}");
        assert!(pipe.untouched(), "{name} read the pipe");
        pipe.fill();
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_caption_file_that_never_answers_does_not_hold_the_player() {
    let dir = scratch("late-captions");
    let captions = dir.join("late.srt");
    std::fs::write(&captions, "1\n00:00:01,000 --> 00:00:02,000\nHello\n").unwrap();
    let mut silent = Marked::at(&dir.join("silent"));
    assert!(silent.untouched());
    let subs = format!(r#","sub_files":[{{"path":"{}"}}]"#, captions.display());
    let (session, result) = manifest(&dir, &clip(30), &subs, None);
    let session = ["--session", session.to_str().unwrap()];
    let slow = [(LINK, "100 800")];
    let mut t = Term::spawn("late-captions-tty", true, &session, Stdio::null(), &slow);
    // The file was checked. While the terminal takes its time to answer, a
    // pipe that stays silent moves in, as a disk that hangs would.
    assert!(t.wait_for("\x1b[c", PATIENCE));
    std::fs::rename(dir.join("silent"), &captions).unwrap();
    wait_for_trace(&t.trace, "sub-add", 1);
    std::thread::sleep(Duration::from_millis(300));
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    assert_eq!(termios(&t.slave), t.found);
    let log = std::fs::read_to_string(&t.trace).unwrap();
    assert!(!log.contains("file loaded"), "the captions opened: {log}");
    let ended = std::fs::read_to_string(result).unwrap();
    assert!(ended.contains(r#""reason":"quit""#), "{ended}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_viewers_own_format_options_stay_and_undo_no_limit() {
    let dir = scratch("own-options");
    std::fs::create_dir(dir.join("parts")).unwrap();
    let mut pipe = Marked::at(&dir.join("parts/part.ts"));
    // The concat reader looks after its parts itself, whatever mpv allows.
    std::fs::write(dir.join("film.mkv"), "ffconcat version 1.0\nfile parts/part.ts\n").unwrap();
    std::fs::copy(clip(30), dir.join("good.mkv")).unwrap();
    std::fs::write(dir.join("list.m3u"), "film.mkv\ngood.mkv\n").unwrap();
    let config = dir.join("config.toml");
    std::fs::write(
        &config,
        "[engine.options]\ndemuxer-lavf-o = 'protocol_whitelist=[file,http,crypto,data]'\n",
    )
    .unwrap();
    let list = dir.join("list.m3u");
    let extra = [list.to_str().unwrap(), "--config", config.to_str().unwrap()];
    let mut t = Term::spawn("own-options-tty", true, &args(&extra), Stdio::null(), &[]);
    assert!(
        t.playing(Duration::from_secs(8)),
        "the options keep a film from opening"
    );
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
    assert!(pipe.untouched(), "the list read the pipe");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn captions_keep_their_limits_beside_a_film_of_any_name() {
    let dir = scratch("odd");
    std::fs::create_dir(dir.join("parts")).unwrap();
    let mut pipe = Marked::at(&dir.join("parts/part.ts"));
    let wait = Duration::from_secs(8);
    // mpv does not count this ending among those of films.
    let film = dir.join("film.vob");
    std::fs::copy(clip(30), &film).unwrap();
    let cue = "1\n00:00:00,000 --> 00:00:05,000\nHello\n";
    std::fs::write(dir.join("film.srt"), cue).unwrap();
    std::fs::write(dir.join("film.en.srt"), "ffconcat version 1.0\nfile parts/part.ts\n").unwrap();
    // A folder of captions may hold a pipe as well.
    std::fs::create_dir(dir.join("subs")).unwrap();
    let mut beside = Marked::at(&dir.join("subs/film.srt"));
    let film = film.to_str().unwrap();
    let mut t = Term::spawn("odd-tty", true, &args(&[film]), Stdio::null(), &[]);
    assert!(t.playing(wait));
    t.send(b" t");
    let screen = t.sees("* film.srt");
    let captions = |screen: &[String]| {
        screen
            .iter()
            .filter(|r| r.rsplit_once('│').is_some_and(|(_, panel)| panel.contains(".srt")))
            .count()
    };
    assert_eq!(captions(&screen), 1, "{screen:?}");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert!(pipe.untouched(), "the captions read the pipe");
    let folder = [film, "--set", "engine.options.sub-file-paths=subs"];
    let mut t = Term::spawn("odd-folder", true, &args(&folder), Stdio::null(), &[]);
    assert!(t.playing(wait), "{}", std::fs::read_to_string(&t.trace).unwrap());
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert!(beside.untouched(), "the pipe among the captions was opened");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_choice_of_captions_goes_on_to_the_next_episode() {
    let dir = scratch("season");
    for episode in ["one", "two"] {
        std::fs::copy(clip(30), dir.join(format!("{episode}.mkv"))).unwrap();
        for lang in ["de", "en", "it"] {
            let cue = format!("1\n00:00:00,000 --> 00:00:29,000\n{lang}\n");
            std::fs::write(dir.join(format!("{episode}.{lang}.srt")), cue).unwrap();
        }
    }
    let mut t = Term::spawn("season-tty", true, &args(&[dir.to_str().unwrap()]), Stdio::null(), &[]);
    assert!(t.playing(Duration::from_secs(8)));
    t.send(b":sub it\r");
    let chosen = |rows: &[String]| rows.iter().any(|r| r.contains("subs ita") || r.contains("subs it"));
    t.see("the Italian captions", chosen);
    t.send(b":n\r");
    wait_for_trace(&t.trace, "file loaded", 2);
    t.send(b" ");
    let two = |rows: &[String]| rows.iter().any(|r| r.contains("two")) && chosen(rows);
    t.see("the same choice", two);
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_callers_tracks_do_not_share_the_limits_of_the_film() {
    let dir = scratch("mixed");
    let film = dir.join("film.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    std::fs::write(dir.join("side.idx"), INDEX).unwrap();
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "color=size=64x64:rate=5:duration=2",
            "-c:v",
            "mpeg2video",
            "-f",
            "vob",
        ],
        &dir.join("side.sub"),
    );
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=duration=8",
            "-c:a",
            "mp2",
            "-hls_time",
            "2",
            "-hls_list_size",
            "0",
        ],
        &dir.join("sound.m3u8"),
    );
    let (base, _) = serve(dir.clone());
    let pictures = format!(r#","sub_files":[{{"path":"{}"}}]"#, dir.join("side.idx").display());
    let sound = format!(r#","audio_files":["{base}/sound.m3u8"]"#);
    let address = base.trim_start_matches("http://");
    for (i, (source, extra, shows)) in [
        (format!("{base}/film.mkv"), pictures, "pictures"),
        (film.to_str().unwrap().into(), sound, address),
    ]
    .iter()
    .enumerate()
    {
        let (session, _) = manifest(&dir, source, extra, None);
        let session = ["--session", session.to_str().unwrap()];
        let mut t = Term::spawn(&format!("mixed-{i}"), true, &session, Stdio::null(), &[]);
        assert!(t.playing(Duration::from_secs(8)), "{source}");
        t.send(b" t");
        t.sees(shows);
        t.send(b"q");
        assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_callers_track_does_not_lend_its_reach_to_another() {
    let dir = scratch("lent");
    let (film, web) = (dir.join("film.mkv"), scratch("lent-web"));
    std::fs::copy(clip(30), &film).unwrap();
    std::fs::copy(clip(30), web.join("film.mkv")).unwrap();
    ffmpeg(
        &["-f", "lavfi", "-i", "sine=duration=30", "-c:a", "flac"],
        &dir.join("own.mka"),
    );
    let (base, _) = serve(web.clone());
    // Asked by a list on this machine, nobody should come here.
    let elsewhere = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    elsewhere.set_nonblocking(true).unwrap();
    let list = format!(
        r#"<?xml version="1.0"?><MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static"
        mediaPresentationDuration="PT4S" minBufferTime="PT1S" profiles="urn:mpeg:dash:profile:isoff-on-demand:2011">
        <Period><AdaptationSet mimeType="video/mp2t"><Representation id="1" bandwidth="1" codecs="avc1.42c00d"
        width="320" height="180"><BaseURL>http://{}/part.ts</BaseURL></Representation></AdaptationSet></Period></MPD>"#,
        elsewhere.local_addr().unwrap()
    );
    let disguised = dir.join("disguised.ts");
    std::fs::write(&disguised, list).unwrap();
    let (film, disguised, own) = (film.to_str().unwrap(), disguised.to_str().unwrap(), dir.join("own.mka"));
    let far = format!("{base}/film.mkv");
    let wait = Duration::from_secs(8);
    for (i, (source, sound, says)) in [
        (&*far, disguised, Some("say Tracks not opened: disguised.ts")),
        (disguised, &*far, None),
        (film, disguised, None),
        (&*far, own.to_str().unwrap(), Some("audio-add")),
    ]
    .into_iter()
    .enumerate()
    {
        let extra = format!(r#","audio_files":["{sound}"]"#);
        let (session, _) = manifest(&dir, source, &extra, None);
        let session = ["--session", session.to_str().unwrap()];
        let mut t = Term::spawn(&format!("lent-tty-{i}"), true, &session, Stdio::null(), &[]);
        let plays = source != disguised;
        if plays {
            assert!(t.playing(wait), "{source} with {sound}");
        }
        if let Some(says) = says {
            wait_for_trace(&t.trace, says, 1);
        }
        if sound.ends_with("own.mka") {
            t.send(b" t");
            // The caller's sound is the one that plays, not the film's own.
            t.see("the caller's sound", |s| s.iter().any(|r| r.contains("* own.mka")));
        }
        if plays {
            std::thread::sleep(Duration::from_millis(300));
            t.send(b"q");
        }
        assert_eq!(t.wait_exit(wait), Some(i32::from(!plays)), "{source} with {sound}");
        let came = elsewhere.accept();
        assert!(came.is_err(), "{source} with {sound} went to another server");
    }
    for dir in [dir, web] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_film_that_claims_an_absurd_shape_ends_nothing() {
    let dir = scratch("absurd");
    let wait = Duration::from_secs(8);
    for (name, size, pixel) in [("wide", "480x2160", "32767/1"), ("tall", "16x4096", "1/32767")] {
        let film = dir.join(format!("{name}.mov"));
        let source = format!("testsrc2=size={size}:rate=10:duration=20,setsar={pixel}");
        ffmpeg(&["-f", "lavfi", "-i", &source, "-c:v", "mjpeg"], &film);
        let film = film.to_str().unwrap();
        let mut t = Term::spawn(&format!("absurd-{name}"), true, &args(&[film]), Stdio::null(), &[]);
        wait_for_trace(&t.trace, "file loaded", 1);
        t.send(b" ");
        let screen = t.sees("PAUSE");
        // The pointer comes to rest on the timeline.
        let row = screen.iter().position(|r| r.contains('╋')).unwrap() + 1;
        t.send(format!("\x1b[<35;42;{row}M").as_bytes());
        wait_for_trace(&t.trace, "thumbnail ", 1);
        let shot = dir.join(name);
        t.send(format!(":w {}\r", shot.display()).as_bytes());
        wait_for_trace(&t.trace, "say Saved", 1);
        let png = std::fs::read(shot.with_extension("png")).unwrap();
        let side = |at: usize| u32::from_be_bytes(png[at..at + 4].try_into().unwrap());
        assert!(
            (1..=16384).contains(&side(16)) && (1..=16384).contains(&side(20)),
            "{} {}",
            side(16),
            side(20)
        );
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0), "{name}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A zip archive of files stored as they are.
fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let (mut out, mut index) = (Vec::new(), Vec::new());
    for (name, body) in files {
        let mut entry = vec![20, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        entry.extend(crc32fast::hash(body).to_le_bytes());
        entry.extend([(body.len() as u32).to_le_bytes(); 2].concat());
        entry.extend((name.len() as u16).to_le_bytes());
        entry.extend([0, 0]);
        index.extend(b"PK\x01\x02\x14\0");
        index.extend(&entry);
        index.extend([0; 10]);
        index.extend((out.len() as u32).to_le_bytes());
        index.extend(name.as_bytes());
        out.extend(b"PK\x03\x04");
        out.extend(&entry);
        out.extend(name.as_bytes());
        out.extend(*body);
    }
    let at = out.len() as u32;
    let count = (files.len() as u16).to_le_bytes();
    out.extend(&index);
    out.extend(b"PK\x05\x06\0\0\0\0");
    out.extend([count, count].concat());
    out.extend([(index.len() as u32).to_le_bytes(), at.to_le_bytes()].concat());
    out.extend([0, 0]);
    out
}

#[test]
fn an_archive_plays_for_who_typed_it() {
    let (dir, other) = (scratch("archive"), scratch("archive-other"));
    let mut pipe = Marked::at(&other.join("part.ts"));
    let edits = format!("# mpv EDL v0\n{},0,10\n", other.join("part.ts").display());
    let film = std::fs::read(clip(30)).unwrap();
    // One entry reaches out of the archive, as a file in a list might.
    let files = [("a.edl", edits.as_bytes()), ("b | c.mkv", &film)];
    let zip = dir.join("films 100%.zip");
    std::fs::write(&zip, archive(&files)).unwrap();
    let wait = Duration::from_secs(8);
    let mut t = Term::spawn(
        "archive-typed",
        true,
        &args(&[zip.to_str().unwrap()]),
        Stdio::null(),
        &[],
    );
    assert!(t.playing(wait), "{}", std::fs::read_to_string(&t.trace).unwrap());
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert!(pipe.untouched(), "the archive read the pipe");
    let list = dir.join("list.m3u");
    std::fs::write(&list, "films 100%.zip\n").unwrap();
    let mut t = Term::spawn(
        "archive-listed",
        true,
        &args(&[list.to_str().unwrap()]),
        Stdio::null(),
        &[],
    );
    assert_eq!(t.wait_exit(wait), Some(1));
    for dir in [dir, other] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_queue_keeps_no_file_a_server_named() {
    let (dir, private) = (scratch("served"), scratch("served-private"));
    let (named, typed) = (private.join("named.mkv"), dir.join("typed.mkv"));
    for film in [&named, &typed] {
        std::fs::copy(clip(30), film).unwrap();
    }
    std::fs::write(dir.join("far.m3u"), format!("{}\n", named.display())).unwrap();
    let (base, _) = serve(dir.clone());
    let list = dir.join("list.m3u");
    std::fs::write(&list, format!("{base}/far.m3u\n")).unwrap();
    let list = list.to_str().unwrap();
    let state = dir.join("state");
    let env = [("XDG_STATE_HOME", state.to_str().unwrap())];
    let args = args(&[list, typed.to_str().unwrap()]);
    let watched = std::ffi::CString::new(private.to_str().unwrap()).unwrap();
    // SAFETY: a new descriptor and a NUL-terminated path.
    let mut opened = unsafe {
        let watch = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        assert!(libc::inotify_add_watch(watch, watched.as_ptr(), libc::IN_OPEN) >= 0);
        std::fs::File::from_raw_fd(watch)
    };
    let mut t = Term::spawn("served-tty", true, &args, Stdio::null(), &env);
    wait_for_trace(&t.trace, "file loaded", 1);
    // Not even the player has a look at it.
    wait_for_trace(&t.trace, "refused named.mkv", 1);
    assert!(t.playing(Duration::from_secs(8)));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(8)), Some(0));
    let queue = std::fs::read_to_string(state.join("kinetty/queue.json")).unwrap();
    assert!(queue.contains("typed.mkv") && !queue.contains("named.mkv"), "{queue}");
    // Nor at what lies beside it.
    let looks = opened.read(&mut [0; 512]).map_err(|e| e.kind());
    assert_eq!(
        looks,
        Err(std::io::ErrorKind::WouldBlock),
        "somebody looked through the folder"
    );
    for dir in [dir, private] {
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn a_player_mpv_holds_still_ends_when_asked_to() {
    let dir = scratch("held");
    // mpv opens this for its sound and waits for a reader that never comes.
    let pipe = dir.join("sound.wav");
    let name = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
    // SAFETY: a NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let film = clip(30);
    let (session, result) = manifest(&dir, &film, "", None);
    let text = std::fs::read_to_string(&session).unwrap();
    std::fs::write(&session, text.replace(r#""ao":"null","#, "")).unwrap();
    let file = format!("engine.options.ao-pcm-file={}", pipe.display());
    let sound = ["--set", "engine.options.ao=pcm", "--set", &file];
    let typed = args(&[&[film.as_str()][..], &sound].concat());
    let called = [&["--session", session.to_str().unwrap()][..], &sound].concat();
    for (how, args) in [("ctrl-c", typed), ("signal", called)] {
        let mut t = Term::spawn(&format!("held-{how}"), true, &args, Stdio::null(), &[]);
        wait_for_trace(&t.trace, "file loaded", 1);
        std::thread::sleep(Duration::from_millis(500));
        // The panel asks mpv, should nothing else have.
        t.send(b"i");
        std::thread::sleep(Duration::from_millis(700));
        if how == "ctrl-c" {
            t.send(b"\x03");
        } else {
            // SAFETY: the player this test started.
            unsafe { libc::kill(t.child.id() as i32, libc::SIGTERM) };
        }
        assert_eq!(t.wait_exit(Duration::from_secs(12)), Some(130), "{how}");
        let trace = std::fs::read_to_string(&t.trace).unwrap();
        assert!(trace.contains("leaving without it"), "mpv was not held: {trace}");
        assert_eq!(termios(&t.slave), t.found, "{how}");
    }
    let ended = std::fs::read_to_string(result).unwrap();
    assert!(ended.contains(r#""reason":"cancelled""#), "{ended}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_multiplexer_is_named_when_it_keeps_the_pictures() {
    let film = clip(30);
    let mut t = Term::spawn(
        "inside-tmux",
        false,
        &args(&[&film]),
        Stdio::null(),
        &[("TMUX", "/tmp/x,1,0")],
    );
    assert_eq!(t.wait_exit(PATIENCE), Some(1));
    let said = t.stderr();
    assert!(said.contains("Run kinetty outside tmux"), "{said}");
}

#[test]
fn the_picture_on_the_screen_is_saved_and_replaced_only_when_asked() {
    let dir = scratch("save");
    let film = dir.join("film.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    let mut t = paused("save-tty", &["--start", "10", film.to_str().unwrap()], 160, 45);
    let save = |t: &mut Term, command: &str, says: &str| {
        t.send(format!("{command}\r").as_bytes());
        let start = Instant::now();
        let trace = || std::fs::read_to_string(&t.trace).unwrap();
        while !trace().lines().any(|l| l.starts_with("say ") && l.contains(says)) {
            assert!(start.elapsed() < PATIENCE, "{command}: {}", trace());
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let shot = dir.join("shot.png");
    save(&mut t, &format!(":w {}/shot", dir.display()), "Saved");
    let first = std::fs::read(&shot).unwrap();
    // The film's own size, whatever the terminal's.
    let size = |at: usize| u32::from_be_bytes(first[at..at + 4].try_into().unwrap());
    assert_eq!((&first[1..4], size(16), size(20)), (&b"PNG"[..], 320, 180));
    // A folder gets a file named after the film and the time.
    save(&mut t, &format!(":w {}/", dir.display()), "film-00.00.1");
    wait_for_trace(&t.trace, "say Saved", 2);
    std::fs::write(&shot, "mine").unwrap();
    save(&mut t, &format!(":w {}", shot.display()), "say Not saved: ");
    assert_eq!(std::fs::read(&shot).unwrap(), b"mine");
    // One way to name the file, before, in the refusal and after.
    let short = format!("{}/shot.png", dir.file_name().unwrap().display());
    t.sees(&format!("{short} exists (:w! replaces it)"));
    t.send(format!(":w! {}/config/../shot", dir.display()).as_bytes());
    t.see("the file", |s| {
        s[44].contains(&short) && !s[44].contains("/../shot.png")
    });
    t.send(b"\r");
    wait_for_trace(&t.trace, "say Saved", 3);
    // Not the same bytes: smoothing out bands leaves other grain each time.
    assert_eq!(std::fs::read(&shot).unwrap()[..24], first[..24]);
    save(&mut t, &format!(":w {}/loud.PNG", dir.display()), "loud.PNG  ");
    assert_eq!(std::fs::read(dir.join("loud.PNG")).unwrap()[..24], first[..24]);
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_picture_on_its_way_is_there_when_the_player_ends() {
    let dir = scratch("saving");
    let shot = dir.join("shot.png");
    let source = "av://lavfi:testsrc2=size=3840x2160:rate=5:duration=60";
    let write = format!(":w! {}\r", shot.display());
    let begun = || {
        let names = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name());
        names.filter(|n| n.to_string_lossy().ends_with(".part")).count()
    };
    for (keys, name) in [
        ("q", "saving-waits"),
        ("qq", "saving-leaves"),
        ("\x03", "saving-ctrl-c"),
    ] {
        std::fs::write(&shot, "mine").unwrap();
        let mut t = paused(name, &[source], 160, 45);
        t.send(write.as_bytes());
        wait_for_trace(&t.trace, "say Saving", 1);
        t.send(keys.as_bytes());
        assert_eq!(t.wait_exit(PATIENCE), Some(0), "{keys:?}");
        let (file, told) = (std::fs::read(&shot).unwrap(), t.stderr());
        if keys == "q" {
            let size = [3840u32.to_be_bytes(), 2160u32.to_be_bytes()].concat();
            assert_eq!((&file[1..4], &file[16..24]), (&b"PNG"[..], &size[..]));
            assert!(file.ends_with(b"IEND\xaeB`\x82") && told.is_empty(), "{told}");
        } else {
            assert_eq!(file, b"mine", "{keys:?}");
            // On a busy machine the player gives up closing, and says it may be.
            let said = ["not saved: ", "may not be saved: "].iter().any(|s| told.contains(s));
            assert!(said && told.contains("shot.png"), "{told}");
        }
        assert_eq!(begun(), 0, "{keys:?} left a file behind");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn what_closing_left_unsaved_is_said_on_the_terminal() {
    let dir = scratch("slow-disk");
    let config = dir.join("config.toml");
    std::fs::write(&config, "").unwrap();
    let film = clip(30);
    let args = args(&["--config", config.to_str().unwrap(), &film]);
    let none = Stdio::null;
    let mut t = Term::spawn_with_output("slow-disk-tty", true, &args, none(), none(), true, &[]);
    assert!(t.playing(PATIENCE));
    // A pipe nobody writes to answers as a disk that is gone: never. The first
    // look at the file is the player's, the next one the saver's.
    std::fs::remove_file(&config).unwrap();
    let name = std::ffi::CString::new(config.to_str().unwrap()).unwrap();
    // SAFETY: a NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    t.send(b"o");
    t.sees("Subtitles");
    t.send(b"l");
    use std::os::unix::fs::OpenOptionsExt;
    let mut writer = std::fs::OpenOptions::new();
    writer.write(true).custom_flags(libc::O_NONBLOCK);
    let start = Instant::now();
    while writer.open(&config).is_err() {
        assert!(start.elapsed() < PATIENCE, "nobody looked at the file");
        std::thread::sleep(Duration::from_millis(1));
    }
    std::thread::sleep(Duration::from_millis(300));
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    let told = t.wait_for("may not be saved: the last change of a setting", PATIENCE);
    assert!(told, "{}", std::fs::read_to_string(&t.trace).unwrap());
    assert_eq!(termios(&t.slave), t.found);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn two_tracks_of_subtitles_show_at_once() {
    let dir = scratch("two-subs");
    let film = dir.join("film.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    for lang in ["de", "en"] {
        let cue = format!("1\n00:00:00,000 --> 00:00:29,000\n{lang}\n");
        std::fs::write(dir.join(format!("film.{lang}.srt")), cue).unwrap();
    }
    let mut t = paused("two-subs-tty", &[film.to_str().unwrap()], 160, 45);
    let status = |t: &Term, want: &str| {
        let shown = |r: &String| Some(r.split_once("subs ")?.1.split(' ').next()? == want);
        t.see(want, |rows| rows.iter().any(|r| shown(r) == Some(true)));
    };
    t.send(b":sub en\r");
    status(&t, "en");
    t.send(b":sub2 de\r");
    status(&t, "en+de");
    // The track that shows at the top moves down, and the top is free.
    t.send(b":sub de\r");
    status(&t, "de");
    // The key offers only what is not on the screen, and then nothing.
    t.send(b"S");
    status(&t, "de+en");
    t.send(b"S");
    status(&t, "de");
    t.send(b":sub2 1\r");
    assert!(t.wait_for("already shown", PATIENCE));
    // The same choice in the panel, on the row after the tracks.
    t.send(b"tjjjjl");
    status(&t, "de+en");
    t.send(b"\x1b");
    std::thread::sleep(Duration::from_millis(300));
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

/// The lines of a wide film leave black bars above and below the picture. The
/// second subtitles belong in the upper one.
#[test]
fn a_second_line_stands_in_the_bar_above_a_wide_film() {
    let dir = scratch("second-line");
    let film = dir.join("film.mkv");
    ffmpeg(
        &["-f", "lavfi", "-i", "color=black:size=1280x720:rate=10:duration=5"],
        &film,
    );
    let cue = "1\n00:00:00,000 --> 00:00:05,000\nHIGH\n";
    std::fs::write(dir.join("film.en.srt"), cue).unwrap();
    let mut t = paused("second-line-tty", &[film.to_str().unwrap()], 160, 45);
    let still = dir.join("still.png");
    t.send(format!(":sub off\r:sub2 en\r:w {}\r", still.display()).as_bytes());
    wait_for_trace(&t.trace, "say Saved", 1);
    let gray = dir.join("still.gray");
    ffmpeg(
        &["-i", still.to_str().unwrap(), "-f", "rawvideo", "-pix_fmt", "gray"],
        &gray,
    );
    let gray = std::fs::read(gray).unwrap();
    let lit: Vec<usize> = (0..720)
        .filter(|y| gray[y * 1280..][..1280].iter().any(|p| *p > 128))
        .collect();
    // A film of 2.35 to 1 has bars of 87 rows.
    assert!(lit.len() > 10 && lit[0] > 20 && *lit.last().unwrap() < 87, "{lit:?}");
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_spoken_line_is_heard_again() {
    let (dir, film) = captioned("replay", STATION.as_bytes());
    let pause = ["--set", "engine.options.pause=yes", "--start"];
    let replay = |name: &str, at: &str, extra: &[&str], keys: &str| {
        let args = args(&[&pause[..], &[at, film.as_str()], extra].concat());
        let mut t = Term::spawn(name, true, &args, Stdio::null(), &[]);
        assert!(
            t.playing(PATIENCE),
            "{name}: {}",
            std::fs::read_to_string(&t.trace).unwrap()
        );
        t.sees("PAUSE");
        t.send(keys.as_bytes());
        t
    };
    let quit = |mut t: Term| {
        t.send(b"q");
        assert_eq!(t.wait_exit(PATIENCE), Some(0));
    };
    // Where from, with what, which keys, and the time it goes on from. The
    // lines start at 3, 8.25 and 15; two rows make the first one.
    let later = ["--set", "engine.options.sub-delay=\"2\""];
    let sooner = ["--set", "engine.options.sub-delay=\"-2\""];
    let cases: [(&str, &[&str], &str, &str); 9] = [
        ("7", &[], "r", "3.000"),
        // The third line has only begun: the one before is meant.
        ("8.4", &[], "r", "3.000"),
        ("9.5", &[], "r", "8.250"),
        // In the silence after a line that line is the last one.
        ("12", &[], "r", "8.250"),
        ("12", &[], "2r", "3.000"),
        ("20", &[], "3r", "3.000"),
        // There is nothing before the first.
        ("3.2", &[], "r", "3.000"),
        // The delay moves the lines, not the film.
        ("11", &later, "r", "10.250"),
        ("7.5", &sooner, "r", "6.250"),
    ];
    for (i, (at, extra, keys, to)) in cases.into_iter().enumerate() {
        let t = replay(&format!("replay-{i}"), at, extra, keys);
        wait_for_trace(&t.trace, &format!("seek {to} absolute"), 1);
        wait_for_trace(&t.trace, "set pause no", 1);
        quit(t);
    }
    let t = replay("replay-none", "7", &["--set", "engine.options.sid=no"], "r");
    wait_for_trace(&t.trace, "say No subtitles selected", 1);
    quit(t);
    let t = replay("replay-early", "1", &[], "r");
    wait_for_trace(&t.trace, "say No line before this one", 1);
    quit(t);
    // Only the track at the top: the delay is its own as well.
    let top = [
        "--set",
        "engine.options.sid=no",
        "--set",
        "engine.options.secondary-sid=\"1\"",
    ];
    let mut t = replay("replay-top", "9.5", &top, ":sd +0.5\r");
    wait_for_trace(&t.trace, "set secondary-sub-delay 0.500", 1);
    t.send(b"r");
    wait_for_trace(&t.trace, "seek 8.750 absolute", 1);
    assert!(!std::fs::read_to_string(&t.trace).unwrap().contains("seek 3.000"));
    quit(t);
    // The one it starts with, too.
    let t = replay("replay-top-later", "11", &[&top[..], &later[..]].concat(), "r");
    wait_for_trace(&t.trace, "set secondary-sub-delay 2.000", 1);
    wait_for_trace(&t.trace, "seek 10.250 absolute", 1);
    quit(t);
    // Inside the film mpv knows a line once it has come by. Opened behind it,
    // the player reads the track, the one at the top as well.
    put_inside(&dir, "talk.srt", &film);
    for (name, extra) in [("replay-inside", &[][..]), ("replay-inside-top", &top[..])] {
        let t = replay(name, "12", extra, "r");
        wait_for_trace(&t.trace, "say Reading dialogue", 1);
        wait_for_trace(&t.trace, "seek 8.250 absolute", 1);
        quit(t);
    }
    // A jump leaves lines out, so the last one mpv has read is not the one
    // before.
    let mut t = replay("replay-jump", "4", &[], ":14\r");
    t.sees("0:14");
    t.send(b"r");
    wait_for_trace(&t.trace, "say Reading dialogue", 1);
    wait_for_trace(&t.trace, "seek 8.250 absolute", 1);
    quit(t);
    // Captions can be early by more than the film has run.
    let early = ["--set", "engine.options.sub-delay=\"-5\""];
    let t = replay("replay-early", "2", &early, "r");
    wait_for_trace(&t.trace, "say Again from 0:00", 1);
    quit(t);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_sign_inside_a_film_is_not_heard_again() {
    let (dir, film) = captioned("replay-sign", b"");
    let _ = std::fs::remove_file(dir.join("talk.srt"));
    let head = "[Script Info]\nScriptType: v4.00+\n[V4+ Styles]\n\
                Format: Name, Fontname, Fontsize\nStyle: D,Sans,20\n[Events]\n\
                Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n";
    let row = |start: u32, text: &str| {
        format!(
            "Dialogue: 0,0:00:{start:02}.00,0:00:{:02}.00,D,,0,0,0,,{text}\n",
            start + 1
        )
    };
    let rows = [row(3, "One"), row(6, "Two"), row(9, "{\\pos(20,20)}SHOP")].concat();
    std::fs::write(dir.join("talk.ass"), head.to_owned() + &rows).unwrap();
    put_inside(&dir, "talk.ass", &film);
    let mut t = paused("replay-sign-tty", &["--start", "12", &film], 120, 40);
    t.send(b"r");
    wait_for_trace(&t.trace, "say Reading dialogue", 1);
    wait_for_trace(&t.trace, "seek 6.000 absolute", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

/// Move the captions beside a film into it.
fn put_inside(dir: &Path, captions: &str, film: &str) {
    let inside = dir.join("inside.mkv");
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-copyts", "-i", film, "-i"])
        .arg(dir.join(captions))
        .args(["-map", "0", "-map", "1", "-c", "copy"])
        .arg(&inside)
        .status()
        .unwrap();
    assert!(made.success());
    std::fs::remove_file(dir.join(captions)).unwrap();
    std::fs::rename(&inside, film).unwrap();
}

#[test]
fn a_line_that_takes_long_to_find_counts_from_the_key() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, film) = captioned("replay-slow", STATION.as_bytes());
    put_inside(&dir, "talk.srt", &film);
    let path = std::env::var("PATH").unwrap();
    let real = std::env::split_paths(&path)
        .map(|p| p.join("ffmpeg"))
        .find(|p| p.is_file());
    let (bin, log) = (dir.join("bin"), dir.join("runs"));
    std::fs::create_dir(&bin).unwrap();
    let slow = format!(
        "#!/bin/sh\necho >> '{}'\nsleep 2\nexec '{}' \"$@\"\n",
        log.display(),
        real.unwrap().display()
    );
    std::fs::write(bin.join("ffmpeg"), slow).unwrap();
    std::fs::set_permissions(bin.join("ffmpeg"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{path}", bin.display());
    let film = args(&["--start", "14", &film]);
    let mut t = Term::spawn("replay-slow-tty", true, &film, Stdio::null(), &[("PATH", &path)]);
    assert!(t.playing(PATIENCE));
    // The next line comes while the track is read. Somebody asks again.
    t.send(b"r");
    std::thread::sleep(Duration::from_millis(700));
    t.send(b"r");
    t.sees("Reading dialogue");
    wait_for_trace(&t.trace, "seek ", 1);
    let trace = std::fs::read_to_string(&t.trace).unwrap();
    assert!(trace.contains("seek 8.250 absolute"), "{trace}");
    assert_eq!(std::fs::read_to_string(&log).unwrap().lines().count(), 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    // A click means something else, as another key does.
    let mut t = Term::spawn("replay-click-tty", true, &film, Stdio::null(), &[("PATH", &path)]);
    assert!(t.playing(PATIENCE));
    t.send(b"r");
    t.sees("Reading dialogue");
    t.send(b"\x1b[<0;60;10M\x1b[<0;60;10m");
    wait_for_trace(&t.trace, "cycle pause", 1);
    std::thread::sleep(Duration::from_millis(2500));
    let trace = std::fs::read_to_string(&t.trace).unwrap();
    assert!(!trace.contains("seek ") && !trace.contains("set pause no"), "{trace}");
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_delay_does_not_change_which_lines_are_known() {
    let cues = "1\n00:00:03,000 --> 00:00:04,000\nOne\n\n2\n00:00:07,000 --> 00:00:08,000\nTwo\n\n\
                3\n00:00:28,000 --> 00:00:29,000\nThree\n";
    let (dir, film) = captioned("replay-known", cues.as_bytes());
    put_inside(&dir, "talk.srt", &film);
    let options = ["--start", "4", "--set", "engine.options.sub-delay=\"8\"", &film];
    let mut t = paused("replay-known-tty", &options, 120, 40);
    // Over the second line. The first one is known from before.
    t.send(b":10.1\r");
    t.sees("0:10");
    t.send(b":8x\r ");
    t.see("the film goes on", |s| {
        (16..25).any(|at| s[37].contains(&format!("0:{at}")))
    });
    t.send(b"r");
    // mpv read where the film was, so it may have missed a line before that.
    wait_for_trace(&t.trace, "say Reading dialogue", 1);
    wait_for_trace(&t.trace, "seek 15.000 absolute", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

/// Subtitles that are pictures, as a Blu-ray has them: a white square for each
/// line.
fn picture_captions(lines: &[(f64, f64)]) -> Vec<u8> {
    let mut stream = Vec::new();
    let mut segment = |at: f64, kind: u8, body: &[u8]| {
        stream.extend(b"PG");
        stream.extend(((at * 90000.0) as u32).to_be_bytes());
        stream.extend([0; 4]);
        stream.push(kind);
        stream.extend((body.len() as u16).to_be_bytes());
        stream.extend(body);
    };
    let window = [1, 0, 0, 100, 0, 100, 0, 8, 0, 8];
    for (i, (start, end)) in lines.iter().enumerate() {
        let screen = |step: u8, state: u8, objects: &[u8]| {
            let size = [1, 64, 0, 180, 16];
            [&size[..], &[0, i as u8 * 2 + step, state, 0, 0], objects].concat()
        };
        segment(*start, 0x16, &screen(0, 0x80, &[1, 0, 0, 0, 0, 0, 100, 0, 100]));
        segment(*start, 0x17, &window);
        segment(*start, 0x14, &[0, 0, 1, 235, 128, 128, 255]);
        let rows = [0, 0x88, 1, 0, 0].repeat(8);
        let object = [&[0, 0, 0, 0xc0, 0, 0, rows.len() as u8 + 4, 0, 8, 0, 8][..], &rows].concat();
        segment(*start, 0x15, &object);
        segment(*start, 0x80, &[]);
        segment(*end, 0x16, &screen(1, 0, &[0]));
        segment(*end, 0x17, &window);
        segment(*end, 0x80, &[]);
    }
    stream
}

#[test]
fn a_line_that_is_a_picture_is_heard_again() {
    let dir = scratch("replay-pictures");
    let film = dir.join("film.mkv").to_str().unwrap().to_owned();
    std::fs::copy(clip(30), &film).unwrap();
    std::fs::write(dir.join("lines.sup"), picture_captions(&[(2.0, 4.0), (6.0, 9.0)])).unwrap();
    put_inside(&dir, "lines.sup", &film);
    let open = |name: &str, more: &[&str]| {
        let film = [more, &[&film]].concat();
        let t = Term::spawn(name, true, &args(&film), Stdio::null(), &[]);
        assert!(t.playing(PATIENCE));
        t
    };
    // Slow enough to meet the second line while it has only begun.
    let slow = ["--start", "5.9", "--set", "engine.options.speed=\"0.1\""];
    let cases = [
        ("0:06", &slow[..], "sub-seek -1 primary"),
        ("0:07", &["--start", "5.5"][..], "sub-seek 0 primary"),
    ];
    for (at, start, asked) in cases {
        let mut t = open(&format!("replay-pictures-{}", &at[2..]), start);
        t.send(b"y");
        t.sees(at);
        t.send(b"r");
        wait_for_trace(&t.trace, asked, 1);
        t.send(b"q");
        assert_eq!(t.wait_exit(PATIENCE), Some(0));
    }
    // Nothing comes before the first, and the seek after it is one of its own.
    let paused = ["--start", "1.5", "--set", "engine.options.pause=yes"];
    let mut t = open("replay-pictures-none", &paused);
    t.send(b"r");
    wait_for_trace(&t.trace, "sub-seek 0 primary", 1);
    t.send(b"h");
    wait_for_trace(&t.trace, "seek 0.000 absolute", 1);
    std::thread::sleep(Duration::from_millis(1500));
    let trace = std::fs::read_to_string(&t.trace).unwrap();
    assert!(!trace.contains("set pause no"), "{trace}");
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_caller_that_names_standard_input_does_not_get_the_keyboard() {
    let dir = scratch("keyboard");
    let (session, result) = manifest(&dir, "-", "", None);
    let mut t = Term::spawn(
        "keyboard-tty",
        true,
        &["--session", session.to_str().unwrap()],
        Stdio::null(),
        &[(SHELL_JOB, "exec \"$0\" \"$@\" < /dev/tty")],
    );
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(1));
    let ended = std::fs::read_to_string(result).unwrap();
    assert!(ended.contains("standard input is the terminal"), "{ended}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_callers_filters_are_left_out_and_the_viewer_is_told() {
    let dir = scratch("filters");
    std::fs::write(dir.join("broken.srt"), [0; 3000]).unwrap();
    let broken = dir.join("broken.srt").display().to_string();
    let captions = serde_json::json!([
        {"path": broken, "title": "First"},
        {"path": broken, "lang": "it"},
        {"path": dir.join("gone.srt")},
    ]);
    let captions = format!(r#","sub_files":{captions}"#);
    for (extra, told) in [
        ("", "Left out from the caller: af, vf"),
        (
            &*captions,
            "Tracks not opened: gone.srt, First, it. Left out from the caller: af, vf",
        ),
    ] {
        let (session, result) = manifest(&dir, &clip(30), extra, None);
        let text = std::fs::read_to_string(&session).unwrap();
        // Either filter would fail loudly if mpv ever saw it.
        let text = text.replace(
            r#""hwdec":"no""#,
            r#""hwdec":"no","vf":"vapoursynth=/x.py","af":"nonsense""#,
        );
        std::fs::write(&session, text).unwrap();
        let session = ["--session", session.to_str().unwrap()];
        let mut t = Term::spawn("filters-tty", true, &session, Stdio::null(), &[]);
        let wait = Duration::from_secs(5);
        assert!(t.wait_for(told, wait), "{}", std::fs::read_to_string(&t.trace).unwrap());
        assert!(t.playing(wait));
        t.send(b"q");
        assert_eq!(t.wait_exit(wait), Some(0));
        let ended = std::fs::read_to_string(result).unwrap();
        assert!(ended.contains(r#""reason":"quit""#), "{ended}");
        assert_eq!(ended.contains("error"), !extra.is_empty(), "{ended}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_session_that_never_starts_still_leaves_a_result() {
    let dir = scratch("early-errors");
    let film = clip(2);
    let gone = dir.join("nobody-listens");
    let broken = dir.join("broken.toml");
    std::fs::write(&broken, "[ui]\nglyfs = 1\n").unwrap();
    let broken = broken.to_str().unwrap().to_owned();
    for (name, extra, sock, config, says) in [
        ("early-option", r#","sharpen":7"#, None, None, "sharpen"),
        ("early-field", r#","surprise":1"#, None, None, "surprise"),
        ("early-events", "", Some(gone.as_path()), None, "event socket"),
        ("early-config", "", None, Some(&broken), "glyfs"),
    ] {
        let (session, result) = manifest(&scratch(name), &film, extra, sock);
        let mut args = vec!["--session", session.to_str().unwrap()];
        args.extend(config.into_iter().flat_map(|c| ["--config", c.as_str()]));
        let mut t = Term::spawn(&format!("{name}-tty"), true, &args, Stdio::null(), &[]);
        assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(1), "{name}");
        assert_eq!(t.output(), "", "{name}: the screen was touched");
        let ended = std::fs::read_to_string(&result).unwrap_or_else(|e| panic!("{name}: no result, {e}"));
        assert!(
            ended.contains(r#""reason":"error""#) && ended.contains(says),
            "{name}: {ended}"
        );
    }
}

#[test]
fn plays_hls_from_a_local_server() {
    let dir = scratch("hls-fixture");
    let ok = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=25:duration=12",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=12",
        ])
        .args([
            "-c:v",
            "mpeg2video",
            "-g",
            "25",
            "-c:a",
            "mp2",
            "-f",
            "hls",
            "-hls_time",
            "2",
            "-hls_playlist_type",
            "vod",
        ])
        .arg(dir.join("index.m3u8"))
        .status();
    if !ok.is_ok_and(|s| s.success()) {
        eprintln!("ffmpeg cannot write HLS here; skipping");
        return;
    }
    let (base, hits) = serve(dir.clone());
    let url = format!("{base}/index.m3u8");
    let mut t = Term::spawn("hls", true, &args(&[&url]), Stdio::null(), &[]);
    assert!(t.playing(Duration::from_secs(10)), "no frame from HLS");
    t.send(b"l");
    std::thread::sleep(Duration::from_millis(800));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    assert!(
        hits.load(std::sync::atomic::Ordering::SeqCst) >= 2,
        "playlist and a segment were fetched"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn counted_motions_repeat_history_and_custom_keys() {
    let dir = scratch("motions-trace");
    let trace = dir.join("trace.txt");
    let media = clip(30);
    let mut t = Term::spawn(
        "motions",
        true,
        &args(&["--set", "keys.playback.7='mute'", &media]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    assert!(t.playing(Duration::from_secs(10)));
    t.send(b" ");
    std::thread::sleep(Duration::from_millis(300));
    t.send(b"gg2l50%3h7G101%");
    assert!(t.wait_for("percentage from 0 to 100", Duration::from_secs(5)));
    t.send(b":20%\r:bogus\r@:");
    std::thread::sleep(Duration::from_millis(300));
    t.send(b":+2\r");
    std::thread::sleep(Duration::from_millis(300));
    t.send(b"@:");
    std::thread::sleep(Duration::from_millis(300));
    t.send(b":20\x12\rq");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    let log = std::fs::read_to_string(&trace).unwrap();
    let seeks: Vec<_> = log.lines().filter_map(|line| line.strip_prefix("seek ")).collect();
    assert_eq!(
        seeks,
        [
            "0.000 absolute",
            "10.000 absolute",
            "15.000 absolute",
            "0.000 absolute",
            "29.500 absolute",
            "6.000 absolute",
            "6.000 absolute",
            "8.000 absolute",
            "10.000 absolute",
            "6.000 absolute"
        ],
        "{log}"
    );
    assert!(log.lines().any(|line| line == "cycle mute"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn report_checks_the_terminal_without_echoing_broken_config() {
    let dir = scratch("private-sentinel");
    std::fs::create_dir(dir.join("kinetty")).unwrap();
    std::fs::write(dir.join("kinetty/config.toml"), "private-sentinel = [").unwrap();
    let mut t = Term::spawn(
        "report",
        true,
        &["--report"],
        Stdio::null(),
        &[("XDG_CONFIG_HOME", dir.to_str().unwrap())],
    );
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(1));
    let report = t.stdout();
    assert!(report.contains("config: invalid"), "{report}");
    assert!(report.contains("1200x800 px") && report.contains("Direct"), "{report}");
    assert!(!report.contains("private-sentinel"));
    assert!(t.stderr().is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn standalone_directory_playlist_can_be_edited_and_navigated() {
    let dir = scratch("queue");
    let trace = dir.join("trace.txt");
    let media = dir.join("media");
    std::fs::create_dir(&media).unwrap();
    for (name, seconds) in [("alpha.mkv", 30), ("bravo.mkv", 10), ("charlie.mkv", 6)] {
        std::os::unix::fs::symlink(clip(seconds), media.join(name)).unwrap();
    }
    let mut t = Term::spawn(
        "playlist",
        true,
        &args(&[media.to_str().unwrap()]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait), "{}", t.output());
    t.send(b" :ls\r");
    assert!(t.wait_for("charlie.mkv", wait), "{}", t.output());
    t.send(b"d");
    assert!(t.wait_for("Keep the playing item", wait), "{}", t.output());
    // Move bravo below charlie, remove it and play the new second entry.
    t.send(b"jJdh:b 3\r");
    wait_for_trace(&trace, "say no such playlist item", 1);
    t.send(b":b 2\r");
    wait_for_trace(&trace, "file loaded", 2);
    t.send(b"50%");
    std::thread::sleep(Duration::from_millis(300));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    let log = std::fs::read_to_string(trace).unwrap();
    assert!(log.lines().any(|line| line == "seek 3.000 absolute"), "{log}");
    assert_eq!(std::fs::read_dir(media).unwrap().count(), 3);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn resizing_a_paused_picture_preserves_graphics_until_replacement() {
    let source = clip(30);
    let mut t = Term::spawn("resize", true, &args(&[&source]), Stdio::null(), &[]);
    let wait = Duration::from_secs(5);
    assert!(t.wait_for("s=1200,v=675,", wait));
    t.send(b" ");
    t.sees("PAUSE");
    let before = t.out.lock().unwrap().len();
    for (cols, rows, width, height) in [
        (110, 66, 1100, 619),
        (204, 66, 2040, 1148),
        // Some terminals report no pixels while the window changes.
        (90, 30, 0, 0),
        (80, 24, 800, 450),
    ] {
        let ws = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: width,
            ws_ypixel: if width == 0 { 0 } else { rows * 20 },
        };
        // SAFETY: the slave is open and ws points to a complete winsize.
        assert_eq!(unsafe { libc::ioctl(t.slave.as_raw_fd(), libc::TIOCSWINSZ, &ws) }, 0);
        if width == 0 {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        assert!(
            t.wait_for(&format!("s={width},v={height},"), wait),
            "missing {width}x{height}"
        );
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    let trace = t.out.lock().unwrap();
    let resized = String::from_utf8_lossy(&trace[before..]);
    // Only the alternate screen teardown may erase all graphics.
    assert_eq!(resized.matches("\x1b[2J").count(), 1);
    assert!(resized.contains("\x1b[2K"));
    assert_eq!(
        resized.matches("\x1b[?2026h").count(),
        resized.matches("\x1b[?2026l").count()
    );
}

#[test]
fn blocked_output_still_restores_termios_on_quit() {
    let mut t = Term::spawn_with_output(
        "blocked",
        true,
        &args(&[SOURCE]),
        Stdio::null(),
        Stdio::piped(),
        true,
        &[],
    );
    let before = termios(&t.slave);
    assert!(t.playing(Duration::from_secs(10)));
    // SAFETY: apply output flow control only to our live PTY slave.
    assert_eq!(unsafe { libc::tcflow(t.slave.as_raw_fd(), libc::TCOOFF) }, 0);
    std::thread::sleep(Duration::from_millis(250));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    assert_eq!(termios(&t.slave), before);
}

#[test]
fn paused_prompt_draws_the_last_key_without_another_event() {
    let mut t = Term::spawn("prompt-latency", true, &args(&[SOURCE]), Stdio::null(), &[]);
    assert!(t.playing(Duration::from_secs(10)));
    t.send(b" /");
    t.sees("/█");
    // A key right behind another falls between two draws. Without its own
    // wake-up it waits for the 250 ms idle tick, every time. A busy machine
    // can delay a pair, so most of them count.
    let pairs = [("Ω", "Ж"), ("ß", "λ"), ("Ю", "Ψ"), ("Д", "Σ"), ("Ф", "Θ")];
    let prompt = pairs.iter().filter(|(first, second)| {
        std::thread::sleep(Duration::from_millis(300));
        t.send(first.as_bytes());
        std::thread::sleep(Duration::from_millis(8));
        t.send(second.as_bytes());
        t.wait_for(second, Duration::from_millis(200))
    });
    assert!(prompt.count() >= 3);
    t.send(b"\x1b");
    std::thread::sleep(Duration::from_millis(300));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
}

#[test]
fn standalone_restores_queue_marks_and_clock() {
    let dir = scratch("remember");
    let state = dir.join("state");
    let trace = dir.join("trace");
    let env = [
        ("XDG_STATE_HOME", state.to_str().unwrap()),
        ("KINETTY_TRACE", trace.to_str().unwrap()),
    ];
    let wait = Duration::from_secs(5);
    let first = clip(30);
    let second = clip(10);
    let third = clip(6);
    let mut t = Term::spawn("save", true, &args(&[&first, &second, &third]), Stdio::null(), &env);
    assert!(t.playing(wait));
    t.send(b" :ls\r");
    assert!(t.wait_for("fixture-6s", wait));
    t.send(b"jJdh:b 2\r");
    wait_for_trace(&trace, "file loaded", 2);
    t.send(b"50%Ma");
    wait_for_trace(&trace, "say Mark a", 1);
    std::thread::sleep(Duration::from_millis(400));
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    let output = std::process::Command::new(BIN)
        .args(["--list-marks", &third])
        .env("XDG_STATE_HOME", &state)
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
        serde_json::json!({"contract":1,"marks":{"a":3.0}})
    );
    let mut r = Term::spawn("restore", true, &args(&["--resume"]), Stdio::null(), &env);
    assert!(r.playing(wait), "{}", r.output());
    assert!(r.wait_for("fixture-6s", wait), "{}", r.output());
    r.send(b" Mb");
    wait_for_trace(&trace, "say Mark b · 0:03", 1);
    r.send(b":ls\r");
    assert!(r.wait_for("fixture-30s", wait));
    assert!(!r.output().contains("fixture-10s"));
    r.send(b"hgg'a");
    r.send(b"Mc");
    wait_for_trace(&trace, "say Mark c · 0:03", 1);
    let log = std::fs::read_to_string(&trace).unwrap();
    // The file opens at the saved position; the jumps are the viewer's own.
    assert!(!log.contains("absolute+exact"), "{log}");
    assert_eq!(log.lines().filter(|l| *l == "seek 3.000 absolute").count(), 2);
    assert!(!log.contains("No mark"));
    r.send(b"q");
    assert_eq!(r.wait_exit(wait), Some(0));
    assert!(std::fs::read_to_string(&trace).unwrap().contains("resume at 3."));
    let queue = state.join("kinetty/queue.json");
    let saved = std::fs::read(&queue).unwrap();
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(std::fs::metadata(&queue).unwrap().permissions().mode() & 0o777, 0o600);
    let mut private = Term::spawn("private", true, &args(&["--no-history", &third]), Stdio::null(), &env);
    assert!(private.playing(wait));
    private.send(b"'a");
    assert!(private.wait_for("No mark", wait));
    private.send(b"q");
    assert_eq!(private.wait_exit(wait), Some(0));
    assert_eq!(std::fs::read(&queue).unwrap(), saved);
    let mut fresh = Term::spawn("fresh", true, &args(&["--start", "0", &third]), Stdio::null(), &env);
    assert!(fresh.playing(wait));
    fresh.send(b"q");
    assert_eq!(fresh.wait_exit(wait), Some(0));
    let log = std::fs::read_to_string(&trace).unwrap();
    assert_eq!(log.matches("resume at ").count(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn jumps_follow_commands_and_percentage_keys() {
    let dir = scratch("jumps");
    let trace = dir.join("trace");
    let mut t = Term::spawn(
        "jump-keys",
        true,
        &args(&[&clip(30)]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    assert!(t.playing(Duration::from_secs(5)));
    t.send(b" 20%:15\r");
    wait_for_trace(&trace, "seek 15.000", 1);
    t.send(b"\x1bh");
    wait_for_trace(&trace, "seek 6.000", 2);
    t.send(b"\x1bl");
    wait_for_trace(&trace, "seek 15.000", 2);
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn quick_steps_add_up_before_mpv_confirms_them() {
    let dir = scratch("steps");
    for name in ["one.srt", "two.srt", "three.srt"] {
        std::fs::write(dir.join(name), "1\n00:00:00,000 --> 00:00:05,000\nHello\n").unwrap();
    }
    let list = |name| dir.join(name).to_str().unwrap().to_owned();
    let subs = format!(
        "engine.options.sub-files={}:{}:{}",
        list("one.srt"),
        list("two.srt"),
        list("three.srt")
    );
    let mut t = Term::spawn(
        "steps-tty",
        true,
        &args(&["--set", &subs, &clip(30)]),
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    t.send(b" ");
    wait_for_trace(&t.trace, "cycle pause", 1);
    for (keys, last) in [
        (b"kkkjk".as_slice(), "set volume 115"),
        (b"}}}{", "set speed 1.2"),
        (b":volume +5\r:volume +5\r", "set volume 125"),
        (b":speed +0.5\r:speed +0.5\r", "set speed 2.2"),
        (b":sub 1\rss", "set sid 3"),
        (b"s", "set sid no"),
    ] {
        t.send(keys);
        wait_for_trace(&t.trace, last, 1);
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn reload_changes_what_is_playing_and_keeps_the_rest() {
    let dir = scratch("reload");
    let config = dir.join("config.toml");
    std::fs::write(&config, "[playback]\nvolume = 80\n").unwrap();
    let file = config.to_str().unwrap().to_owned();
    let mut t = Term::spawn(
        "reload-tty",
        true,
        &args(&["--config", &file, &clip(30)]),
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    t.send(b" ");
    wait_for_trace(&t.trace, "cycle pause", 1);
    t.send(b"k");
    wait_for_trace(&t.trace, "set volume 85", 1);
    let reload = |t: &mut Term, text: &str, count: usize| {
        if !text.is_empty() {
            std::fs::write(&config, text).unwrap();
        }
        t.send(b":reload\r");
        wait_for_trace(&t.trace, "say Settings reloaded", count);
        std::fs::read_to_string(&t.trace).unwrap()
    };
    let changed = "[playback]\nvolume = 80\nsub_lang = 'jpn'\n[ui]\nfull_terminal = true\n\
        [subtitles]\nscale = 1.5\nfont = 'Serif'\nposition = 40\nkeep_ass_style = false\n";
    let log = reload(&mut t, changed, 1);
    for line in [
        "set panscan 1",
        "set sub-scale 1.5",
        "set sub-font Serif",
        "set sub-pos 40",
        "set sub-ass-override force",
        "set slang jpn",
    ] {
        assert!(log.lines().any(|l| l == line), "missing {line}\n{log}");
    }
    // The file asks for the same volume as before, so the viewer's stays.
    assert!(!log.contains("set volume 80"), "{log}");
    // The settings panel saves its change in place, and reloading the
    // file as it stands keeps it.
    t.send(b"o");
    t.sees("Subtitles");
    t.send(b"l");
    wait_for_trace(&t.trace, "set sub-scale 1.6", 1);
    t.send(b"\x1b");
    t.see("the panel closed", |s| !s.iter().any(|r| r.contains("Subtitles")));
    becomes(&config, &changed.replace("scale = 1.5", "scale = 1.6"));
    let log = reload(&mut t, "", 2);
    assert_eq!(log.matches("set sub-scale").count(), 2, "{log}");
    let log = reload(&mut t, "[playback]\nvolume = 60\n", 3);
    let back = log.rsplit_once("set slang jpn").unwrap().1;
    for line in [
        "set panscan 0",
        "set sub-scale 1",
        "set sub-font sans-serif",
        "set sub-ass-override no",
        "set volume 60",
    ] {
        assert!(back.lines().any(|l| l.starts_with(line)), "missing {line}\n{back}");
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_review_example_runs_with_an_ordinary_umask() {
    let dir = scratch("review");
    std::fs::create_dir_all(dir.join("kinetty")).unwrap();
    std::fs::write(
        dir.join("kinetty/config.toml"),
        "[engine.options]\nao = 'null'\nhwdec = 'no'\n",
    )
    .unwrap();
    let script = r#"umask 022; PATH="${0%/*}:$PATH" python3 examples/review.py "$1""#;
    let env = [(SHELL_JOB, script), ("XDG_CONFIG_HOME", dir.to_str().unwrap())];
    let mut t = Term::spawn("review-tty", true, &[&clip(30)], Stdio::null(), &env);
    let wait = Duration::from_secs(5);
    assert!(t.playing(Duration::from_secs(10)), "{}", t.output());
    t.send(b" 50%Ma");
    wait_for_trace(&t.trace, "say Mark a", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert_eq!(t.stdout(), "{\"a\": 15.0}\n");
    std::fs::remove_dir_all(dir).unwrap();
}

fn paused(name: &str, extra: &[&str], cols: u16, rows: u16) -> Term {
    let mut t = Term::spawn(name, true, &args(extra), Stdio::null(), &[]);
    assert!(t.playing(Duration::from_secs(5)));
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

/// The rows of the controls: over the timeline, the timeline and under it.
fn controls(screen: &[String]) -> Option<[&str; 3]> {
    let row = screen.iter().position(|r| r.contains('╋'))?;
    Some([&screen[row - 1], &screen[row], &screen[row + 1]])
}

#[test]
fn the_play_head_carries_the_state_the_time_and_the_chapter() {
    for no_color in [false, true] {
        let env = [("NO_COLOR", "1")];
        let (film, env) = (clip(30), if no_color { &env[..] } else { &[] });
        let mut t = Term::spawn(&format!("head-{no_color}"), true, &args(&[&film]), Stdio::null(), env);
        assert!(t.playing(Duration::from_secs(5)));
        t.send(b" :15\r");
        // The words begin where the cross is, and a gap stands where the second
        // chapter begins.
        t.see("the head in the middle", |s| {
            controls(s).is_some_and(|[over, line, under]| {
                let at = |row: &str, word: &str| row.find(word).map(|i| row[..i].chars().count());
                let head = at(line, "╋");
                at(over, "PAUSE  0:15") == head && at(under, "Part A") == head && line.contains("━ ━")
            })
        });
        // Where the space after it ends, they end there.
        t.send(b":29\r");
        t.see("the head at the end", |s| {
            controls(s).is_some_and(|[over, line, under]| {
                let end = |row: &str, word: &str| row.find(word).map(|i| row[..i + word.len()].chars().count());
                let head = end(line, "╋");
                end(over, "PAUSE  0:29") == head && end(under, "Part A") == head
            })
        });
        // A mark keeps its letter.
        t.send(b":20\rMm:15\r");
        t.see("the mark", |s| {
            controls(s).is_some_and(|[_, line, _]| line.contains("─m─"))
        });
        // A precise seek says which part of the film it shows.
        t.send(b"pkkkk");
        t.see("the ends", |s| {
            controls(s).is_some_and(|[over, _, under]| {
                under.contains("zoom 16×")
                    && under.contains("Enter seek")
                    && over.contains("0:14")
                    && over.contains("0:15")
            })
        });
        t.send(b"\x1b");
        t.sees("PAUSE");
        t.send(b"q");
        assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    }
}

/// Where the middle of the swell on the timeline is: its row and its column,
/// both from 1. None when it was taken away since.
fn swell(t: &Term) -> Option<(u32, u32)> {
    let out = t.output();
    let at = out.rfind(",i=7,p=1,")?;
    if out[at..].contains("a=d,d=I,i=7,") {
        return None;
    }
    let from = out[..at].rfind("\x1b7\x1b[")?;
    let (place, picture) = out[from + 4..at].split_once('H')?;
    let (row, column) = place.split_once(';')?;
    let width = picture.split_once(",s=")?.1.split(',').next()?;
    let cells = width.parse::<u32>().ok()? / 10;
    Some((row.parse().ok()?, column.parse::<u32>().ok()? + cells / 2))
}

#[test]
fn a_wave_follows_the_pointer_and_sinks_when_it_leaves() {
    let film = clip(30);
    let mut t = paused("wave", &["--set", "ui.hide_after=60", &film], 120, 40);
    assert_eq!(swell(&t), None);
    let line = t.screen()[38].clone();
    for col in [60, 90] {
        t.send(format!("\x1b[<35;{col};39M").as_bytes());
        t.see("a swell at the pointer", |_| {
            swell(&t).is_some_and(|(row, column)| row == 39 && column.abs_diff(col) <= 1)
        });
        // The line under it stays what it is, and so does the time over it.
        assert_eq!(t.screen()[38], line);
        assert!(t.screen()[37].contains("PAUSE  0:0"), "{}", t.screen()[37]);
        t.send(format!("\x1b[<35;{col};38M").as_bytes());
    }
    // On the picture it is not.
    t.send(b"\x1b[<35;60;20M");
    t.see("a line again", |_| swell(&t).is_none());
    // A precise seek has one too.
    t.send(b"p");
    t.see("the swell of a precise seek", |_| swell(&t).is_some());
    t.send(b"\x1b");
    t.see("a line after it", |_| swell(&t).is_none());
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));

    // Without colours a mark on the line is enough.
    let mut t = Term::spawn("no-wave", true, &args(&[&film]), Stdio::null(), &[("NO_COLOR", "1")]);
    assert!(t.playing(PATIENCE));
    t.send(b" \x1b[<35;60;39M");
    t.sees(" 0:14 ");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(swell(&t), None);
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
}

#[test]
fn a_precise_seek_shows_the_picture_it_looks_at() {
    let (dir, film) = captioned("precise", STATION.as_bytes());
    let mut t = paused("precise-tty", &["--set", "ui.hide_after=60", &film], 160, 45);
    let from = t.output().len();
    t.send(b"p");
    wait_for_trace(&t.trace, "thumbnail ", 1);
    let preview = |t: &Term| t.output()[from..].contains("i=3,");
    let start = Instant::now();
    while !preview(&t) {
        assert!(start.elapsed() < PATIENCE, "no picture\n{}", t.screen().join("\n"));
        std::thread::sleep(Duration::from_millis(20));
    }
    let raised = |t: &Term| {
        let log = std::fs::read_to_string(&t.trace).unwrap();
        last_set(&log, "sub-pos").and_then(|v| v.parse::<u32>().ok())
    };
    let stand = |t: &Term, done: fn(u32) -> bool| {
        let start = Instant::now();
        while !raised(t).is_some_and(done) {
            assert!(start.elapsed() < PATIENCE, "the captions stand at {:?}", raised(t));
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    // The second time nothing but the key draws, so they move with the preview or
    // not at all.
    for again in [true, false] {
        stand(&t, |at| at < 80);
        t.send(b"\x1b");
        t.sees("PAUSE");
        stand(&t, |at| at > 90);
        if again {
            t.send(b"p");
        }
    }
    t.resize(30, 20);
    t.send(b"pkkkk");
    t.sees("16×");
    t.send(b"\x1b");
    t.sees("PAUSE");
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

/// The key that skips an opening shows for a while where one begins, on the
/// controls and never by itself.
#[test]
fn the_key_to_skip_comes_with_the_status_line() {
    let film = clip(30);
    let row = |t: &Term| t.screen()[39].clone();
    let options = ["--start", "5", "--set", "ui.hide_after=1", &film];
    let mut t = Term::spawn("skip-line", true, &args(&options), Stdio::null(), &[]);
    assert!(t.playing(PATIENCE));
    t.see("nothing", |s| s[39].is_empty());
    t.send(b":0\r");
    t.see("the offer", |s| {
        s[39].contains("Tab skip opening") && s[37].contains("0:0")
    });
    t.see("nothing again", |s| s[39].is_empty());
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    // Without room for all its words the offer is shorter, and the others stay.
    let mut t = paused("skip-narrow", &[&film], 20, 12);
    t.send(b":0\rm");
    t.see("the sound", |s| {
        let has = |text: &str| s.concat().contains(text);
        has("Tab skip") && has("muted") && !has("opening")
    });
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    // Where the controls never show, a message has the same words.
    let options = ["--start", "5", "--set", "ui.controls=hidden", &film];
    let mut t = Term::spawn("skip-words", true, &args(&options), Stdio::null(), &[]);
    assert!(t.playing(PATIENCE));
    t.send(b":0\r");
    t.see("the offer", |s| s[39].trim() == "Tab skip opening");
    t.see("nothing again", |s| s[39].is_empty());
    assert_eq!(row(&t), "");
    // It waits for the message there is.
    t.send(b":15\r ");
    wait_for_trace(&t.trace, "cycle pause", 1);
    t.send(b":0\r:frobnicate\r");
    t.sees("frobnicate");
    std::thread::sleep(Duration::from_millis(700));
    assert!(row(&t).contains("frobnicate"), "{}", row(&t));
    t.sees("Tab skip opening");
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
}

#[test]
fn every_setting_changes_both_ways() {
    let mut t = paused("both-ways", &[&clip(30)], 120, 40);
    t.send(b"o");
    let value = |t: &Term, name: &str, want: &str| {
        t.see(want, |s| s.iter().any(|r| r.contains(name) && r.contains(want)));
    };
    t.sees("Show controls");
    for _ in 0..30 {
        if t.screen().iter().any(|r| r.contains("┣   Show controls")) {
            break;
        }
        t.send(b"j");
        std::thread::sleep(Duration::from_millis(60));
    }
    value(&t, "Show controls", "< on key or mouse >");
    t.send(b"h");
    value(&t, "Show controls", "< hidden >");
    t.send(b"ll");
    value(&t, "Show controls", "< always >");
    t.send(b"kh");
    value(&t, "Drawing characters", "< ascii >");
    t.send(b"\x1b");
    t.see("the panel closed", |s| !s.iter().any(|r| r.contains("Show controls")));
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
}

#[test]
fn the_status_line_keeps_the_title_as_long_as_it_can() {
    let dir = scratch("title");
    let film = dir.join("the-long-way-home.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    let mut t = paused("title-tty", &[film.to_str().unwrap()], 100, 30);
    t.send(b":0\r");
    let has = |s: &[String], words: &[&str]| words.iter().all(|w| s.last().unwrap().contains(w));
    t.see("all of it", |s| {
        has(s, &["Tab skip opening"]) && s[0].contains("the-long-way-home.mkv")
    });
    // A low window has one row for both. The words of the offer go before a
    // letter of the title does.
    t.resize(36, 9);
    t.see("a short offer", |s| {
        has(s, &["the-long-way-home.mkv", "Tab skip"]) && !has(s, &["opening"])
    });
    t.send(b"s");
    t.see("the message", |s| {
        has(s, &["No subtitles"]) && !has(s, &["the-long-way-home"])
    });
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));

    // Of a failure the reason goes first; the playlist has it.
    let notes = dir.join("notes.mp4");
    std::fs::write(&notes, "not a film").unwrap();
    let names = [notes.to_str().unwrap(), film.to_str().unwrap()];
    let quick = ["--set", "ui.controls=always"];
    let mut t = Term::spawn(
        "title-failed",
        true,
        &args(&[&quick[..], &names].concat()),
        Stdio::null(),
        &[],
    );
    t.sees("notes.mp4 did not play: unrecognized file format");
    t.resize(70, 12);
    t.see("both", |s| {
        has(s, &["notes.mp4 did not play: unrecognized file format"]) && s[0].contains("the-long-way-home")
    });
    t.resize(40, 12);
    t.see("less of it", |s| {
        has(s, &["notes.mp4 did not play"]) && !has(s, &["play:"])
    });
    // What a panel shows is not taken for its cause.
    t.send(b"e");
    let list = t.see("the list", |s| s.iter().any(|r| r.contains("did not play: ")));
    assert!(!has(&list, &["notes.mp4"]), "{}", list.join("\n"));
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn small_captions_leave_less_room_below_themselves() {
    let options = ["--set", "subtitles.scale=0.5", &clip(30)];
    let mut t = paused("half-captions", &options, 100, 30);
    wait_for_trace(&t.trace, "set sub-pos 91", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
}

#[test]
fn names_in_any_script_fit_the_timeline() {
    let dir = scratch("scripts");
    let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
    let names = ["لا".repeat(12), "👍🏽".repeat(3), family.repeat(3), String::new()];
    for (i, name) in names.iter().enumerate() {
        let (film, about) = (dir.join(format!("{i}.mkv")), dir.join(format!("{i}.txt")));
        let part = |start: u32, end: u32, name: &str| {
            format!("[CHAPTER]\nTIMEBASE=1/1\nSTART={start}\nEND={end}\ntitle={name}\n")
        };
        let parts = [part(0, 5, name), part(5, 27, "One"), part(27, 30, name)].concat();
        std::fs::write(&about, format!(";FFMETADATA1\n{parts}")).unwrap();
        let mut ffmpeg = Command::new("ffmpeg");
        ffmpeg.args(["-v", "error", "-i", &clip(30), "-i"]).arg(&about);
        ffmpeg.args(["-map_chapters", "1", "-c", "copy"]).arg(&film);
        assert!(ffmpeg.status().unwrap().success());
        for no_color in ["", "1"] {
            let env = [("NO_COLOR", no_color)];
            // Under the play head, whatever the name before it is made of.
            let film = args(&[film.to_str().unwrap()]);
            let mut t = Term::spawn(&format!("scripts-{i}-{no_color}"), true, &film, Stdio::null(), &env);
            assert!(t.playing(PATIENCE), "{}", t.stderr());
            t.send(b" ");
            for cols in [60, 100, 101] {
                t.resize(cols, 30);
                for (at, name) in [("0:15", "One"), ("0:28", name.as_str())] {
                    t.send(format!(":{at}\r").as_bytes());
                    t.see("the play head", |s| {
                        let row = s.iter().position(|r| r.contains('╋'));
                        // The replay keeps one character of each cell.
                        let first: String = name.chars().take(1).collect();
                        row.is_some_and(|i| s[i - 1].contains(&format!("PAUSE  {at}")) && s[i + 1].contains(&first))
                    });
                }
            }
            t.send(b"q");
            assert_eq!(t.wait_exit(PATIENCE), Some(0), "{}", t.stderr());
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_title_in_a_list_keeps_its_secrets() {
    let dir = scratch("list-title");
    let list = dir.join("list.m3u");
    let secret = "http://u:hidden@h.io/film?key=hidden";
    let body = format!(
        "{}\n#EXTINF:-1,{secret}\n{}\n#EXTINF:-1,{secret}\n{secret}\n",
        clip(6),
        clip(30)
    );
    std::fs::write(&list, format!("#EXTM3U\n{body}")).unwrap();
    let mut t = paused("list-title-tty", &[list.to_str().unwrap()], 120, 40);
    t.send(b"e");
    let screen = t.see("the list", |s| s.iter().filter(|r| r.contains("h.io")).count() > 1);
    assert!(!screen.concat().contains("hidden"), "{}", screen.join("\n"));
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn captions_stay_readable_in_a_small_window() {
    // 38 units high in a picture of 720: 17 pixels here, and a cell has 20.
    let mut t = paused("small-captions", &[&clip(30)], 57, 16);
    wait_for_trace(&t.trace, "set sub-scale 1.48", 1);
    // Above the three rows of the controls, less what they leave free themselves.
    wait_for_trace(&t.trace, "set sub-pos 85", 1);
    // Three times is the most, for the picture above a panel. What the settings
    // say counts from there, both ways.
    t.send(b"o");
    wait_for_trace(&t.trace, "set sub-scale 3", 1);
    t.send(b"l");
    wait_for_trace(&t.trace, "set sub-scale 3.3", 1);
    t.send(b"hhhhhh");
    t.send(b"\x1b");
    wait_for_trace(&t.trace, "set sub-scale 0.74", 1);
    // In a large window that space is enough, and they stay where they were.
    t.resize(200, 60);
    wait_for_trace(&t.trace, "set sub-scale 0.5", 1);
    wait_for_trace(&t.trace, "set sub-pos 100", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));

    // A size given to mpv stays until somebody changes it here.
    let given = ["--set", "engine.options.sub-scale=\"2\"", &clip(30)];
    let mut t = paused("given-captions", &given, 57, 16);
    t.send(b"o");
    t.sees("Size");
    let trace = t.trace.clone();
    let set = || {
        std::fs::read_to_string(&trace)
            .unwrap()
            .matches("set sub-scale")
            .count()
    };
    assert_eq!(set(), 0);
    t.send(b"l");
    wait_for_trace(&t.trace, "set sub-scale 1.1", 1);
    assert_eq!(set(), 1);
    t.send(b"\x1b");
    t.see("the panel closed", |s| !s.iter().any(|r| r.contains("Size")));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
}

#[test]
fn the_wheel_reaches_both_ends_of_a_panel() {
    let mut t = paused("wheel", &[&clip(30)], 40, 12);
    t.send(b"o");
    let top = t.sees("Subtitles");
    let row = top.iter().position(|r| r.contains("Size")).unwrap() + 1;
    let wheel = |code: u8| format!("\x1b[<{code};20;{row}M");
    // One notch at a time, as a hand turns it.
    for _ in 0..30 {
        t.send(wheel(65).as_bytes());
        std::thread::sleep(Duration::from_millis(15));
    }
    t.sees("Fill the terminal");
    // The focus came along, so the keyboard goes on from what is visible.
    t.send(b"j");
    std::thread::sleep(Duration::from_millis(100));
    t.sees("Fill the terminal");
    t.send(wheel(64).repeat(30).as_bytes());
    let back = t.see("the first heading", |s| s.iter().any(|r| r.contains("Subtitles")));
    assert!(
        back.iter().any(|r| r.contains("› Size") || r.contains("Size")),
        "{back:?}"
    );
    t.send(b"\x1b[<0;20;1Mq");
    let _ = t.wait_exit(Duration::from_secs(1));
}

#[test]
fn narrow_terminals_keep_the_time_and_a_usable_panel() {
    let mut t = paused("narrow", &["--set", "ui.controls=always", &clip(30)], 18, 7);
    let shown = t.see("the time", |s| s.iter().any(|r| r.contains(" 0:0")));
    assert!(shown.iter().all(|r| r.chars().count() <= 18));
    t.send(b"o");
    t.sees("Size");
    t.send(b"jj");
    t.sees("Delay");
    t.resize(14, 5);
    t.sees("Too small");
    t.resize(120, 40);
    t.sees("Style from the file");
    t.send(b"\x1b");
    std::thread::sleep(Duration::from_millis(100));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
}

#[test]
fn times_reach_the_last_frame_and_forward_never_goes_back() {
    let mut t = paused("last-frame", &[&clip(10)], 120, 40);
    t.send(b":9.9\r");
    wait_for_trace(&t.trace, "seek 9.900 absolute", 1);
    t.send(b"l");
    std::thread::sleep(Duration::from_millis(150));
    t.send(b"Ma");
    wait_for_trace(&t.trace, "say Mark a", 1);
    let log = std::fs::read_to_string(&t.trace).unwrap();
    assert!(!log.contains("seek 9.5"), "{log}");
    t.send(b":99\r");
    wait_for_trace(&t.trace, "seek 9.96", 1);
    // Jumping to the end leaves room to see it.
    t.send(b"G");
    wait_for_trace(&t.trace, "seek 9.500 absolute", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
}

#[test]
fn a_drag_lands_where_the_button_is_released() {
    let mut t = paused("release", &[&clip(30)], 42, 12);
    t.see("the timeline", |s| s[10].starts_with("  ╋"));
    // Column 32 of 42, 1-based, is cell 29 of 37.
    t.send(b"\x1b[<0;12;11M\x1b[<32;22;11M\x1b[<0;32;11m");
    wait_for_trace(&t.trace, "seek 23.514 absolute", 1);
    // A release beside the row keeps following the column.
    t.send(b"\x1b[<0;12;11M\x1b[<32;22;11M\x1b[<0;12;4m");
    wait_for_trace(&t.trace, "seek 7.297 absolute", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
}

#[test]
fn ascii_mode_draws_no_other_interface_characters() {
    let mut t = paused("ascii", &["--set", "ui.glyphs=ascii", &clip(30)], 100, 40);
    let mut plain = |keys: &[u8], text: &str| {
        t.send(keys);
        let screen = t.sees(text);
        let odd: String = screen.concat().chars().filter(|c| !c.is_ascii()).collect();
        assert!(odd.is_empty(), "{odd:?} after {text}\n{}", screen.join("\n").trim_end());
    };
    plain(b"?", "Keys and commands");
    plain(b"lh", "0:0");
    plain(b"o", "Speed");
    plain(b"\x1b[<0;2;2M", "0:0");
    plain(b"Ma", "Mark a");
    plain(b"M", "Set mark");
    plain(b"bv", "Loop start");
    plain(b":speed 2\r", "2.00x");
    plain(b"p", "Enter seek");
    t.send(b"\x1b");
    std::thread::sleep(Duration::from_millis(100));
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
}

#[test]
fn captions_a_caller_supplies_are_listed_once() {
    let dir = scratch("once");
    let media = dir.join("film.mkv");
    std::fs::copy(clip(6), &media).unwrap();
    let cue = "1\n00:00:00,000 --> 00:00:05,000\nHello\n";
    std::fs::write(dir.join("film.en.srt"), cue).unwrap();
    std::fs::write(dir.join("Primary (EN).srt"), cue).unwrap();
    let subs = format!(
        r#","sub_files":[{{"path":"{}","lang":"eng","title":"Primary"}}]"#,
        dir.join("Primary (EN).srt").display()
    );
    let (path, _) = manifest(&dir, media.to_str().unwrap(), &subs, None);
    let session = ["--session", path.to_str().unwrap()];
    let mut t = Term::spawn("once-tty", true, &session, Stdio::null(), &[]);
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    t.send(b" t");
    let screen = t.sees("Primary (EN).srt");
    assert_eq!(screen.iter().filter(|r| r.ends_with(".srt")).count(), 1, "{screen:?}");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    // Without a caller's list, captions beside the file still load.
    let mut t = Term::spawn("alone-tty", true, &args(&[media.to_str().unwrap()]), Stdio::null(), &[]);
    assert!(t.playing(wait));
    t.send(b" t");
    t.sees("* en ");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_shell_keeps_its_screen_until_there_is_a_picture() {
    let wait = Duration::from_secs(5);
    let start = Instant::now();
    let mut t = Term::spawn("first-picture", true, &args(&["-"]), Stdio::piped(), &[]);
    // The film comes late, though before the player loses patience.
    std::thread::sleep(Duration::from_millis(350));
    let early = t.output();
    if start.elapsed() < Duration::from_millis(450) {
        assert!(!early.contains(TAKEN) && !early.contains("a=T"), "{early:?}");
    }
    let mut stdin = t.child.stdin.take().unwrap();
    let film = std::fs::read(clip(30)).unwrap();
    let feed = std::thread::spawn(move || stdin.write_all(&film));
    assert!(t.wait_for(TAKEN, wait));
    // The same write carries the picture, so there is no empty screen between.
    std::thread::sleep(Duration::from_millis(30));
    let out = t.output();
    if start.elapsed() < Duration::from_millis(500) {
        let (before, after) = out.split_once(TAKEN).unwrap();
        assert!(!before.contains("\x1b[2J"), "{before:?}");
        assert!(after.contains("a=T"), "{after:?}");
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    assert_eq!(t.output().matches("\x1b[?1049l").count(), 1);
    let _ = feed.join();

    // Leaving before there was anything to see leaves no trace of the player.
    let mut t = Term::spawn("no-picture", true, &args(&["-"]), Stdio::piped(), &[]);
    let start = Instant::now();
    assert!(t.wait_for("\x1b[c", wait));
    std::thread::sleep(Duration::from_millis(100));
    t.send(b"q");
    let left = t.wait_exit(wait);
    if start.elapsed() < Duration::from_millis(450) {
        assert_eq!(left, Some(0));
        assert!(!t.output().contains("\x1b[2J"), "{:?}", t.output());
    }
}

#[test]
fn a_film_without_a_picture_shows_its_controls_at_once() {
    let dir = scratch("sound");
    let sound = dir.join("sound.flac");
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-f", "lavfi", "-i", "sine=duration=20"])
        .arg(&sound)
        .status()
        .unwrap();
    assert!(made.success());
    let mut t = Term::spawn("sound-tty", true, &args(&[sound.to_str().unwrap()]), Stdio::null(), &[]);
    t.sees("0:20");
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_key_before_the_media_opens_says_so() {
    // The pipe stays empty, so the player waits like on a slow connection.
    let mut t = Term::spawn("early", true, &args(&["-"]), Stdio::piped(), &[]);
    let wait = Duration::from_secs(5);
    assert!(t.wait_for(TAKEN, wait));
    t.send(b"l");
    wait_for_trace(&t.trace, "say Waiting for media", 1);
    t.send(b":15\r");
    wait_for_trace(&t.trace, "say Waiting for media", 2);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
}

/// Run the player away from a terminal, with its history in `state`.
fn told(state: &Path, args: &[&str]) -> (String, String) {
    let mut cmd = Command::new(BIN);
    let out = cmd.env("XDG_STATE_HOME", state).args(args).output().unwrap();
    let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    (text(out.stdout), text(out.stderr))
}

#[test]
fn the_films_played_before_are_listed_and_play_on() {
    let dir = scratch("recent");
    let (state, films) = (dir.join("state"), dir.join("films"));
    std::fs::create_dir(&films).unwrap();
    assert!(told(&state, &["-r"]).1.contains("no films played yet"));
    let wait = Duration::from_secs(8);
    let env = [("XDG_STATE_HOME", state.to_str().unwrap())];
    let play = |name: &str, what: &[&str], keys: &[u8]| {
        let mut t = Term::spawn(name, true, &args(what), Stdio::null(), &env);
        assert!(t.playing(wait), "{what:?}: {}", t.output());
        t.send(keys);
        assert_eq!(t.wait_exit(wait), Some(0));
        std::fs::read_to_string(&t.trace).unwrap()
    };
    let titled = |file: &str, seconds: u32, title: &str| {
        let film = films.join(file);
        let mut ffmpeg = Command::new("ffmpeg");
        ffmpeg.args(["-v", "error", "-i", &clip(seconds), "-c", "copy", "-metadata"]);
        assert!(
            ffmpeg
                .arg(format!("title={title}"))
                .arg(&film)
                .status()
                .unwrap()
                .success()
        );
        film.to_str().unwrap().to_owned()
    };
    let short = titled("short.mkv", 6, "Short \x1b]0;owned\x07$(touch owned)");
    let long = titled("long.mkv", 30, "The Long One");
    // Seen to its end, and then one left in the middle of a folder.
    play("recent-end", &["--start", "5", &short], b"");
    let (list, _) = told(&state, &["-r"]);
    assert!(
        list.contains("]0;owned$(touch owned)  seen, 0:06") && !list.contains(['\x1b', '\x07']),
        "{list}"
    );
    std::fs::remove_file(&short).unwrap();
    std::fs::copy(clip(6), &short).unwrap();
    play("recent-end-2", &["--start", "5", &short], b"");
    std::thread::sleep(Duration::from_millis(20));
    play("recent-left", &["--start", "15", films.to_str().unwrap()], b" q");
    let (list, _) = told(&state, &["-r"]);
    let rows: Vec<&str> = list.lines().collect();
    assert_eq!(rows.len(), 2, "the replaced film is gone: {list}");
    assert!(rows[0].starts_with(" 1  The Long One  0:15 of 0:30  today"), "{list}");
    assert!(
        rows[1].starts_with(" 2  short.mkv  ") && rows[1].contains("  seen, 0:06  "),
        "{list}"
    );
    // By a part of its name it plays from where it was left, from anywhere.
    let log = play("recent-part", &["-r", "long", "one"], b" q");
    assert!(log.contains("resume at 15."), "{log}");
    assert!(play("recent-number", &["-r", "2"], b" q").contains("file loaded"));
    let (list, more) = told(&state, &["-r", "mkv"]);
    assert_eq!(list.lines().count(), 2);
    assert!(list.starts_with(" 1  short.mkv"), "the one played last leads: {list}");
    assert!(more.contains("2 films match \"mkv\""), "{more}");
    let mut asked = Command::new(BIN);
    let status = asked
        .env("XDG_STATE_HOME", &state)
        .args(["-r", "mkv"])
        .stdout(Stdio::null())
        .status();
    assert_eq!(status.unwrap().code(), Some(1), "nothing played");
    assert!(
        told(&state, &["-r", "nothing"])
            .1
            .contains("no film played before matches \"nothing\"")
    );
    assert!(told(&state, &["-r", "99"]).1.contains("no film 99, the list ends at 2"));
    // One that does not tell how long it is has not the length of the one before.
    let raw = films.join("raw.h264");
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg.args([
        "-v",
        "error",
        "-i",
        &clip(6),
        "-an",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
    ]);
    assert!(ffmpeg.arg(&raw).status().unwrap().success());
    let both = args(&[&short, raw.to_str().unwrap()]);
    let mut t = Term::spawn("recent-raw", true, &both, Stdio::null(), &env);
    wait_for_trace(&t.trace, "file loaded", 2);
    t.send(b" ");
    t.see("no length", |s| {
        s.iter().any(|r| r.contains("PAUSE  live")) && s.concat().contains("raw.h264")
    });
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0), "{}", t.stderr());
    let (list, _) = told(&state, &["-r"]);
    let first = list.lines().next().unwrap();
    assert!(first.contains(" raw.h264 ") && !first.contains(" of "), "{list}");
    std::fs::remove_file(&raw).unwrap();
    // A shell completes the names, one film a line.
    let (names, _) = told(&state, &["--complete-recent"]);
    assert_eq!(names.lines().nth(2), Some("The Long One\t0:15 of 0:30"), "{names}");
    // It looks at no film for that: a disk that is gone would hold the shell.
    assert!(names.starts_with("raw.h264\t"), "{names}");
    assert!(!told(&state, &["-r"]).0.contains("raw.h264"));
    std::fs::remove_file(&long).unwrap();
    assert_eq!(told(&state, &["-r"]).0.lines().count(), 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_film_out_of_a_folder_keeps_its_limits_in_the_list() {
    let dir = scratch("recent-reach");
    let (state, films) = (dir.join("state"), dir.join("films"));
    std::fs::create_dir(&films).unwrap();
    let film = films.join("film.mkv");
    std::fs::copy(clip(6), &film).unwrap();
    // What this names plays only when somebody typed it.
    let parts = dir.join("parts.txt");
    std::fs::write(&parts, "ffconcat version 1.0\nfile films/film.mkv\n").unwrap();
    let wait = Duration::from_secs(8);
    let env = [("XDG_STATE_HOME", state.to_str().unwrap())];
    let run = |name: &str, what: &[&str]| {
        let mut t = Term::spawn(name, true, &args(what), Stdio::null(), &env);
        let played = t.playing(wait);
        t.send(b" q");
        t.wait_exit(wait);
        played
    };
    assert!(run("reach-folder", &[films.to_str().unwrap()]));
    assert!(run("reach-parts", &[parts.to_str().unwrap()]));
    assert!(run("reach-again", &["-r", "parts"]));
    let records: Vec<PathBuf> = std::fs::read_dir(state.join("kinetty"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    let record = |name: &str| {
        let holds = |p: &&PathBuf| !p.ends_with("queue.json") && std::fs::read_to_string(p).unwrap().contains(name);
        let path = records.iter().find(holds).unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        (path, saved)
    };
    assert_eq!(record("film.mkv").1["film"]["typed"], false);
    let (path, mut saved) = record("parts.txt");
    assert_eq!(saved["film"]["typed"], true);
    saved["film"]["typed"] = false.into();
    std::fs::write(path, saved.to_string()).unwrap();
    assert!(!run("reach-listed", &["-r", "parts"]));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_list_of_films_fits_the_terminal_it_is_printed_to() {
    let dir = scratch("recent-fits");
    let records = dir.join("state/kinetty");
    std::fs::create_dir_all(&records).unwrap();
    for i in 0..60 {
        use std::os::unix::fs::MetadataExt;
        let film = dir.join(format!("{i}.mkv"));
        std::fs::write(&film, "x").unwrap();
        let m = std::fs::metadata(&film).unwrap();
        let name = format!("{}-{}-{}-{}.json", m.ino(), m.len(), m.mtime(), m.mtime_nsec());
        let title = match i {
            0 => "Film \x1b[31m\nred".to_owned(),
            1 => "--config=Film 1".to_owned(),
            _ => format!("Film {i}"),
        };
        let about = serde_json::json!({"path": film, "title": title, "duration": 100});
        let saved = serde_json::json!({"position": 50, "marks": {}, "film": about});
        std::fs::write(records.join(name), saved.to_string()).unwrap();
    }
    let state = dir.join("state");
    let print = |name: &str, more: &[(&str, &str)]| {
        let mut env = vec![
            ("XDG_STATE_HOME", state.to_str().unwrap()),
            (SHELL_JOB, "exec \"$0\" -r > /dev/tty"),
        ];
        env.extend(more);
        let mut t = Term::spawn(name, true, &[], Stdio::null(), &env);
        assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
        assert!(t.wait_for("more", Duration::from_secs(5)));
        t.output()
    };
    let out = print("recent-tty", &[]);
    assert_eq!(out.lines().filter(|l| l.contains("Film ")).count(), 37, "{out}");
    assert!(
        out.contains("     23 more: kinetty -r | less") && out.contains("\x1b[38;2;95;135;175m━"),
        "{out}"
    );
    let plain = print("recent-plain", &[("NO_COLOR", "1")]);
    assert!(!plain.contains('\x1b') && plain.contains("━━━━━━······"), "{plain}");
    // The rest of what matches is not what the whole list would show.
    let env = [
        ("XDG_STATE_HOME", state.to_str().unwrap()),
        (SHELL_JOB, "exec \"$0\" -r film > /dev/tty"),
    ];
    let mut t = Term::spawn("recent-part-tty", true, &[], Stdio::null(), &env);
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(1));
    assert!(t.wait_for("23 more", Duration::from_secs(5)));
    assert!(!t.output().contains("less"), "{}", t.output());
    let (list, _) = told(&state, &["-r"]);
    assert_eq!(list.lines().count(), 60);
    assert!(list.contains("Film [31m red") && !list.contains('\x1b'), "{list}");
    // As an option of its own the title of a film would do something else.
    let (names, _) = told(&state, &["--complete-recent"]);
    assert_eq!(names.lines().count(), 60);
    assert!(names.lines().all(|name| !name.starts_with('-')), "{names}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_cover_is_nothing_to_come_back_to_and_a_song_with_one_is() {
    let dir = scratch("cover");
    let state = dir.join("state");
    let (cover, song) = (dir.join("cover.png"), dir.join("song.mka"));
    let make = |source: &str, more: &[&str], to: &Path| {
        let mut ffmpeg = Command::new("ffmpeg");
        ffmpeg.args(["-v", "error", "-f", "lavfi", "-i", source]).args(more);
        assert!(ffmpeg.arg(to).status().unwrap().success());
    };
    make("color=red:s=64x64", &["-frames:v", "1"], &cover);
    let image = [
        "-attach",
        cover.to_str().unwrap(),
        "-metadata:s:t",
        "mimetype=image/png",
    ];
    make("sine=d=6", &image, &song);
    for file in [&song, &cover] {
        let name = file.file_name().unwrap().to_str().unwrap();
        let env = [("XDG_STATE_HOME", state.to_str().unwrap())];
        let mut t = Term::spawn(name, true, &args(&[file.to_str().unwrap()]), Stdio::null(), &env);
        wait_for_trace(&t.trace, "file loaded", 1);
        t.sees(name);
        t.send(b"q");
        assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0), "{}", t.output());
    }
    let (list, _) = told(&state, &["-r"]);
    assert!(list.starts_with(" 1  song.mka") && list.lines().count() == 1, "{list}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn every_option_can_be_completed() {
    let read = |file: &str| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("completions").join(file);
        std::fs::read_to_string(path).unwrap()
    };
    let help = Command::new(BIN).arg("--help").output().unwrap();
    let help = String::from_utf8(help.stdout).unwrap();
    let words = help.split(|c: char| c.is_whitespace() || c == ',');
    let options: Vec<&str> = words.filter_map(|w| w.strip_prefix("--")).collect();
    assert!(options.len() > 15, "{options:?}");
    for (file, before) in [("kinetty.bash", "--"), ("_kinetty", "--"), ("kinetty.fish", " -l ")] {
        let text = read(file);
        for option in &options {
            let named = |(at, _): (usize, &str)| {
                let rest = &text[at + before.len() + option.len()..];
                !rest.starts_with(|c: char| c.is_alphanumeric() || c == '-')
            };
            let found = text.match_indices(&format!("{before}{option}")).any(named);
            assert!(found, "{file} lacks --{option}");
        }
    }
    // Bash hands over a title as one word and runs nothing that is in it.
    let dir = scratch("complete");
    let names = [
        "Show 2: $(touch owned) `touch owned`;x",
        "Other",
        "Me@Home::Two \"x\"",
        "Ocean's 11",
        "What!",
        "WHAT ELSE",
        "L\u{2028}S",
        "İstanbul",
        "Istanbul Nights",
        "ΟΔΟΣ",
        "Οδοσήμανση",
    ];
    let fake = format!("cat <<'END'\n{}\tseen\nEND", names.join("\tseen\n"));
    std::fs::write(dir.join("kinetty"), format!("#!/bin/sh\n{fake}\n")).unwrap();
    let script = "compopt() { :; }; . \"$1\"; text=$2; COMP_LINE=$3; COMP_POINT=$4; shift 4; COMP_WORDS=(\"$@\"); COMP_CWORD=$(($# - 1))
        _kinetty \"$1\" \"$text\"; printf '%s\\n' \"${COMPREPLY[@]}\"";
    // The words as bash splits them, and the end of them that it replaces.
    let press = |words: &[&str], text: &str, after: usize| {
        let line = format!("./complete {}", words.concat());
        let cursor = (line.chars().count() - after).to_string();
        let mut bash = Command::new("bash");
        bash.args(["--norc", "-c", script, "bash"]);
        bash.arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("completions/kinetty.bash"));
        bash.args([text, &line, &cursor, "./complete"]).args(words);
        bash.current_dir(&dir);
        let out = bash.output().unwrap();
        assert!(out.stderr.is_empty(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
    };
    use std::os::unix::fs::PermissionsExt;
    std::fs::rename(dir.join("kinetty"), dir.join("complete")).unwrap();
    std::fs::set_permissions(dir.join("complete"), PermissionsExt::from_mode(0o755)).unwrap();
    let complete = |words: &[&str], text: &str| press(words, text, 0);
    let rest = r"\ \$\(touch\ owned\)\ \`touch\ owned\`\;x";
    let two = r#"Two\ \"x\""#;
    for (words, text, want) in [
        (&["sho"][..], "sho", format!(r"Show\ 2:{rest}")),
        (&[r"Show\ 2", ":"], "", rest.into()),
        (&["zzz"], "zzz", String::new()),
        (&["me", "@", "ho"], "@ho", format!("@Home::{two}")),
        (&["Me", "@"], "@", format!("@Home::{two}")),
        (&["Me", "@", "Home", "::"], "", two.into()),
        (&["l"], "l", r"$'L\342\200\250S'".into()),
        // In quotes that somebody opened the name goes on in them.
        (&["\"oce"], "oce", "Ocean's 11".into()),
        (&["'ocean"], "ocean", r"Ocean'\''s 11".into()),
        (
            &["\"Show 2: "],
            "Show 2: ",
            r"Show 2: \$(touch owned) \`touch owned\`;x".into(),
        ),
        (&["\"me"], "me", r#"Me@Home::Two \"x\"""#.into()),
        // What the matches have in common is never less than what was typed.
        (&["'Wh"], "Wh", "What!\nWhAT ELSE".into()),
        (&["\"Wh"], "Wh", "WhAT ELSE".into()),
        (&[r"what\ "], r"what\ ", r"WHAT\ ELSE".into()),
        // An open quote inside a word would take the rest of the name in.
        (&["Ocean's"], "s", String::new()),
        (&["Ocean'"], "", String::new()),
        (&["\"Me@Home::Two \"x"], "x", String::new()),
        (&[r"Ocean\'"], r"Ocean\'", r"Ocean\'s\ 11".into()),
        // `istanbul` and `οδοσ` are other films to the player.
        (&["i"], "i", "Istanbul\\ Nights".into()),
        (&["İ"], "İ", "İstanbul".into()),
        (&["οδοσ"], "οδοσ", String::new()),
        (&["οδ"], "οδ", String::new()),
        (&["Οδ"], "Οδ", "Οδοσήμανση".into()),
    ] {
        assert_eq!(complete(&[&["-r"], words].concat(), text), want, "{words:?}");
    }
    // With the cursor inside a word every letter of it stays.
    assert_eq!(press(&["-r", "Other"], "Ot", 3), "");
    assert_eq!(press(&["-r", "Me", "@", "Home"], "@Ho", 2), "");
    assert_eq!(complete(&[":"], ""), "");
    assert_eq!(complete(&["--rec"], "--rec"), "--recent");
    assert!(!dir.join("owned").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_film_without_an_end_plays_like_one_of_unknown_length() {
    let dir = scratch("endless");
    let film = dir.join("film.mkv");
    let mut bytes = std::fs::read(clip(30)).unwrap();
    // The Duration element of a Matroska file and its eight bytes.
    let at = bytes.windows(3).position(|w| w == [0x44, 0x89, 0x88]).unwrap() + 3;
    bytes[at..at + 8].copy_from_slice(&f64::INFINITY.to_be_bytes());
    std::fs::write(&film, bytes).unwrap();
    let mut t = Term::spawn(
        "endless-tty",
        true,
        &args(&[film.to_str().unwrap()]),
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    // Each is drawn before the next one comes.
    t.send(b" p");
    wait_for_trace(&t.trace, "say Preview needs a seekable timeline", 1);
    t.send(b"50%");
    wait_for_trace(&t.trace, "say ", 2);
    t.send(b"i");
    t.sees("Playback inspector");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0), "{}", t.output());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_stream_that_breaks_off_did_not_end() {
    use std::io::BufRead;
    let film = std::fs::read(clip(30)).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let source = format!("http://{}/film.mkv", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let lines = std::io::BufReader::new(stream.try_clone().unwrap()).lines();
            let head: Vec<String> = lines.map_while(Result::ok).take_while(|l| !l.is_empty()).collect();
            let later = |l: &String| l.to_lowercase().starts_with("range:") && !l.contains("bytes=0-");
            let _ = if head.iter().any(later) {
                stream.write_all(b"HTTP/1.1 500 Gone\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            } else {
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", film.len());
                stream.write_all(&[head.as_bytes(), &film[..film.len() / 10]].concat())
            };
        }
    });
    let dir = scratch("torn");
    let (session, result) = manifest(&dir, &source, "", None);
    let session = ["--session", session.to_str().unwrap()];
    let mut t = Term::spawn("torn-tty", true, &session, Stdio::null(), &[]);
    assert_eq!(t.wait_exit(Duration::from_secs(15)), Some(1));
    let ended: serde_json::Value = serde_json::from_slice(&std::fs::read(result).unwrap()).unwrap();
    assert_eq!(ended["reason"], "error", "{ended}");
    assert!(ended["position"].as_f64().unwrap() > 1.0, "{ended}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_list_on_a_server_opens_no_port_here() {
    let dir = scratch("ports");
    let (base, _) = serve(dir.clone());
    let port = |i: u16| 47600 + (std::process::id() % 100) as u16 * 10 + i;
    let waiting = [
        format!("srt://127.0.0.1:{}?mode=listener", port(0)),
        format!("udp://127.0.0.1:{}", port(1)),
        format!("rist://@127.0.0.1:{}", port(2)),
    ];
    std::fs::write(dir.join("list.m3u"), format!("#EXTM3U\n{}\n", waiting.join("\n"))).unwrap();
    let list = format!("{base}/list.m3u");
    let mut t = Term::spawn("ports-tty", true, &args(&[&list]), Stdio::null(), &[]);
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(1), "{}", t.output());
    wait_for_trace(&t.trace, "refused ", 3);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Ports of UDP a process holds.
fn udp_ports(pid: u32) -> Vec<String> {
    let links = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .into_iter()
        .flatten()
        .flatten();
    let links = links.filter_map(|e| std::fs::read_link(e.path()).ok()?.to_str().map(str::to_owned));
    let own: Vec<String> = links
        .filter_map(|l| l.strip_prefix("socket:[")?.strip_suffix(']').map(str::to_owned))
        .collect();
    let tables = ["udp", "udp6"].map(|t| std::fs::read_to_string(format!("/proc/{pid}/net/{t}")).unwrap_or_default());
    let rows = tables.iter().flat_map(|t| t.lines().skip(1));
    rows.map(|row| row.split_whitespace().collect::<Vec<_>>())
        .filter(|row| own.iter().any(|inode| inode == row[9]))
        .map(|row| row[1].to_owned())
        .collect()
}

/// Where the player waits for packets, or nothing when it ends without that.
fn waits_at(args: &[&str]) -> Option<Vec<String>> {
    let mut t = Term::spawn("inner-ports-tty", true, args, Stdio::null(), &[]);
    let start = Instant::now();
    while start.elapsed() < PATIENCE {
        let ports = udp_ports(t.child.id());
        if !ports.is_empty() {
            return Some(ports);
        }
        if t.child.try_wait().unwrap().is_some() {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("{args:?} neither opened nor ended: {}", t.output());
}

/// An RTSP server that refuses all but a transmission to a group, and names
/// this machine as the group. Returns its address and what it was asked for.
fn serve_to_a_group(port: u16) -> (String, Arc<std::sync::Mutex<Vec<String>>>) {
    use std::io::BufRead;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("rtsp://{}/film", listener.local_addr().unwrap());
    let (own, asked) = (base.clone(), Arc::<std::sync::Mutex<Vec<String>>>::default());
    let log = asked.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut lines = std::io::BufReader::new(stream.try_clone().unwrap())
                .lines()
                .map_while(Result::ok);
            while let Some(request) = lines.next() {
                let head: Vec<String> = lines.by_ref().take_while(|line| !line.is_empty()).collect();
                let field = |name: &str| head.iter().find_map(|l| l.strip_prefix(name)).unwrap_or_default();
                let (mut status, mut more, mut body) = ("200 OK", "Session: 1\r\n".to_owned(), "");
                if request.starts_with("DESCRIBE") {
                    body = "v=0\r\no=- 0 0 IN IP4 127.0.0.1\r\ns=x\r\nc=IN IP4 127.0.0.1\r\nt=0 0\r\n\
                            m=video 0 RTP/AVP 33\r\na=control:track\r\n";
                    let size = body.len();
                    more =
                        format!("Content-Type: application/sdp\r\nContent-Base: {own}/\r\nContent-Length: {size}\r\n");
                } else if request.starts_with("SETUP") {
                    let transport = field("Transport: ").to_owned();
                    if transport.contains("multicast") {
                        let to = format!("destination=127.0.0.1;port={port}-{}", port + 1);
                        more += &format!("Transport: RTP/AVP;multicast;{to};ttl=0\r\n");
                    } else {
                        status = "461 Unsupported Transport";
                    }
                    log.lock().unwrap().push(transport);
                }
                let answer = format!("RTSP/1.0 {status}\r\nCSeq: {}\r\n{more}\r\n{body}", field("CSeq: "));
                if stream.write_all(answer.as_bytes()).is_err() {
                    break;
                }
            }
        }
    });
    (base, asked)
}

#[test]
fn a_server_never_says_where_to_listen() {
    let dir = scratch("inner-late");
    let (base, _) = serve(dir.clone());
    let port = |i: u16| 49600 + (std::process::id() % 100) as u16 * 10 + i;
    // The parts of such a film open while it plays, when the sound that waits
    // beside it has its permission.
    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg.args(["-v", "error", "-i", &clip(6), "-an", "-c", "copy", "-f", "dash"]);
    assert!(ffmpeg.arg(dir.join("film.mpd")).status().unwrap().success());
    let quoted = |address: String| format!("%{}%{address}", address.len());
    let edl = format!(
        "# mpv EDL v0\n!mp4_dash,init={}\n{},0,2\n{},2,20\n",
        quoted(format!("{base}/init-stream0.m4s")),
        quoted(format!("{base}/chunk-stream0-00001.m4s")),
        quoted(format!("rist://@127.0.0.1:{}", port(0))),
    );
    std::fs::write(dir.join("late.mkv"), edl).unwrap();
    let sound = format!(r#","audio_files":["srt://127.0.0.1:{}"]"#, port(2));
    let (session, _) = manifest(&dir, &format!("{base}/late.mkv"), &sound, None);
    let ports = waits_at(&["--session", session.to_str().unwrap()]);
    assert_eq!(ports, None, "the late part, or the sound with its permission");

    let (camera, asked) = serve_to_a_group(port(4));
    let list = dir.join("list.m3u");
    std::fs::write(&list, format!("#EXTM3U\n{camera}\n")).unwrap();
    for by in ["lavf", "udp_multicast", "udp"] {
        let option = format!("engine.options.rtsp-transport=\"{by}\"");
        let ports = waits_at(&args(&["--set", &option, list.to_str().unwrap()]));
        // FFmpeg takes a pair for as long as it asks with it.
        let named = format!("{:04X}", port(4));
        assert!(!ports.unwrap_or_default().iter().any(|p| p.ends_with(&named)), "{by}");
        let asked = std::mem::take(&mut *asked.lock().unwrap());
        assert!(!asked.iter().any(|t| t.contains("multicast")), "{by}: {asked:?}");
    }
    // Nor does one that sends the sound for a caller's film. It is asked for
    // packets, as the setting says.
    let sound = format!(r#","audio_files":["{camera}"]"#);
    let (session, _) = manifest(&dir, &clip(30), &sound, None);
    let option = "engine.options.rtsp-transport=\"lavf\"";
    let own = ["--session", session.to_str().unwrap(), "--set", option];
    let mut t = Term::spawn("inner-sound-tty", true, &own, Stdio::null(), &[]);
    let start = Instant::now();
    while asked.lock().unwrap().len() < 2 {
        assert!(start.elapsed() < PATIENCE, "{:?}", asked.lock().unwrap());
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(300));
    t.send(b"q");
    t.wait_exit(PATIENCE);
    let asked = asked.lock().unwrap();
    assert!(
        asked[0].contains("client_port") && asked[1].contains("TCP") && asked.len() == 2,
        "{asked:?}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn what_a_server_sends_opens_no_port_here() {
    let dir = scratch("inner-ports");
    let (base, _) = serve(dir.clone());
    let port = |i: u16| 48600 + (std::process::id() % 100) as u16 * 10 + i;
    let sdp = |name: &str, port: u16| {
        let text =
            format!("v=0\no=- 0 0 IN IP4 127.0.0.1\ns=x\nc=IN IP4 127.0.0.1\nt=0 0\nm=video {port} RTP/AVP 33\n");
        std::fs::write(dir.join(name), text).unwrap();
    };
    sdp("film.mkv", port(0));
    sdp("typed.sdp", port(2));
    let part = |name: &str, address: String| {
        let text = format!("# mpv EDL v0\n%{}%{address}\n", address.len());
        std::fs::write(dir.join(name), text).unwrap();
        format!("{base}/{name}")
    };
    let parts = [
        format!("{base}/film.mkv"),
        part("rtp.mkv", format!("rtp://127.0.0.1:{}", port(4))),
        part("srt.mkv", format!("srt://127.0.0.1:{}?mode=listener", port(6))),
        part("rist.mkv", format!("rist://@127.0.0.1:{}", port(7))),
        part("sdp.mkv", format!("{base}/typed.sdp")),
        part("list.sdp", format!("rtp://127.0.0.1:{}", port(8))),
    ];
    std::fs::write(dir.join("list.m3u"), format!("#EXTM3U\n{}\n", parts.join("\n"))).unwrap();
    let list = format!("{base}/list.m3u");
    // mpv drops what follows a separator too many in an option.
    let comma = "engine.options.stream-lavf-o='probesize=1000000,'";
    let colon = r#"engine.options.stream-lavf-o='user_agent="x":'"#;
    let opens = |source: &str| waits_at(&args(&["--set", comma, source]));
    for source in parts.iter().chain([&list]) {
        assert_eq!(opens(source), None, "{source}");
    }
    assert_eq!(waits_at(&args(&["--set", colon, &parts[3]])), None);
    // Somebody typed these, and they say where to wait.
    for typed in [
        format!("{base}/typed.sdp"),
        format!("rtp://127.0.0.1:{}", port(4)),
        format!("srt://127.0.0.1:{}?mode=listener", port(6)),
        format!("rist://@127.0.0.1:{}", port(7)),
        format!("udp://127.0.0.1:{}", port(8)),
    ] {
        assert!(opens(&typed).is_some(), "{typed}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn unavailable_queue_does_not_open_a_terminal() {
    let dir = scratch("missing");
    let run = || {
        Command::new(BIN)
            .env("XDG_STATE_HOME", &dir)
            .arg("--resume")
            .output()
            .unwrap()
    };
    let out = run();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("No saved playlist"));
    std::fs::create_dir(dir.join("kinetty")).unwrap();
    let queue = dir.join("kinetty/queue.json");
    std::fs::write(&queue, r#"{"files":["https://invalid.example/private","-"],"index":0}"#).unwrap();
    let out = run();
    assert!(String::from_utf8_lossy(&out.stderr).contains("No files left"));
    std::fs::write(&queue, "broken").unwrap();
    assert!(!run().status.success());
    assert_eq!(std::fs::read_to_string(queue).unwrap(), "broken");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn eof_forgets_the_clock_and_keeps_marks() {
    let dir = scratch("finished-state");
    let state = dir.join("state");
    let trace = dir.join("trace");
    let env = [
        ("XDG_STATE_HOME", state.to_str().unwrap()),
        ("KINETTY_TRACE", trace.to_str().unwrap()),
    ];
    let media = clip(6);
    let mut t = Term::spawn("finished", true, &args(&["--start", "4", &media]), Stdio::null(), &env);
    assert!(t.playing(Duration::from_secs(15)));
    // The first picture can precede the clock a mark needs.
    wait_for_trace(&trace, "file loaded", 1);
    let marked = || std::fs::read_to_string(&trace).unwrap().contains("say Mark a");
    for _ in 0..20 {
        t.send(b"Ma");
        std::thread::sleep(Duration::from_millis(50));
        if marked() {
            break;
        }
    }
    assert!(marked(), "no mark was set");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    let state = state.join("kinetty");
    let file = std::fs::read_dir(&state)
        .unwrap()
        .flatten()
        .find(|f| f.file_name() != "queue.json")
        .unwrap();
    let data: serde_json::Value = serde_json::from_slice(&std::fs::read(file.path()).unwrap()).unwrap();
    assert!(data["position"].is_null(), "{data}");
    assert!(data["marks"]["a"].as_f64().unwrap() >= 4.0);
    assert!(state.join("queue.json").is_file());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn preview_and_dialogue_only_seek_on_commit() {
    let dir = scratch("embedded");
    let trace = dir.join("trace.txt");
    let sub = dir.join("talk.srt");
    let mkv = dir.join("talk.mkv");
    std::fs::write(
        &sub,
        "1\n00:00:04,000 --> 00:00:06,000\nHello world\n\n2\n00:00:09,000 --> 00:00:12,000\nHello again\n",
    )
    .unwrap();
    assert!(
        std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-i", &clip(30), "-i"])
            .arg(sub)
            .args([
                "-map",
                "0:v",
                "-map",
                "1:s",
                "-c",
                "copy",
                "-disposition:s:0",
                "default"
            ])
            .arg(&mkv)
            .status()
            .unwrap()
            .success()
    );
    let mut t = Term::spawn(
        "embedded-tty",
        true,
        &args(&[mkv.to_str().unwrap()]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    wait_for_trace(&trace, "file loaded", 1);
    t.send(b" D");
    assert!(t.wait_for("Hello again", wait));
    t.send(b"/hello\rj");
    wait_for_trace(&trace, "filter kept ", 1);
    t.send(b"\r");
    wait_for_trace(&trace, "seek 9.000", 1);
    t.send(b"pk.");
    wait_for_trace(&trace, "thumbnail ", 1);
    t.send(b"y");
    assert!(t.wait_for("\x1b]52;c;", wait));
    t.send(b"\x1b");
    wait_for_trace(&trace, "raw Esc", 1);
    let log = std::fs::read_to_string(&trace).unwrap();
    assert_eq!(log.lines().filter(|l| l.starts_with("seek ")).count(), 1, "{log}");
    t.send(b"Dk==");
    wait_for_trace(&trace, "set sub-delay 5.000", 1);
    t.send(b"p.ll\r");
    wait_for_trace(&trace, "seek ", 2);
    assert!(
        std::fs::read_to_string(&trace)
            .unwrap()
            .lines()
            .any(|l| l.starts_with("seek ") && l.ends_with(" absolute+exact"))
    );
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

/// A clip with a caption file beside it, in the encoding given.
fn captioned(name: &str, captions: &[u8]) -> (PathBuf, String) {
    let dir = scratch(name);
    let video = dir.join("talk.mkv");
    std::fs::copy(clip(30), &video).unwrap();
    std::fs::write(dir.join("talk.srt"), captions).unwrap();
    let video = video.to_str().unwrap().to_owned();
    (dir, video)
}

const STATION: &str = "1\n00:00:03,000 --> 00:00:08,000\nMeet me at the station\n\n\
    2\n00:00:03,000 --> 00:00:05,000\nPLATFORM 3\n\n\
    3\n00:00:08,250 --> 00:00:10,000\nIf 2 < 3 then take the train\n\n\
    4\n00:00:15,000 --> 00:00:16,000\nLast <i>station</i>\n";

#[test]
fn sync_starts_on_the_spoken_line_previews_and_undoes() {
    let (dir, video) = captioned("sync", STATION.as_bytes());
    let trace = dir.join("trace.txt");
    let mut t = Term::spawn(
        "sync-tty",
        true,
        &args(&["--start", "4", &video]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    let wait = Duration::from_secs(5);
    let log = || std::fs::read_to_string(&trace).unwrap();
    assert!(t.playing(wait));
    wait_for_trace(&trace, "file loaded", 1);
    t.send(b" D");
    // Rows that share a time both show, and a comparison is not a tag.
    for line in [
        "Meet me at the station",
        "PLATFORM 3",
        "If 2 < 3 then take the train",
        "Last station",
    ] {
        assert!(t.wait_for(line, wait), "missing {line}");
    }
    t.send(b"=");
    t.sees("= apply");
    assert!(!log().contains("set sub-delay"), "{}", log());
    // Esc takes the offer back and leaves the list. So does moving the cursor.
    t.send(b"\x1b");
    t.see("the list without the offer", |s| {
        let shown = |text: &str| s.iter().any(|row| row.contains(text));
        shown("= sync subtitles") && shown("PLATFORM 3")
    });
    t.send(b"=jk=");
    wait_for_trace(&trace, "raw Char('=')", 3);
    std::thread::sleep(Duration::from_millis(200));
    assert!(!log().contains("set sub-delay"), "{}", log());
    t.send(b"=");
    wait_for_trace(&trace, "set sub-delay ", 1);
    let shift: f64 = log()
        .lines()
        .find_map(|l| l.strip_prefix("set sub-delay ")?.parse().ok())
        .unwrap();
    assert!((1.0..3.0).contains(&shift), "aligned to another line: {shift}");
    t.send(b"u");
    wait_for_trace(&trace, "set sub-delay 0.000", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_filter_narrows_as_it_is_typed_and_an_empty_result_keeps_the_panel() {
    let (dir, video) = captioned("filter", STATION.as_bytes());
    let trace = dir.join("trace.txt");
    let mut t = Term::spawn(
        "filter-tty",
        true,
        &args(&["--start", "1", &video]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    wait_for_trace(&trace, "file loaded", 1);
    t.send(b" D");
    assert!(t.wait_for("PLATFORM 3", wait));
    t.send(b"/station");
    // The screen only receives changed cells, so follow the list in the trace.
    wait_for_trace(&trace, "filter kept 2", 1);
    t.send(b"x\r");
    wait_for_trace(&trace, "filter kept 0", 1);
    t.send(b"\x7f\rj\r");
    wait_for_trace(&trace, "seek 15.000", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn captions_in_a_legacy_encoding_read_as_mpv_shows_them() {
    let (dir, video) = captioned("latin", b"1\n00:00:01,000 --> 00:00:09,000\nCaf\xe9 au lait\n");
    let trace = dir.join("trace.txt");
    let mut t = Term::spawn(
        "latin-tty",
        true,
        &args(&["--set", "engine.options.sub-codepage=cp1252", &video]),
        Stdio::null(),
        &[("KINETTY_TRACE", trace.to_str().unwrap())],
    );
    let wait = Duration::from_secs(5);
    assert!(t.playing(wait));
    wait_for_trace(&trace, "file loaded", 1);
    t.send(b" D");
    assert!(
        t.wait_for("Caf\u{e9} au lait", wait),
        "{}",
        t.output().rsplit("Reading").next().unwrap_or("")
    );
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn rapid_subtitle_corrections_survive_immediate_quit() {
    let dir = scratch("delay");
    let (path, result) = manifest(&dir, &clip(30), r#","sub_delay":-1.7"#, None);
    let mut t = Term::spawn(
        "delay-tty",
        true,
        &["--session", path.to_str().unwrap()],
        Stdio::null(),
        &[],
    );
    let wait = Duration::from_secs(5);
    assert!(t.wait_for("0:30", wait));
    t.send(b" xxxzq");
    assert_eq!(t.wait_exit(wait), Some(0));
    let out: serde_json::Value = serde_json::from_slice(&std::fs::read(result).unwrap()).unwrap();
    assert_eq!(out["sub_delay"], -1.5);
    std::fs::remove_dir_all(dir).unwrap();
}

/// How bright a film is in each of its pictures: at the place that carries the
/// number of the picture, and at its brightest in the lower part, where captions
/// stand.
fn brightness(file: &Path) -> Vec<(u8, u8)> {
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

/// A film of 10 seconds, 25 pictures in each, that get brighter from one to
/// the next, with a caption from 4 to 6 seconds. Its size is odd.
fn numbered(dir: &Path) -> PathBuf {
    let film = dir.join("numbered.mkv");
    let captions = dir.join("said.srt");
    std::fs::write(
        &captions,
        "1\n00:00:04,000 --> 00:00:06,000\nIIIIIIIIIIIIIIIIIIIIIIII\n",
    )
    .unwrap();
    let picture = "color=black:size=321x181:rate=25:duration=10,format=gray,geq=lum='if(lt(Y,90),mod(N,125)*1.6+20,0)'";
    let made = [
        &[
            "-f",
            "lavfi",
            "-i",
            picture,
            "-f",
            "lavfi",
            "-i",
            "sine=duration=10",
            "-i",
            captions.to_str().unwrap(),
        ][..],
        &[
            "-c:v",
            "ffv1",
            "-c:a",
            "flac",
            "-c:s",
            "srt",
            "-metadata:s:s:0",
            "language=eng",
        ][..],
    ];
    ffmpeg(&made.concat(), &film);
    film
}

fn mp4s(dir: &Path) -> Vec<String> {
    let names = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap());
    let mut names: Vec<String> = names.filter(|n| n.ends_with(".mp4") || n.contains(".part")).collect();
    names.sort();
    names
}

#[test]
fn a_clip_has_the_pictures_between_its_ends_and_the_captions_one_sees() {
    let dir = scratch("clip-cuts");
    let film = numbered(&dir);
    let before = brightness(&film);
    let trace = dir.join("trace");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let wait = Duration::from_secs(20);
    let film = film.to_str().unwrap();
    let mut t = Term::spawn(
        "clip",
        true,
        &args(&["--set", "playback.sub_lang=\"eng\"", film]),
        Stdio::null(),
        &env,
    );
    assert!(t.playing(wait));
    t.send(b" ");
    t.sees("PAUSE");
    // The line that is spoken there, from its first picture to its last.
    t.send(format!(":5\r:clip {}/said\r", dir.display()).as_bytes());
    t.see("both ends of the line", |s| {
        let row = |a: &str, b: &str| s.iter().any(|r| r.contains(a) && r.contains(b));
        row("Start  0:04.000", "End  0:06.000") && row("2.000 s", "0:06.000") && row("Enter save", "Esc back")
    });
    t.sees("IIIIIIII");
    t.send(b"\r");
    wait_for_trace(&trace, "say Saved", 1);
    t.sees("PAUSE  0:05");
    let whole = brightness(&dir.join("said.mp4"));
    assert_eq!(whole.len(), 50);
    let near = |a: u8, b: u8| a.abs_diff(b) <= 2;
    for (i, (level, low)) in whole.iter().enumerate() {
        assert!(
            near(*level, before[100 + i].0),
            "picture {i}: {level} for {:?}",
            before[100 + i]
        );
        assert!(*low > 60, "picture {i} has no caption");
    }
    // Two pictures off the start, a second and three pictures off the end, and
    // no captions.
    t.send(format!(":clip {}/cut\rllH\tHhhhs", dir.display()).as_bytes());
    t.see("the ends moved", |s| {
        let row = |a: &str, b: &str| s.iter().any(|r| r.contains(a) && r.contains(b));
        // Start cannot go before the end by H and comes back to where l left it.
        row("Start  0:03.080", "End  0:04.880") && row("subs off", "Esc")
    });
    assert!(!t.screen().iter().any(|r| r.contains("IIIIIIII")));
    t.send(b"\r");
    wait_for_trace(&trace, "say Saved", 2);
    let cut = brightness(&dir.join("cut.mp4"));
    assert_eq!(cut.len(), 45);
    for (i, (level, low)) in cut.iter().enumerate() {
        assert!(
            near(*level, before[77 + i].0),
            "picture {i}: {level} for {:?}",
            before[77 + i]
        );
        assert!(*low < 40, "picture {i} has a caption");
    }
    // A file that is there stays, unless it is meant.
    let saved = std::fs::read(dir.join("cut.mp4")).unwrap();
    t.send(format!(":clip {}/cut\r", dir.display()).as_bytes());
    wait_for_trace(&trace, "say Not saved", 1);
    assert!(
        std::fs::read_to_string(&trace)
            .unwrap()
            .contains("exists (:clip! replaces it)")
    );
    assert_eq!(std::fs::read(dir.join("cut.mp4")).unwrap(), saved);
    t.send(format!(":clip! {}/cut\r", dir.display()).as_bytes());
    t.sees("Start  0:04.000");
    t.send(b"\r");
    wait_for_trace(&trace, "say Saved", 3);
    assert_eq!(brightness(&dir.join("cut.mp4")).len(), 50);
    assert_eq!(mp4s(&dir), ["cut.mp4", "said.mp4"]);
    // What was typed is one thing, where the film stands another.
    t.send(b":6\r");
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_clip_plays_in_its_place_and_the_film_goes_on_where_it_was() {
    let dir = scratch("clip-plays");
    let trace = dir.join("trace");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let mut t = Term::spawn("clip-play", true, &args(&[&clip(30)]), Stdio::null(), &env);
    assert!(t.playing(Duration::from_secs(5)));
    // A loop is what the clip begins with.
    t.send(b" :10\rv:12\rv:20\rc");
    t.see("the loop as a clip", |s| {
        let has = |text: &str| s.iter().any(|r| r.contains(text));
        has("Start  0:10.000") && has("End  0:12.000") && has("Space play") && !has("╋")
    });
    // A narrow window has all of the keys on two rows.
    t.resize(66, 40);
    t.see("every key", |s| {
        let row = |text: &str| s.iter().position(|r| r.contains(text));
        row("H L second").is_some() && row("Esc back") == row("H L second").map(|y| y + 1)
    });
    t.resize(120, 40);
    // Both large pictures and the strip.
    t.see("three pictures", |_| {
        let out = t.output();
        ["i=4,", "i=5,", "i=6,"].iter().all(|id| out.contains(id))
    });
    t.send(b" ");
    t.see("the head between the ends", |s| {
        let has = |text: &str| s.iter().any(|r| r.contains(text));
        has("━│") && has("Play  0:1") && has("Space stop")
    });
    t.send(b" ");
    t.sees("Space play");
    t.send(b"\x1b");
    t.see("the film where it was", |s| s.iter().any(|r| r.contains("PAUSE  0:20")));
    let log = std::fs::read_to_string(&trace).unwrap();
    assert_eq!(last_set(&log, "ab-loop-a"), Some("10"));
    assert_eq!(last_set(&log, "ab-loop-b"), Some("12"));
    // The pictures of the clip go with it.
    let out = t.output();
    for id in [4, 5, 6] {
        let last = |what: String| out.rfind(&what).unwrap_or_else(|| panic!("no {what}"));
        assert!(
            last(format!("a=d,d=I,i={id},")) > last(format!("i={id},p=1")),
            "picture {id} stayed"
        );
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(5)), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

/// Cut from one time to another and save, with keys pressed before that.
fn cut(dir: &Path, name: &str, film: &Path, settings: &[&str], ends: [&str; 2], keys: &str) -> PathBuf {
    let trace = dir.join(format!("trace-{name}"));
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let given = [settings, &[film.to_str().unwrap()]].concat();
    let mut t = Term::spawn(name, true, &args(&given), Stdio::null(), &env);
    let wait = Duration::from_secs(20);
    assert!(t.playing(wait));
    t.send(format!(" :{}\rv:{}\rv", ends[0], ends[1]).as_bytes());
    t.send(format!(":clip {}/{name}\r{keys}\r", dir.display()).as_bytes());
    wait_for_trace(&trace, "say Saved", 1);
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    dir.join(format!("{name}.mp4"))
}

/// When the sound of a file is first heard, in seconds.
fn first_heard(file: &Path) -> f64 {
    let raw = file.with_extension("s16");
    ffmpeg(
        &["-i", file.to_str().unwrap(), "-ac", "1", "-ar", "8000", "-f", "s16le"],
        &raw,
    );
    let raw = std::fs::read(raw).unwrap();
    let (samples, _) = raw.as_chunks::<2>();
    let loud = samples
        .iter()
        .position(|s| i16::from_le_bytes(*s).unsigned_abs() > 3000);
    loud.expect("a sound") as f64 / 8000.0
}

#[test]
fn a_clip_of_one_channel_comes_to_an_end() {
    let dir = scratch("clip-mono");
    let film = dir.join("mono.mkv");
    let picture = "color=gray:size=160x90:rate=25:duration=4";
    let sound = "aevalsrc='if(gt(t,2),0.5*sin(880*PI*t),0)':s=48000:d=4";
    ffmpeg(
        &[
            "-f", "lavfi", "-i", picture, "-f", "lavfi", "-i", sound, "-c:v", "ffv1", "-c:a", "flac",
        ],
        &film,
    );
    let clip = cut(&dir, "mono", &film, &[], ["1", "3"], "");
    assert_eq!(brightness(&clip).len(), 50);
    assert!((first_heard(&clip) - 1.0).abs() < 0.05, "{}", first_heard(&clip));
    std::fs::remove_dir_all(dir).unwrap();
}

/// When each picture of a file is shown, and how long the last one stays.
fn shown(file: &Path) -> Vec<(f64, f64)> {
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v", "-of", "csv=p=0"])
        .args(["-show_entries", "packet=pts_time,duration_time"])
        .arg(file)
        .output()
        .unwrap();
    let number = |field: Option<&str>| field.and_then(|f| f.parse::<f64>().ok()).unwrap_or(0.0);
    let text = String::from_utf8(out.stdout).unwrap();
    let mut shown: Vec<_> = text
        .lines()
        .map(|line| line.split(','))
        .map(|mut line| (number(line.next()), number(line.next())))
        .collect();
    shown.sort_by(|a, b| a.0.total_cmp(&b.0));
    shown
}

#[test]
fn the_last_slide_of_a_clip_stays_as_long_as_in_the_film() {
    let dir = scratch("clip-slides");
    let film = dir.join("slides.mkv");
    let picture = "testsrc2=size=160x90:rate=1/5:duration=30";
    ffmpeg(&["-f", "lavfi", "-i", picture, "-c:v", "ffv1"], &film);
    for (name, ends, slides, last) in [("in", ["5", "12"], 2, 2.0), ("end", ["20", "30"], 2, 5.0)] {
        let clip = shown(&cut(&dir, name, &film, &[], ends, ""));
        // Players leave out the last picture, a repeat without a length.
        assert_eq!(clip.len(), slides + 1, "{name}: {clip:?}");
        let stays = clip[slides].0 - clip[slides - 1].0;
        assert!((stays - last).abs() < 0.1, "{name}: {clip:?}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_clip_after_the_end_of_a_sound_file_has_its_pictures() {
    let dir = scratch("clip-beside");
    let (film, sound) = (dir.join("film.mkv"), dir.join("sound.flac"));
    let picture = "color=gray:size=160x90:rate=25:duration=12";
    ffmpeg(&["-f", "lavfi", "-i", picture, "-c:v", "ffv1"], &film);
    ffmpeg(&["-f", "lavfi", "-i", "sine=duration=3"], &sound);
    let beside = format!("engine.options.audio-files=\"{}\"", sound.display());
    let clip = cut(&dir, "beside-clip", &film, &["--set", &beside], ["6", "8"], "");
    assert_eq!(brightness(&clip).len(), 50);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_clip_after_the_end_of_the_sound_has_its_pictures() {
    let dir = scratch("clip-quiet");
    let film = dir.join("quiet.mkv");
    let picture = "color=gray:size=160x90:rate=25:duration=12";
    let sound = "sine=duration=3";
    ffmpeg(
        &[
            "-f", "lavfi", "-i", picture, "-f", "lavfi", "-i", sound, "-c:v", "ffv1", "-c:a", "flac",
        ],
        &film,
    );
    let clip = cut(&dir, "quiet-clip", &film, &[], ["6", "9"], "");
    assert_eq!(brightness(&clip).len(), 75);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_clip_from_a_server_may_have_few_pictures() {
    let dir = scratch("clip-sparse");
    let film = dir.join("sparse.mkv");
    let picture = "color=gray:size=160x90:rate=1/3:duration=30";
    ffmpeg(&["-f", "lavfi", "-i", picture, "-c:v", "ffv1"], &film);
    let film = serve_film(film.to_str().unwrap(), Arrives::Whole);
    let clip = cut(&dir, "sparse-clip", Path::new(&film), &[], ["1", "11"], "");
    assert!(!brightness(&clip).is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_clip_of_a_recording_without_an_index_begins_where_it_says() {
    let dir = scratch("clip-ts");
    let numbered = numbered(&dir);
    let film = dir.join("air.ts");
    // One whole picture at the beginning and none after it.
    let coded = [
        "-an",
        "-sn",
        "-c:v",
        "libx264",
        "-qp",
        "8",
        "-g",
        "500",
        "-sc_threshold",
        "0",
    ];
    let even = ["-vf", "crop=320:180:0:0,format=yuv420p"];
    ffmpeg(
        &[&["-i", numbered.to_str().unwrap()][..], &coded, &even].concat(),
        &film,
    );
    let before = brightness(&film);
    let clip = brightness(&cut(&dir, "ts", &film, &[], ["6", "8"], ""));
    assert_eq!(clip.len(), 50);
    for (i, (level, _)) in clip.iter().enumerate() {
        assert!(level.abs_diff(before[150 + i].0) <= 3, "picture {i}: {level}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_clip_keeps_the_delay_of_the_sound_and_the_colours() {
    let dir = scratch("clip-sync");
    let film = dir.join("beep.mkv");
    let picture = "color=gray:size=160x90:rate=25:duration=10,format=yuv420p10le,\
                   setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc:range=tv";
    let sound = "aevalsrc='if(between(t,5,5.2),0.8*sin(2000*PI*t),0)|0':s=48000:d=10";
    ffmpeg(
        &[
            "-f", "lavfi", "-i", picture, "-f", "lavfi", "-i", sound, "-c:v", "ffv1", "-c:a", "flac",
        ],
        &film,
    );
    // Late sound is there from the start on, and early sound to the end.
    for (name, delay, ends, heard) in [
        ("none", "0", ["4", "7"], 1.0),
        ("late", "0.5", ["4", "7"], 1.5),
        ("late-start", "0.5", ["5.4", "7"], 0.1),
        ("early", "-0.5", ["4", "7"], 0.5),
        ("early-end", "-0.5", ["2", "4.6"], 2.5),
    ] {
        let delay = format!("engine.options.audio-delay=\"{delay}\"");
        let clip = cut(&dir, name, &film, &["--set", &delay], ends, "");
        let first = first_heard(&clip);
        assert!((first - heard).abs() < 0.05, "{name}: {first}");
    }
    let about = Command::new("ffprobe")
        .args(["-v", "error", "-select_streams", "v", "-of", "csv=p=0"])
        .args([
            "-show_entries",
            "stream=pix_fmt,color_transfer,color_primaries,color_space",
        ])
        .arg(dir.join("none.mp4"))
        .output()
        .unwrap();
    let about = String::from_utf8(about.stdout).unwrap();
    assert_eq!(about.trim(), "yuv420p10le,bt2020nc,smpte2084,bt2020");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_clip_has_captions_that_stand_at_the_top_alone() {
    let dir = scratch("clip-second");
    let film = numbered(&dir);
    let trace = dir.join("trace");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let wait = Duration::from_secs(20);
    let film = film.to_str().unwrap();
    let mut t = Term::spawn("second", true, &args(&[film]), Stdio::null(), &env);
    assert!(t.playing(wait));
    t.send(b" :sub off\r:sub2 eng\r:5\r");
    wait_for_trace(&trace, "seek ", 1);
    for (name, keys) in [("with", ""), ("without", "s")] {
        t.send(format!(":clip {}/{name}\r", dir.display()).as_bytes());
        t.see("the line at the top", |s| {
            let row = |a: &str, b: &str| s.iter().any(|r| r.contains(a) && r.contains(b));
            row("Start  0:04.000", "End  0:06.000") && row("IIIIIIII", "") && row("s subtitles", "subs en")
        });
        t.send(format!("{keys}\r").as_bytes());
        wait_for_trace(&trace, "say Saved", if name == "with" { 1 } else { 2 });
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(wait), Some(0));
    // The film is dark there.
    let white = |name: &str| {
        let raw = dir.join(format!("{name}.raw"));
        let args = ["-vf", "format=gray", "-frames:v", "1", "-f", "rawvideo"];
        let clip = dir.join(format!("{name}.mp4"));
        ffmpeg(&[&["-ss", "1", "-i", clip.to_str().unwrap()][..], &args].concat(), &raw);
        std::fs::read(raw).unwrap()[..320 * 40]
            .iter()
            .filter(|p| **p > 120)
            .count()
    };
    assert!(
        white("with") > 20 && white("without") == 0,
        "{} {}",
        white("with"),
        white("without")
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn music_with_a_cover_is_no_film_to_clip() {
    let dir = scratch("clip-cover");
    let music = dir.join("song.m4a");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=duration=20",
            "-f",
            "lavfi",
            "-i",
            "color=red:size=200x200:rate=1:duration=1",
            "-t",
            "20",
            "-c:v",
            "png",
            "-c:a",
            "aac",
            "-disposition:v:0",
            "attached_pic",
        ],
        &music,
    );
    let mut t = Term::spawn("cover", true, &args(&[music.to_str().unwrap()]), Stdio::null(), &[]);
    assert!(t.playing(Duration::from_secs(10)));
    t.send(b" c");
    t.sees("No film to clip");
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_clip_takes_the_captions_one_sees_of_a_file_with_several() {
    let dir = scratch("clip-several");
    let film = dir.join("film.mkv");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:size=320x180:rate=25:duration=4",
            "-c:v",
            "ffv1",
        ],
        &film,
    );
    let said = |name: &str, text: &str| {
        let file = dir.join(name);
        std::fs::write(&file, format!("1\n00:00:00,000 --> 00:00:04,000\n{text}\n")).unwrap();
        file
    };
    let (first, second) = (said("first.srt", "MM"), said("second.srt", "MMMM\nMMMM"));
    ffmpeg(
        &[
            "-i",
            first.to_str().unwrap(),
            "-i",
            second.to_str().unwrap(),
            "-map",
            "0",
            "-map",
            "1",
            "-c",
            "copy",
            "-f",
            "matroska",
        ],
        &dir.join("film.mks"),
    );
    let white = |name: &str, given: &[&str], keys: &str| {
        let trace = dir.join(format!("trace-{name}"));
        let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
        let given = args(&[given, &[film.to_str().unwrap()]].concat());
        let mut t = Term::spawn(name, true, &given, Stdio::null(), &env);
        assert!(t.playing(Duration::from_secs(20)));
        t.send(format!(" {keys}:clip {}/{name}\r\r", dir.display()).as_bytes());
        wait_for_trace(&trace, "say Saved", 1);
        t.send(b"q");
        assert_eq!(t.wait_exit(Duration::from_secs(10)), Some(0));
        let raw = dir.join(format!("{name}.raw"));
        let clip = dir.join(format!("{name}.mp4"));
        ffmpeg(
            &[
                "-i",
                clip.to_str().unwrap(),
                "-vf",
                "format=gray",
                "-frames:v",
                "1",
                "-f",
                "rawvideo",
            ],
            &raw,
        );
        std::fs::read(raw).unwrap().iter().filter(|p| **p > 120).count()
    };
    let (one, other) = (white("one", &[], ""), white("other", &[], "s"));
    assert!(one > 5 && other > one * 2, "{one} {other}");
    // Hidden over the film, they are still in a clip that says so.
    let hidden = ["--set", "engine.options.sub-visibility=\"no\""];
    assert_eq!(white("hidden", &hidden, ""), one);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_film_that_became_a_pipe_is_not_opened_again() {
    let dir = scratch("clip-pipe");
    let film = dir.join("film.mkv");
    std::fs::copy(clip(30), &film).unwrap();
    let list = dir.join("list.m3u");
    std::fs::write(&list, film.to_str().unwrap()).unwrap();
    // Typed or out of a list.
    for (name, source) in [("typed", &film), ("listed", &list)] {
        let _ = std::fs::remove_file(&film);
        std::fs::copy(clip(30), &film).unwrap();
        let trace = dir.join(format!("trace-{name}"));
        let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
        let mut t = Term::spawn(name, true, &args(&[source.to_str().unwrap()]), Stdio::null(), &env);
        assert!(t.playing(Duration::from_secs(20)));
        std::fs::remove_file(&film).unwrap();
        let pipe = std::ffi::CString::new(film.to_str().unwrap()).unwrap();
        // SAFETY: the name is NUL-terminated.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        t.send(format!(" :clip {}/{name}\r\r", dir.display()).as_bytes());
        t.sees("film.mkv may not be opened");
        t.send(b"q");
        assert_eq!(t.wait_exit(PATIENCE), Some(0));
        assert!(!dir.join(format!("{name}.mp4")).exists());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_clip_a_server_breaks_off_is_not_saved() {
    let dir = scratch("clip-broken");
    let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let film = serve_film(&clip(30), Arrives::Until(gone.clone()));
    let trace = dir.join("trace");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let mut t = Term::spawn("broken", true, &args(&[&film]), Stdio::null(), &env);
    assert!(t.playing(Duration::from_secs(20)));
    t.send(format!(" :5\rv:25\rv:clip {}/broken\r", dir.display()).as_bytes());
    t.sees("Enter save");
    gone.store(true, std::sync::atomic::Ordering::SeqCst);
    t.send(b"\r");
    t.sees("Not saved: ");
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    let files = std::fs::read_dir(&dir).unwrap().map(|f| f.unwrap().file_name());
    let left: Vec<_> = files.filter(|name| name.to_string_lossy().contains(".")).collect();
    assert!(left.is_empty(), "{left:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_clip_shows_both_ends_and_the_strip_at_once() {
    let mut t = paused("clip-first", &["--set", "ui.hide_after=60", &clip(30)], 120, 40);
    t.send(b":10\r");
    t.sees("0:10");
    t.send(b"c");
    t.see("three pictures", |_| {
        let out = t.output();
        ["i=4,", "i=5,", "i=6,"].iter().all(|id| out.contains(id))
    });
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
}

#[test]
fn a_film_ytdlp_found_in_a_list_can_be_cut() {
    let dir = scratch("clip-page");
    for page in ["watch", "episode"] {
        std::fs::write(dir.join(page), "<html>no media here</html>").unwrap();
    }
    let (base, _) = serve(dir.clone());
    let media = serve_film(&clip(30), Arrives::Whole);
    let (page, episode) = (format!("{base}/watch"), format!("{base}/episode"));
    let list = serde_json::json!({"_type": "playlist", "extractor": "x", "webpage_url": page,
        "entries": [{"_type": "url", "url": episode, "ie_key": "Generic", "title": "One"}]});
    let film = serde_json::json!({"extractor": "x", "webpage_url": episode, "title": "One", "ext": "mkv",
        "protocol": "http", "url": media});
    let (path, log) = ytdlp("clip-page", None);
    let says =
        format!("#!/bin/sh\ncase \"$*\" in */watch*) echo '{list}';; */episode*) echo '{film}';; *) exit 1;; esac\n");
    std::fs::write(log.with_file_name("yt-dlp"), says).unwrap();
    // With the limits of kinetty for yt-dlp, and with those of mpv.
    for (name, own) in [("page", &[][..]), ("own", &["--set", "engine.options.ytdl=\"yes\""])] {
        let trace = dir.join(format!("trace-{name}"));
        let env = [("PATH", path.as_str()), ("KINETTY_TRACE", trace.to_str().unwrap())];
        let given = [own, &[page.as_str()]].concat();
        let mut t = Term::spawn(name, true, &args(&given), Stdio::null(), &env);
        assert!(t.playing(Duration::from_secs(20)), "{}", t.output());
        t.send(format!(" :5\rv:7\rv:clip {}/{name}\r", dir.display()).as_bytes());
        t.see("three pictures", |_| {
            let out = t.output();
            ["i=4,", "i=5,", "i=6,"].iter().all(|id| out.contains(id))
        });
        t.send(b"\r");
        wait_for_trace(&trace, "say Saved", 1);
        t.send(b"q");
        assert_eq!(t.wait_exit(Duration::from_secs(10)), Some(0));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_clip_that_plays_is_not_where_the_film_was_left() {
    let dir = scratch("clip-place");
    let (session, result) = manifest(&dir, &clip(30), "", None);
    let mut t = Term::spawn(
        "place",
        true,
        &["--session", session.to_str().unwrap()],
        Stdio::null(),
        &[],
    );
    assert!(t.playing(Duration::from_secs(10)));
    t.send(b" :10\rv:12\rv:20\rc ");
    t.sees("Space stop");
    // A button that comes up beside everything stops nothing.
    t.send(b"\x1b[<0;2;1m");
    t.see("the clip goes on", |s| s.iter().any(|r| r.contains("Play  0:11")));
    // A window too small for the pictures has none.
    let before = t.output().len();
    t.resize(38, 10);
    t.see("no pictures", |_| {
        let out = &t.output()[before..];
        ["i=4,", "i=5,", "i=6,"]
            .iter()
            .all(|id| out.contains(&format!("a=d,d=I,{id}")))
    });
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
    let ended: serde_json::Value = serde_json::from_slice(&std::fs::read(result).unwrap()).unwrap();
    let place = ended["position"].as_f64().unwrap();
    assert!((place - 20.0).abs() < 0.2, "{ended}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_second_clip_shows_how_far_it_is_when_the_first_is_done() {
    let dir = scratch("clip-two");
    let film = dir.join("long.mkv");
    let part = dir.join("part.mkv");
    let noise = "testsrc2=size=1280x720:rate=25:duration=40";
    ffmpeg(&["-f", "lavfi", "-i", noise, "-c:v", "mpeg4", "-q:v", "3"], &part);
    // Long enough to be on its way for as long as the other one is announced.
    ffmpeg(
        &["-stream_loop", "7", "-i", part.to_str().unwrap(), "-c", "copy"],
        &film,
    );
    let trace = dir.join("trace");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let wait = Duration::from_secs(20);
    let mut t = Term::spawn("two", true, &args(&[film.to_str().unwrap()]), Stdio::null(), &env);
    assert!(t.playing(wait));
    let clip = |t: &mut Term, name: &str| t.send(format!(":clip {}/{name}\r\r", dir.display()).as_bytes());
    t.send(b" :0\rv:319\rv");
    clip(&mut t, "long");
    wait_for_trace(&trace, "say Saving", 1);
    t.send(b"v:0\rv:1\rv");
    t.send(format!(":clip {}/other\r\r", dir.display()).as_bytes());
    wait_for_trace(&trace, "say Saved", 1);
    wait_for_trace(&trace, "say Saving", 3);
    t.see("the long one again", |s| {
        s.iter().any(|r| r.contains("Saving") && r.contains("long.mp4"))
    });
    t.send(b"\x03");
    assert!(t.wait_exit(wait).is_some());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn leaving_waits_for_a_clip_and_leaves_nothing_of_one_given_up() {
    let dir = scratch("clip-quit");
    // Long enough to be caught in the middle.
    let film = dir.join("long.mkv");
    let part = dir.join("part.mkv");
    let noise = "testsrc2=size=1280x720:rate=25:duration=40";
    ffmpeg(&["-f", "lavfi", "-i", noise, "-c:v", "mpeg4", "-q:v", "3"], &part);
    // Long enough to be on its way for as long as the other one is announced.
    ffmpeg(
        &["-stream_loop", "7", "-i", part.to_str().unwrap(), "-c", "copy"],
        &film,
    );
    let wait = Duration::from_secs(60);
    for (name, leave) in [("whole", &b"q"[..]), ("none", b"q"), ("cut", b"\x03"), ("stay", b"q")] {
        let trace = dir.join(format!("trace-{name}"));
        let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
        let mut t = Term::spawn(name, true, &args(&[film.to_str().unwrap()]), Stdio::null(), &env);
        assert!(t.playing(wait));
        t.send(b" :0\rv:59\rv");
        t.send(format!(":clip {}/{name}\r\r", dir.display()).as_bytes());
        wait_for_trace(&trace, "say Saving", 1);
        t.see("how far it is", |s| s.iter().any(|r| r.contains('%')));
        t.send(leave);
        if name == "none" {
            t.sees("q leaves without it");
            t.send(b"q");
        }
        if name == "stay" {
            t.sees("Esc stays");
            // The film stands still, and no key but those two does anything.
            t.send(b" l:0\rq");
            assert!(t.wait_exit(wait).is_some());
            let told = std::fs::read_to_string(&trace).unwrap();
            assert_eq!(told.matches("cycle pause").count(), 1, "{told}");
        }
        assert!(t.wait_exit(wait).is_some());
        let whole = dir.join(format!("{name}.mp4"));
        assert_eq!(whole.exists(), name == "whole", "{name}");
        if name == "whole" {
            assert_eq!(brightness(&whole).len(), 59 * 25);
        }
    }
    assert_eq!(mp4s(&dir), ["whole.mp4"]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn whoever_stays_after_all_goes_on_with_the_film() {
    let dir = scratch("clip-stay");
    let film = dir.join("long.mkv");
    let noise = "testsrc2=size=1920x1080:rate=25:duration=120";
    ffmpeg(&["-f", "lavfi", "-i", noise, "-c:v", "mpeg4", "-q:v", "3"], &film);
    let trace = dir.join("trace");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let mut t = Term::spawn(
        "clip-stay-term",
        true,
        &args(&[film.to_str().unwrap()]),
        Stdio::null(),
        &env,
    );
    assert!(t.playing(Duration::from_secs(60)));
    t.send(format!(":0\rv:1:58\rv:clip {}/one\r\r", dir.display()).as_bytes());
    wait_for_trace(&trace, "say Saving", 1);
    t.send(b"q");
    t.see("the way out and the way back", |s| {
        s.iter().any(|r| r.contains("q leaves without it, Esc stays")) && s.iter().any(|r| r.contains("PAUSE"))
    });
    t.send(b"\x1b");
    t.see("the film again", |s| {
        s.iter().any(|r| r.contains("PLAY")) && !s.iter().any(|r| r.contains("q leaves"))
    });
    // The keys count again.
    t.send(b":vol 77\r");
    t.sees("vol 77");
    t.send(b"\x03");
    assert!(t.wait_exit(Duration::from_secs(60)).is_some());
    assert!(mp4s(&dir).is_empty());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_picture_is_saved_once_its_folder_is_there() {
    let dir = scratch("later");
    let mut t = paused("later-term", &[&clip(6)], 120, 40);
    let save = format!(":w {}/later/one.png\r", dir.display());
    t.send(save.as_bytes());
    t.sees("no folder");
    std::fs::create_dir(dir.join("later")).unwrap();
    t.send(save.as_bytes());
    wait_for_trace(&t.trace, "say Saved", 1);
    assert!(dir.join("later/one.png").exists());
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(20)), Some(0));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_caller_hears_the_last_word_of_whoever_leaves() {
    let dir = scratch("last-word");
    let film = dir.join("long.mkv");
    let noise = "testsrc2=size=1920x1080:rate=25:duration=120";
    ffmpeg(&["-f", "lavfi", "-i", noise, "-c:v", "mpeg4", "-q:v", "3"], &film);
    let (path, result) = manifest(&dir, film.to_str().unwrap(), "", None);
    let trace = dir.join("trace.txt");
    let env = [("KINETTY_TRACE", trace.to_str().unwrap())];
    let session = ["--session", path.to_str().unwrap()];
    let mut t = Term::spawn("last-word-term", true, &session, Stdio::null(), &env);
    assert!(t.playing(Duration::from_secs(60)));
    t.send(format!(" :0\rv:1:58\rv:clip {}/one\r\r", dir.display()).as_bytes());
    wait_for_trace(&trace, "say Saving", 1);
    t.send(b":next\r");
    t.sees("q leaves without it");
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(60)).is_some());
    let r: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&result).unwrap()).unwrap();
    assert_eq!(r["reason"], "quit", "{r}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_clip_replaces_a_file_only_for_the_key_that_says_so() {
    let dir = scratch("clip-over");
    std::fs::create_dir(dir.join("later")).unwrap();
    let mut t = paused("clip-over-term", &[&clip(6)], 120, 40);
    t.send(format!(":clip {}/later/one\r", dir.display()).as_bytes());
    t.sees("Esc back");
    std::fs::remove_dir(dir.join("later")).unwrap();
    t.send(b"!");
    t.sees("Not saved: no folder");
    std::fs::create_dir(dir.join("later")).unwrap();
    let file = dir.join("later/one.mp4");
    std::fs::write(&file, "mine").unwrap();
    t.send(b"\r");
    t.sees("(! replaces it)");
    assert_eq!(std::fs::read(&file).unwrap(), b"mine");
    t.send(b"!");
    wait_for_trace(&t.trace, "say Saved", 1);
    assert!(std::fs::metadata(&file).unwrap().len() > 1000);
    t.send(b"q");
    assert!(t.wait_exit(Duration::from_secs(20)).is_some());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_paste_that_is_too_long_is_left_out_and_said_so() {
    let mut t = paused("paste", &[&clip(6)], 120, 40);
    t.send(b":vol 5");
    t.send(b"\x1b[200~");
    t.send(&vec![b'q'; (1 << 20) + 5]);
    t.send(b"\x1b[201~");
    t.see("what was typed, and why nothing came after it", |s| {
        s.iter().any(|r| r.contains(":vol 5") && r.contains("over 1 MiB"))
    });
    // Only the long one goes, also right behind another.
    t.send(b"\x1b[200~5\x1b[201~");
    t.send(b"\x1b[200~");
    t.send(&vec![b'q'; (1 << 20) + 5]);
    t.send(b"\x1b[201~");
    t.see("both that were short enough", |s| {
        s.iter().any(|r| r.contains(":vol 55") && r.contains("over 1 MiB"))
    });
    t.send(b"\r");
    t.sees("vol 55");
    t.send(b"q");
    assert_eq!(t.wait_exit(Duration::from_secs(20)), Some(0));
}

#[test]
fn words_beside_the_timeline_are_not_part_of_it() {
    let film = clip(30);
    let options = ["--set", "ui.hide_after=60", "--set", "ui.controls=\"always\"", &film];
    let mut t = paused("beside", &options, 120, 40);
    let seeks = |t: &Term| {
        let log = std::fs::read_to_string(&t.trace).unwrap();
        log.lines().filter(|l| l.starts_with("seek ")).count()
    };
    t.send(b":10\r:vol 90\rMm");
    // The letter of a mark shows where the play head is.
    t.see("the volume and the mark", |s| {
        s[39].contains("vol 90") && s[38].contains("\u{2501}m\u{2500}")
    });
    let (before, pauses) = (seeks(&t), || {
        std::fs::read_to_string(&t.trace)
            .unwrap()
            .matches("cycle pause")
            .count()
    });
    let screen = t.screen();
    let at = |row: usize, text: &str| screen[row].split(text).next().unwrap().chars().count() + 2;
    let places = [(at(39, "vol 90"), 40), (at(37, "0:30"), 38), (at(37, "PAUSE"), 38)];
    let count = pauses();
    for (i, (col, row)) in places.into_iter().enumerate() {
        t.send(format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m").as_bytes());
        wait_for_trace(&t.trace, "cycle pause", count + i + 1);
        // Two clicks at one place would be a double one.
        t.send(b"\x1b[<35;5;5M");
    }
    assert_eq!(seeks(&t), before, "a click beside the line moved the film");
    // A near miss is meant for the line.
    t.send(b"\x1b[<0;70;40M\x1b[<0;70;40m");
    t.see("the film moves", |_| seeks(&t) > before);
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));

    // Without a wave the time under the pointer shares the row of the state.
    let options = ["--set", "ui.glyphs=\"ascii\"", "--set", "ui.hide_after=60", &film];
    let mut t = paused("tip", &options, 120, 40);
    t.send(b":14\r");
    t.see("the state", |s| s[37].contains("PAUSE  0:14"));
    t.send(b"\x1b[<35;62;39M");
    t.see("the time alone", |s| {
        s[37].contains(" 0:15 ") && !s[37].contains("PAUSE  0:14")
    });
    assert!(t.screen()[37].contains("Part A"), "{}", t.screen()[37]);
    // A mark shows the place on the line, which stays flat.
    assert_eq!(t.screen()[38].chars().nth(61), Some('o'), "{}", t.screen()[38]);
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
}

#[test]
fn a_wave_leaves_the_state_and_the_time_in_sight() {
    let film = clip(30);
    let options = ["--set", "ui.hide_after=60", &film];
    let mut t = paused("aside", &options, 120, 40);
    t.send(b":14\r");
    t.see("the state over the line", |s| s[37].contains("PAUSE  0:14"));
    // Right at the play head the time under the pointer has a row of its own.
    t.send(b"\x1b[<35;58;39M");
    t.see("both times, and the chapter under the line", |s| {
        s[36].contains(" 0:14 ") && s[37].contains("PAUSE  0:14") && s[39].contains("Part A")
    });
    t.send(b"\x1b[<35;5;5M");
    t.see("the state alone", |s| {
        !s[36].contains("0:14") && s[37].contains("PAUSE  0:14")
    });
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
}

#[test]
fn a_preview_goes_along_with_the_pointer() {
    let film = clip(30);
    let options = ["--set", "ui.hide_after=60", &film];
    let mut t = paused("along", &options, 120, 40);
    t.send(b"\x1b[<35;60;39M");
    assert!(t.wait_for("i=3,p=1", PATIENCE), "no preview at the first move");
    let (sent, moved) = (t.output().len(), |t: &Term| t.output().matches("a=p,i=3,p=1,").count());
    // One cell on it is the same moment, so nothing but the place changes.
    let before = moved(&t);
    t.send(b"\x1b[<35;61;39M");
    t.see("the picture moves", |_| moved(&t) > before);
    assert!(!t.output()[sent..].contains("a=d,d=I,i=3"));
    // Far from there it would show another scene.
    t.send(b"\x1b[<35;110;39M");
    t.see("the picture goes", |_| t.output()[sent..].contains("a=d,d=I,i=3"));
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
}

#[test]
fn without_colours_a_low_window_keeps_the_controls_beside_the_picture() {
    let mut t = Term::spawn(
        "low-plain",
        true,
        &args(&[&clip(30)]),
        Stdio::null(),
        &[("NO_COLOR", "1")],
    );
    assert!(t.playing(PATIENCE));
    t.send(b" ");
    t.sees("PAUSE");
    for (rows, free) in [(8, 3), (11, 3), (5, 1)] {
        let count = t.output().matches("a=T,").count();
        t.resize(80, rows);
        t.see("a picture above the controls", |_| {
            let out = t.output();
            let (_, height) = picture(&t);
            out.matches("a=T,").count() > count && height <= u32::from(rows - free) * 20
        });
    }
    t.send(b"q");
    assert_eq!(t.wait_exit(PATIENCE), Some(0));
}
