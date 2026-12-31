//! The controlling terminal: mode ownership, size, and the single writer.
//!
//! Media may arrive on stdin and stdout may be redirected by a caller, so the
//! player opens `/dev/tty` for everything it draws and reads.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::kitty::{self, Frame, FramePixels};
use crate::link::{Link, Plan};

/// Cells and pixels of the terminal window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub px_w: u32,
    pub px_h: u32,
}

impl Size {
    pub fn cell_w(&self) -> u32 {
        (self.px_w / u32::from(self.cols.max(1))).max(1)
    }
    pub fn cell_h(&self) -> u32 {
        (self.px_h / u32::from(self.rows.max(1))).max(1)
    }
}

pub fn no_color() -> bool {
    std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
}

pub fn size(tty: &impl AsRawFd) -> io::Result<Size> {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    // SAFETY: TIOCGWINSZ fills a winsize we own.
    if unsafe { libc::ioctl(tty.as_raw_fd(), libc::TIOCGWINSZ, &mut ws) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Size {
        cols: ws.ws_col,
        rows: ws.ws_row,
        px_w: u32::from(ws.ws_xpixel),
        px_h: u32::from(ws.ws_ypixel),
    })
}

pub fn open_tty() -> io::Result<File> {
    OpenOptions::new().read(true).write(true).open("/dev/tty")
}

// A fresh open keeps O_NONBLOCK off the input and probe descriptors.
fn output_tty() -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open("/dev/tty")
}

/// Stop the whole job, so a script that started the player hands the prompt
/// back too; returns once a shell continues it. With no shell to do that the
/// kernel ignores the request, where SIGSTOP would hang the window for good.
pub fn stop_job() {
    // SAFETY: plain signals. The group's copy is ignored here, because another
    // thread could take it after this one is drawing again; the raised copy
    // stops the process before `raise` returns.
    unsafe {
        let before = libc::signal(libc::SIGTSTP, libc::SIG_IGN);
        libc::kill(0, libc::SIGTSTP);
        libc::signal(libc::SIGTSTP, before);
        libc::raise(libc::SIGTSTP);
    }
}

/// Whether the shell has put another job in front of this one.
pub fn in_background(tty: &File) -> bool {
    // SAFETY: both calls only read process group ids.
    let (front, own) = unsafe { (libc::tcgetpgrp(tty.as_raw_fd()), libc::getpgrp()) };
    front > 0 && front != own
}

/// Whether the terminal has been closed.
pub fn hung_up(tty: &File) -> bool {
    let mut fd = libc::pollfd {
        fd: tty.as_raw_fd(),
        events: 0,
        revents: 0,
    };
    // SAFETY: one valid pollfd, no wait.
    unsafe { libc::poll(&mut fd, 1, 0) > 0 && fd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 }
}

/// Let a player that ends in the background touch the terminal modes and its
/// input without being stopped again.
pub fn ignore_background_stops() {
    // SAFETY: plain signal dispositions.
    unsafe {
        libc::signal(libc::SIGTTOU, libc::SIG_IGN);
        libc::signal(libc::SIGTTIN, libc::SIG_IGN);
    }
}

const ENTER: &[u8] = b"\x1b[?1049h\x1b[?25l\x1b[?1003h\x1b[?1006h\x1b[?2004h\x1b[2J";
const LEAVE: &[u8] = b"\x1b[?2004l\x1b[?1006l\x1b[?1003l\x1b[?1000l\x1b[0m\x1b[2J\x1b[?25h\x1b[?1049l";

/// Signals the player answers itself. [`Session::enter`] asks for them, so a
/// signal can never end the process while the terminal is still taken.
pub struct Signals {
    pub end: Arc<AtomicBool>,
    /// Has a byte to read when the window changed its size.
    pub resized: UnixStream,
}

impl Signals {
    pub fn install() -> io::Result<Self> {
        use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM, SIGWINCH};
        let (resized, tell) = UnixStream::pair()?;
        let signals = Signals {
            end: Arc::default(),
            resized,
        };
        for sig in [SIGTERM, SIGINT, SIGHUP, SIGQUIT] {
            signal_hook::flag::register(sig, signals.end.clone())?;
        }
        signal_hook::low_level::pipe::register(SIGWINCH, tell)?;
        Ok(signals)
    }
}

/// While this lives, what libraries print to the terminal goes nowhere: audio
/// and graphics drivers write their own warnings to stderr, which would scroll
/// the screen under the player. A stderr that leads elsewhere is left alone.
pub struct QuietStderr(Option<OwnedFd>);

impl QuietStderr {
    pub fn new() -> Self {
        // SAFETY: isatty and fcntl only inspect or copy the descriptor.
        let kept = unsafe {
            if libc::isatty(libc::STDERR_FILENO) != 1 {
                return QuietStderr(None);
            }
            libc::fcntl(libc::STDERR_FILENO, libc::F_DUPFD_CLOEXEC, 3)
        };
        if kept < 0 {
            return QuietStderr(None);
        }
        // SAFETY: the copy is open, and ours alone.
        let kept = unsafe { OwnedFd::from_raw_fd(kept) };
        let Ok(null) = OpenOptions::new().write(true).open("/dev/null") else {
            return QuietStderr(None);
        };
        // SAFETY: both descriptors are open.
        unsafe {
            libc::dup2(null.as_raw_fd(), libc::STDERR_FILENO);
            QuietStderr(Some(kept))
        }
    }
}

impl Drop for QuietStderr {
    fn drop(&mut self) {
        if let Some(kept) = &self.0 {
            // SAFETY: both descriptors are open.
            unsafe { libc::dup2(kept.as_raw_fd(), libc::STDERR_FILENO) };
        }
    }
}

/// Raw mode, and once the writer has something to show the alternate screen
/// with a hidden cursor, mouse and paste reporting. Dropping it restores the
/// saved termios and every mode that was set.
pub struct Session {
    tty: File,
    saved: libc::termios,
    /// Shared with [`Rescue`], which must leave a shell in front alone.
    active: Arc<AtomicBool>,
    /// Whether the player has the screen or the shell still does.
    taken: Arc<AtomicBool>,
    /// Suspended while it had the screen.
    left: bool,
}

impl Session {
    pub fn enter(_: &Signals) -> io::Result<Self> {
        let tty = output_tty()?;
        let mut saved: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: tcgetattr fills a termios we own.
        if unsafe { libc::tcgetattr(tty.as_raw_fd(), &mut saved) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut session = Session {
            tty,
            saved,
            active: Default::default(),
            taken: Arc::default(),
            left: false,
        };
        session.resume()?;
        Ok(session)
    }

    /// Whether the player's screen has replaced the shell's.
    pub fn taken(&self) -> bool {
        self.taken.load(Ordering::SeqCst)
    }

    fn raw(&self) -> io::Result<()> {
        let mut raw = self.saved;
        // SAFETY: cfmakeraw edits the struct in place.
        unsafe { libc::cfmakeraw(&mut raw) };
        // SAFETY: valid fd and termios.
        if unsafe { libc::tcsetattr(self.tty.as_raw_fd(), libc::TCSANOW, &raw) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn resume(&mut self) -> io::Result<()> {
        self.raw()?;
        self.active.store(true, Ordering::SeqCst);
        if !std::mem::take(&mut self.left) {
            return Ok(());
        }
        self.taken.store(true, Ordering::SeqCst);
        // Another job may be filling the terminal at this moment.
        write_within(&self.tty, ENTER, Duration::from_secs(2))
    }

    /// Give the terminal back, as on exit, but keep the session for resume.
    /// When the terminal takes no output the session stays as it is.
    pub fn suspend(&mut self) -> io::Result<()> {
        if !self.active.load(Ordering::SeqCst) {
            return Ok(());
        }
        if self.taken() {
            let mut out = Vec::new();
            kitty::delete_all(&mut out, &crate::render::IMAGE_IDS);
            out.extend_from_slice(LEAVE);
            write_within(&self.tty, &out, Duration::from_millis(500))?;
            self.taken.store(false, Ordering::SeqCst);
            self.left = true;
        }
        self.active.store(false, Ordering::SeqCst);
        self.restore()
    }

    /// A second hold on the same terminal, for [`Rescue`].
    fn copy(&self) -> io::Result<Self> {
        Ok(Session {
            tty: self.tty.try_clone()?,
            saved: self.saved,
            active: self.active.clone(),
            taken: self.taken.clone(),
            left: false,
        })
    }

    /// The exact modes saved at entry.
    fn restore(&self) -> io::Result<()> {
        // SAFETY: valid fd and termios.
        if unsafe { libc::tcsetattr(self.tty.as_raw_fd(), libc::TCSANOW, &self.saved) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// How long everything may take to close. A file that never answers keeps mpv
/// waiting inside a call that nothing can end. A terminal that takes no output
/// needs two seconds of this, and one that is slow to answer three and a half.
const CLOSING: Duration = Duration::from_secs(5);
/// How long the player may leave a request to end unanswered.
const UNANSWERED: Duration = Duration::from_secs(5);
const LOOK_ROUND: Duration = Duration::from_millis(250);

/// The moment somebody pressed Ctrl-C, until the player has seen it.
#[derive(Clone, Default)]
pub struct Asked(Arc<Mutex<Option<Instant>>>);

impl Asked {
    fn at(&self) -> std::sync::MutexGuard<'_, Option<Instant>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn ask(&self) {
        self.at().get_or_insert_with(Instant::now);
    }

    pub fn seen(&self) {
        *self.at() = None;
    }
}

/// How long the disk may take for what is left to write then.
const DISK: Duration = Duration::from_secs(1);

/// What a player that mpv does not let go leaves behind.
pub struct Farewell {
    pub code: i32,
    pub news: Vec<String>,
    /// What still has to be written. Returns what went wrong with it.
    pub rest: Box<dyn FnOnce() -> Vec<String> + Send>,
}

impl Farewell {
    /// The news come first: the disk may be what holds the player. Returns the
    /// exit code.
    fn say(self, limit: Duration, mut tell: impl FnMut(&str)) -> i32 {
        self.news.iter().for_each(|line| tell(line));
        let (tx, rx) = mpsc::channel();
        let rest = self.rest;
        let writes = std::thread::Builder::new()
            .name("farewell".into())
            .spawn(move || drop(tx.send(rest())));
        match writes.map(|_| rx.recv_timeout(limit)) {
            Ok(Ok(news)) => news.iter().for_each(|line| tell(line)),
            _ => tell("the disk does not answer"),
        }
        self.code
    }
}

/// Ends the process when mpv holds the thread that should. The terminal comes
/// back first, then `last` runs. It watches from the start: mpv can stop
/// answering at any time, not only while it closes.
pub struct Rescue {
    closing: Sender<()>,
    pub asked: Asked,
}

impl Rescue {
    pub fn start(
        session: &Session,
        writer: &Writer,
        signals: &Signals,
        quiet: &QuietStderr,
        last: impl FnOnce() -> Farewell + Send + 'static,
    ) -> io::Result<Self> {
        // Dropped after a normal end it would clear the screen the shell has back.
        let session = std::mem::ManuallyDrop::new(session.copy()?);
        let (slots, end) = (writer.slots.clone(), signals.end.clone());
        let cancel = writer.cancel.try_clone()?;
        // stderr is silent, and the terminal may take nothing more.
        let news = quiet.0.is_some().then(|| session.tty.try_clone()).transpose()?;
        let (closing, rx) = mpsc::channel::<()>();
        let rescue = Rescue {
            closing,
            asked: Asked::default(),
        };
        let asked = rescue.asked.clone();
        std::thread::Builder::new().name("rescue".into()).spawn(move || {
            let (mut closes, mut signal) = (None, None);
            loop {
                match rx.recv_timeout(LOOK_ROUND) {
                    Ok(()) => closes = Some(Instant::now()),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                // The player takes the flag down when it has seen it.
                signal = signal
                    .or_else(|| Some(Instant::now()))
                    .filter(|_| end.load(Ordering::SeqCst));
                let late = |since: Option<Instant>, limit| since.is_some_and(|t| t.elapsed() >= limit);
                if match closes {
                    Some(_) => late(closes, CLOSING),
                    None => late(signal, UNANSWERED) || late(*asked.at(), UNANSWERED),
                } {
                    break;
                }
            }
            crate::text::trace("mpv did not let go; leaving without it");
            slots.held.store(true, Ordering::SeqCst);
            slots.settle(Instant::now(), || hung_up(&session.tty));
            slots.cut(&cancel);
            // Ends a picture that was cut short.
            let _ = write_within(&session.tty, b"\x1b\\", Duration::from_millis(200));
            // Restores the modes even when the screen takes no more output.
            drop(std::mem::ManuallyDrop::into_inner(session));
            kitty::release();
            let code = last().say(DISK, |line| match &news {
                Some(tty) => {
                    let line = crate::text::complaint(line);
                    let _ = write_within(tty, line.as_bytes(), Duration::from_millis(200));
                }
                None => crate::text::complain(line),
            });
            // `exit` would wait for the read that never ends.
            // SAFETY: ends the process at once; nothing is left to write.
            unsafe { libc::_exit(code) }
        })?;
        Ok(rescue)
    }

    /// The player is on its way out.
    pub fn closing(&self) {
        let _ = self.closing.send(());
    }
}

/// Write everything to a non-blocking terminal, or give up after `limit`.
fn write_within(mut tty: &File, mut data: &[u8], limit: Duration) -> io::Result<()> {
    let deadline = std::time::Instant::now() + limit;
    while !data.is_empty() {
        match tty.write(data) {
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                let mut fd = libc::pollfd {
                    fd: tty.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                };
                // SAFETY: one valid pollfd for the duration of the call.
                if left.is_zero() || unsafe { libc::poll(&mut fd, 1, left.as_millis() as i32 + 1) } == 0 {
                    return Err(e);
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

impl Drop for Session {
    fn drop(&mut self) {
        let Err(e) = self.suspend() else { return };
        // The screen could not be reset; the modes still can.
        let modes = if self.active.swap(false, Ordering::SeqCst) {
            self.restore()
        } else {
            Ok(())
        };
        // stderr may be the same stalled tty, so do not write to it.
        if e.kind() == io::ErrorKind::WouldBlock {
            crate::text::trace("terminal output blocked during screen reset");
        } else {
            crate::text::complain(&format!("could not restore the terminal: {}", modes.err().unwrap_or(e)));
        }
    }
}

/// Output for the writer thread. Frames are coalesced: only the newest
/// waiting frame is drawn, older ones are released.
pub enum Out {
    Text(Vec<u8>),
    /// A frame slot was filled.
    Wake,
    /// Take the screen, picture or not.
    Show,
    /// Wait until everything before it is on the terminal.
    Sync(Sender<()>),
    /// Nothing more follows, whoever still holds a sender.
    End,
}

/// One slot per picture role. A new frame replaces the waiting one, so a
/// slow terminal holds at most one frame per role, never a queue of them.
#[derive(Default)]
struct Slots {
    video: Mutex<Option<Frame>>,
    /// The film is off the screen.
    no_film: AtomicBool,
    /// Pictures that stand still, by their image id.
    stills: Mutex<Vec<Frame>>,
    woken: AtomicBool,
    held: AtomicBool,
    /// The writer is to stop in the middle of whatever it writes, and whether
    /// it writes at this moment.
    cut: AtomicBool,
    writes: AtomicBool,
    spare: Mutex<Option<Vec<u8>>>,
    write_us: AtomicU64,
    last_write_us: AtomicU64,
    written: AtomicU64,
    replaced: AtomicU64,
    link: Mutex<Link>,
    /// Wakes the renderer, which may have a better picture for a film that
    /// stands still.
    still: Mutex<Option<Arc<crate::mpv::UpdateSignal>>>,
}

impl Slots {
    /// Stop the writer wherever it is, so that somebody else may write.
    fn cut(&self, cancel: &UnixStream) {
        self.cut.store(true, Ordering::SeqCst);
        let _ = cancel.shutdown(std::net::Shutdown::Both);
        // One write to a terminal that takes it is over in no time.
        let start = Instant::now();
        while self.writes.load(Ordering::SeqCst) && start.elapsed() < Duration::from_millis(200) {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Wait for the answers on their way.
    fn settle(&self, start: Instant, gone: impl Fn() -> bool) {
        while !gone() {
            {
                let link = self.link();
                let limit = match link.heard() {
                    None => SILENT,
                    Some(_) if link.half_read() => HALF_READ,
                    Some(_) => SETTLED,
                };
                if link.quiet() || start.elapsed() >= limit {
                    return;
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn recycle(&self, bytes: Vec<u8>) {
        *self.spare.lock().unwrap_or_else(|e| e.into_inner()) = Some(bytes);
    }

    fn link(&self) -> std::sync::MutexGuard<'_, Link> {
        self.link.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The frames to write now, and whether one has to wait for the link. Those
    /// that stand still can also `wait_for_film`; each of them is sent only once.
    fn take(&self, free: bool, wait_for_film: bool) -> (Vec<Frame>, bool) {
        self.woken.store(false, Ordering::SeqCst);
        let mut video = self.video.lock().unwrap_or_else(|e| e.into_inner());
        let mut stills = self.stills.lock().unwrap_or_else(|e| e.into_inner());
        if self.no_film.load(Ordering::SeqCst) {
            *video = None;
        }
        if wait_for_film && video.is_none() {
            return (Vec::new(), false);
        }
        if !free {
            return (Vec::new(), video.is_some() || !stills.is_empty());
        }
        (video.take().into_iter().chain(stills.drain(..)).collect(), false)
    }
}

/// Hands frames to the writer without queueing them.
#[derive(Clone)]
pub struct FrameSender {
    slots: Arc<Slots>,
    tx: Sender<Out>,
}

impl FrameSender {
    /// Only fully overwritten direct video frames can reuse this storage.
    pub fn video_buffer(&self, len: usize) -> Vec<u8> {
        let spare = self.slots.spare.lock().unwrap_or_else(|e| e.into_inner()).take();
        spare.filter(|b| b.len() == len).unwrap_or_else(|| vec![0; len])
    }

    /// How long before its time a picture has to be put.
    pub fn lead(&self) -> Duration {
        let written = || Duration::from_micros(self.slots.last_write_us.load(Ordering::Relaxed));
        self.slots.link().lead().unwrap_or_else(written)
    }

    /// The film has a new picture.
    pub fn film(&self, now: Instant) {
        self.slots.link().frame(now);
    }

    /// Without a new picture for this long, the film stands still.
    pub fn standing(&self) -> Duration {
        self.slots.link().standing()
    }

    /// Whether a picture has arrived, and with it what the link carries.
    pub fn arrived(&self) -> bool {
        self.slots.link().arrived()
    }

    /// Who to wake when the way is clear and the film stands still.
    pub fn wake(&self, renderer: Arc<crate::mpv::UpdateSignal>) {
        *self.slots.still.lock().unwrap_or_else(|e| e.into_inner()) = Some(renderer);
    }

    /// Whether nothing is on its way.
    pub fn quiet(&self) -> bool {
        self.slots.link().quiet()
    }

    /// How a picture shown at this size is to be sent inline.
    pub fn plan(&self, width: u32, height: u32, moving: bool) -> Plan {
        let now = Instant::now();
        let (plan, reasons) = {
            let mut link = self.slots.link();
            let (plan, changed) = link.plan(width, height, moving, now);
            (plan, changed.then(|| link.reasons(now)))
        };
        if let Some(reasons) = reasons {
            crate::text::trace(&reasons);
        }
        plan
    }

    /// The terminal answered the query with this id.
    pub fn read(&self, id: u32, now: Instant) {
        let (arrived, stands) = {
            let mut link = self.slots.link();
            (link.read(id, now), link.stands(now))
        };
        if arrived {
            let _ = self.tx.send(Out::Wake);
            let still = self.slots.still.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(renderer) = still.as_ref().filter(|_| stands) {
                renderer.notify();
            }
        }
    }

    /// Replace the waiting frame of this role. False once the writer is gone.
    pub fn put(&self, frame: Frame) -> bool {
        if frame.films() {
            let old = self
                .slots
                .video
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .replace(frame);
            if let Some(old) = old {
                if let FramePixels::Bytes(b) = old.pixels {
                    self.slots.recycle(b);
                }
                self.slots.replaced.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            let mut stills = self.slots.stills.lock().unwrap_or_else(|e| e.into_inner());
            stills.retain(|f| f.image_id != frame.image_id);
            stills.push(frame);
        }
        if !self.slots.woken.swap(true, Ordering::SeqCst) {
            return self.tx.send(Out::Wake).is_ok();
        }
        true
    }
}

// Only wait for writable space after a short write. Shutdown wakes a blocked
// poll even if the terminal has stopped consuming graphics altogether.
struct Output {
    tty: File,
    cancel: UnixStream,
    slots: Arc<Slots>,
}

impl Write for Output {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        loop {
            if self.slots.cut.load(Ordering::SeqCst) {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "terminal output stopped"));
            }
            match self.tty.write(data) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                result => return result,
            }
            let mut fds = [
                libc::pollfd {
                    fd: self.tty.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.cancel.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: both owned descriptors and the array live through poll.
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, -1) } < 0 {
                return Err(io::Error::last_os_error());
            }
            if fds[1].revents != 0 || fds[0].revents & libc::POLLOUT == 0 {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "terminal output stopped"));
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.tty.flush()
    }
}

pub struct Writer {
    cancel: UnixStream,
    tx: Sender<Out>,
    slots: Arc<Slots>,
    handle: Option<JoinHandle<()>>,
    /// The terminal took no output when somebody last waited for it.
    stuck: AtomicBool,
}

impl Writer {
    /// The writer takes the screen for `session` along with the first picture.
    pub fn spawn(session: &Session, link: Link) -> io::Result<Self> {
        let (cancel, wake) = UnixStream::pair()?;
        let (tx, rx) = mpsc::channel();
        let slots = Arc::new(Slots {
            link: Mutex::new(link),
            ..Slots::default()
        });
        let tty = Output {
            tty: output_tty()?,
            cancel: wake,
            slots: slots.clone(),
        };
        let (theirs, taken) = (slots.clone(), session.taken.clone());
        let handle = std::thread::Builder::new().name("tty-writer".into()).spawn(move || {
            write_loop(tty, rx, &theirs, &taken);
            // Only now has its last buffer gone.
            theirs.writes.store(false, Ordering::SeqCst);
        })?;
        Ok(Writer {
            cancel,
            tx,
            slots,
            handle: Some(handle),
            stuck: AtomicBool::new(false),
        })
    }

    pub fn video_counts(&self) -> (u64, u64, u64) {
        (
            self.slots.written.load(Ordering::Relaxed),
            self.slots.replaced.load(Ordering::Relaxed),
            self.slots.write_us.load(Ordering::Relaxed),
        )
    }

    /// The reliable path, for text and control.
    pub fn sender(&self) -> Sender<Out> {
        self.tx.clone()
    }

    pub fn frames(&self) -> FrameSender {
        FrameSender {
            slots: self.slots.clone(),
            tx: self.tx.clone(),
        }
    }

    /// Move a picture that stands still. One that still waits to be drawn is
    /// drawn there.
    pub fn place(&self, id: u32, place: kitty::Placement, z: i32) {
        let mut stills = self.slots.stills.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(waiting) = stills.iter_mut().find(|f| f.image_id == id) {
            waiting.place = place;
            return;
        }
        drop(stills);
        let mut out = Vec::new();
        kitty::place_image(&mut out, id, place, z);
        let _ = self.tx.send(Out::Text(out));
    }

    /// Take pictures that stand still off the screen, and any still waiting to
    /// be drawn with them: the text path overtakes the pictures.
    pub fn remove(&self, ids: &[u32]) {
        let mut stills = self.slots.stills.lock().unwrap_or_else(|e| e.into_inner());
        stills.retain(|f| !ids.contains(&f.image_id));
        drop(stills);
        let mut out = Vec::new();
        ids.iter().for_each(|id| kitty::delete_image(&mut out, *id));
        let _ = self.tx.send(Out::Text(out));
    }

    /// Whether the film is on the screen. The renderer may have a picture on
    /// its way that nobody wants any more.
    pub fn film(&self, shown: bool) {
        if self.slots.no_film.swap(!shown, Ordering::SeqCst) == shown {
            let _ = self.tx.send(Out::Wake);
        }
    }

    /// Drop output instead of writing it while the shell has the screen. True
    /// once nothing is on its way; a terminal that takes none says false.
    pub fn hold(&self) -> bool {
        self.slots.held.store(true, Ordering::SeqCst);
        self.sync()
    }

    /// Write again.
    pub fn release(&self) {
        self.slots.held.store(false, Ordering::SeqCst);
    }

    /// Whether pictures go out as PNG.
    pub fn compresses(&self) -> bool {
        self.slots.link().png
    }

    /// What the way to the terminal carries, in bytes a second, and the
    /// seconds there and back.
    pub fn link(&self) -> Option<(f64, f64)> {
        let link = self.slots.link();
        Some((link.rate(Instant::now())?, link.trip()))
    }

    /// Wait until the terminal has answered for every picture, so that no
    /// answer reaches the shell. A picture that waits for the link stays unsent.
    pub fn settle(&self, tty: &File) {
        let start = Instant::now();
        *self.slots.video.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.slots.stills.lock().unwrap_or_else(|e| e.into_inner()).clear();
        // One in the writer's hands goes out first, and is answered too.
        if self.sync() {
            self.slots.settle(start, || hung_up(tty));
        }
        self.slots.link().forget();
    }

    /// Block until queued output has been written, or for two seconds.
    pub fn sync(&self) -> bool {
        let (tx, rx) = mpsc::channel();
        let done = self.tx.send(Out::Sync(tx)).is_ok() && rx.recv_timeout(Duration::from_secs(2)).is_ok();
        self.stuck.store(!done, Ordering::SeqCst);
        done
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // One that took nothing a moment ago gets no second chance.
        if !self.stuck.load(Ordering::SeqCst) {
            self.sync();
        }
        let _ = self.cancel.shutdown(std::net::Shutdown::Both);
        if let Some(h) = self.handle.take() {
            let _ = self.tx.send(Out::End);
            let _ = h.join();
        }
    }
}

/// How long the shell may have to wait for the last answers, from a terminal
/// that is in the middle of a picture, and from one that never answered.
const SETTLED: Duration = Duration::from_millis(2500);
const HALF_READ: Duration = Duration::from_millis(3500);
const SILENT: Duration = Duration::from_millis(1500);
/// How soon a picture that waits for the link looks at it again. An answer
/// comes sooner; this is for the one that never does.
const LOOK: Duration = Duration::from_millis(250);

/// The ids of images currently placed, alternating so the old frame stays
/// until the new one is down.
struct Shown {
    video: Option<u32>,
}

fn write_loop(tty: Output, rx: Receiver<Out>, slots: &Slots, taken: &AtomicBool) {
    let mut shown = Shown { video: None };
    let mut tty = io::BufWriter::with_capacity(1 << 16, tty);
    let mut buf = Vec::new();
    let mut encoder = crate::png::Encoder::new();
    let mut waits = false;
    loop {
        let first = if waits {
            rx.recv_timeout(LOOK)
        } else {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        let first = match first {
            Ok(m) => m,
            Err(RecvTimeoutError::Timeout) => Out::Wake,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let mut syncs = Vec::new();
        let mut last = false;
        let mut show = false;
        let mut handle = |m: Out, buf: &mut Vec<u8>| match m {
            Out::End => last = true,
            Out::Text(t) => buf.extend_from_slice(&t),
            Out::Wake => {}
            Out::Show => show = true,
            Out::Sync(s) => syncs.push(s),
        };
        handle(first, &mut buf);
        while let Ok(m) = rx.try_recv() {
            handle(m, &mut buf);
        }
        let held = slots.held.load(Ordering::SeqCst);
        let free = held || slots.link().free(Instant::now());
        // Until there is something to see, the shell keeps its screen and what
        // was drawn waits here.
        let enter = !taken.load(Ordering::SeqCst);
        let mut frames;
        (frames, waits) = slots.take(free, enter && !show && !held);
        if held {
            frames.clear();
            buf.clear();
            show = false;
        }
        if enter && !show && !frames.iter().any(Frame::films) {
            for s in syncs {
                let _ = s.send(());
            }
            if last {
                return;
            }
            continue;
        }
        if slots.no_film.load(Ordering::SeqCst)
            && let Some(old) = shown.video.take()
        {
            kitty::delete_image(&mut buf, old);
        }
        let start = Instant::now();
        slots.writes.store(true, Ordering::SeqCst);
        let written = (|| -> io::Result<()> {
            if enter {
                taken.store(true, Ordering::SeqCst);
                tty.write_all(ENTER)?;
            }
            for f in &mut frames {
                let video = f.films();
                let mut encoded = None;
                if f.stretch.is_some() || f.png.unwrap_or_else(|| slots.link().png) {
                    let start = Instant::now();
                    if let Some(raw) = f.compress(&mut encoder) {
                        encoded = Some((u64::from(f.width) * u64::from(f.height), start.elapsed()));
                        if video {
                            slots.recycle(raw);
                        }
                    }
                }
                // Pick the spare ID here, after the slot has coalesced frames.
                // Alternating on the render thread could reuse the visible ID.
                if video {
                    let [a, b] = crate::render::VIDEO_IDS;
                    f.image_id = if shown.video == Some(a) { b } else { a };
                }
                tty.write_all(&buf)?;
                buf.clear();
                let marks = match f.pixels {
                    FramePixels::Bytes(_) | FramePixels::Png(_) => {
                        slots.link().send(Instant::now(), f.size(), encoded, video)
                    }
                    _ => None,
                };
                if let Some([before, _]) = marks {
                    kitty::mark(&mut tty, before)?;
                }
                f.encode(&mut tty)?;
                if let Some([_, after]) = marks {
                    kitty::mark(&mut tty, after)?;
                }
                if video && let Some(old) = shown.video.replace(f.image_id) {
                    kitty::delete_image(&mut buf, old);
                }
            }
            tty.write_all(&buf)?;
            buf.clear();
            tty.flush()
        })();
        if written.is_err() {
            return;
        }
        slots.writes.store(false, Ordering::SeqCst);
        for frame in frames {
            if frame.films() {
                let took = start.elapsed().as_micros() as u64;
                slots.write_us.fetch_add(took, Ordering::Relaxed);
                slots.last_write_us.store(took, Ordering::Relaxed);
                slots.written.fetch_add(1, Ordering::Relaxed);
                if let FramePixels::Bytes(b) = frame.pixels {
                    slots.recycle(b);
                    continue;
                }
            }
            frame.sent();
        }
        for s in syncs {
            let _ = s.send(());
        }
        if last {
            return;
        }
    }
}

/// A `Write` that hands ratatui's output to the writer thread in one piece
/// per flush, so text never splits a graphics sequence.
pub struct TextSink {
    clear_text: bool,
    tx: Sender<Out>,
    buf: Vec<u8>,
}

impl TextSink {
    pub fn new(tx: Sender<Out>) -> Self {
        TextSink {
            tx,
            buf: Vec::new(),
            clear_text: false,
        }
    }
}

impl Write for TextSink {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.buf.is_empty() && !data.is_empty() {
            self.buf.extend_from_slice(b"\x1b[?2026h");
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        // Ratatui flushes ED 2 separately on resize (twice on shrink).
        // Kitty also removes images on ED 2. Erase only the text rows and
        // present them together with the next overlay in one update.
        if self.buf == b"\x1b[?2026h\x1b[2J" {
            self.buf.clear();
            self.clear_text = true;
            return Ok(());
        }
        if !self.buf.is_empty() {
            self.buf.extend_from_slice(b"\x1b[?2026l");
            let mut chunk = std::mem::take(&mut self.buf);
            if std::mem::take(&mut self.clear_text) {
                let (_, rows) = crossterm::terminal::size()?;
                let mut overlay = b"\x1b[?2026h\x1b[H".to_vec();
                for _ in 0..rows {
                    overlay.extend_from_slice(b"\x1b[2K\x1b[B");
                }
                overlay.extend_from_slice(b"\x1b[H");
                overlay.extend_from_slice(&chunk[b"\x1b[?2026h".len()..]);
                chunk = overlay;
            }
            self.tx
                .send(Out::Text(chunk))
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "writer stopped"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kitty::Placement;

    #[test]
    fn a_disk_that_does_not_answer_holds_no_news() {
        let farewell = |rest: Box<dyn FnOnce() -> Vec<String> + Send>| {
            let mut told = Vec::new();
            let news = vec!["shot.png".into()];
            let farewell = Farewell { code: 3, news, rest };
            let code = farewell.say(Duration::from_millis(100), |line| told.push(line.to_owned()));
            (code, told.join(", "))
        };
        let gone = farewell(Box::new(|| {
            std::thread::sleep(Duration::from_secs(60));
            Vec::new()
        }));
        assert_eq!(gone, (3, "shot.png, the disk does not answer".into()));
        let full = farewell(Box::new(|| vec!["no space".into()]));
        assert_eq!(full, (3, "shot.png, no space".into()));
    }

    fn frame(z: i32, tag: u8) -> Frame {
        Frame {
            width: 1,
            height: 1,
            pixels: FramePixels::Bytes(vec![tag; 4]),
            place: Placement::default(),
            stretch: None,
            png: None,
            z,
            image_id: if z < 0 { 1 } else { 3 },
            transient: false,
        }
    }

    #[test]
    fn a_preview_still_waiting_goes_with_the_one_on_screen() {
        let (tx, rx) = mpsc::channel();
        let slots = Arc::new(Slots::default());
        let writer = Writer {
            cancel: UnixStream::pair().unwrap().0,
            tx,
            slots: slots.clone(),
            handle: None,
            stuck: AtomicBool::new(false),
        };
        assert!(writer.frames().put(frame(-5, 1)));
        assert!(writer.frames().put(frame(10, 2)));
        writer.remove(&[crate::render::THUMB_ID]);
        // The writer puts text first, so a preview left here would come back.
        let (left, _) = slots.take(true, false);
        assert_eq!(left.iter().map(|f| f.z).collect::<Vec<_>>(), [-5]);
        let sent: Vec<Out> = rx.try_iter().collect();
        assert!(matches!(&sent[1], Out::Text(t) if t.starts_with(b"\x1b_Ga=d")));
        drop(rx);
    }

    #[test]
    fn a_picture_in_the_writers_hands_is_waited_for() {
        let (tx, rx) = mpsc::channel();
        let slots = Arc::new(Slots {
            link: Mutex::new(Link::new(true)),
            ..Slots::default()
        });
        let writer = Writer {
            cancel: UnixStream::pair().unwrap().0,
            tx,
            slots: slots.clone(),
            handle: None,
            stuck: AtomicBool::new(false),
        };
        let answered = Arc::new(AtomicBool::new(false));
        let terminal = {
            let answered = answered.clone();
            std::thread::spawn(move || {
                let soon = Duration::from_millis(40);
                // Still compressing: nothing is on its way yet.
                std::thread::sleep(soon);
                let [_, after] = slots.link().send(Instant::now(), 1, None, true).unwrap();
                while let Ok(m) = rx.recv() {
                    if let Out::Sync(done) = m {
                        let _ = done.send(());
                        break;
                    }
                }
                std::thread::sleep(soon);
                answered.store(true, Ordering::SeqCst);
                slots.link().read(after, Instant::now());
            })
        };
        writer.settle(&File::open("/dev/null").unwrap());
        assert!(answered.load(Ordering::SeqCst), "left before the answer");
        terminal.join().unwrap();
    }

    #[test]
    fn a_terminal_that_stalled_once_can_be_left_later() {
        let (tx, rx) = mpsc::channel();
        let writer = Writer {
            cancel: UnixStream::pair().unwrap().0,
            tx,
            slots: Arc::default(),
            handle: None,
            stuck: AtomicBool::new(false),
        };
        assert!(!writer.hold(), "nothing was written");
        let terminal = std::thread::spawn(move || {
            for m in rx {
                if let Out::Sync(done) = m {
                    let _ = done.send(());
                }
            }
        });
        assert!(writer.hold(), "the terminal takes output again");
        drop(writer);
        terminal.join().unwrap();
    }

    #[test]
    fn answers_may_stay_away_as_long_as_a_stall_lasts() {
        let wait = |begun: bool, silence: u64| {
            let slots = Slots {
                link: Mutex::new(Link::new(true)),
                ..Slots::default()
            };
            let start = Instant::now();
            let [_, first] = slots.link().send(start, 1, None, true).unwrap();
            let [before, after] = slots.link().send(start, 1, None, true).unwrap();
            slots.link().read(first, start);
            if begun {
                slots.link().read(before, start);
            }
            std::thread::scope(|s| {
                s.spawn(|| {
                    std::thread::sleep(Duration::from_millis(silence));
                    slots.link().read(after, Instant::now());
                });
                slots.settle(start, || false);
                assert!(slots.link().quiet(), "{silence} ms");
            });
        };
        std::thread::scope(|s| {
            s.spawn(|| wait(false, 2000));
            s.spawn(|| wait(true, 3000));
        });
    }

    #[test]
    fn a_slow_terminal_holds_one_frame_per_role() {
        let (tx, rx) = mpsc::channel();
        let sender = FrameSender {
            slots: Arc::new(Slots::default()),
            tx,
        };
        for tag in 0..50 {
            assert!(sender.put(frame(-5, tag)));
        }
        assert!(sender.put(frame(10, 99)));
        // One wake for the whole burst, not one per frame.
        assert_eq!(rx.try_iter().count(), 1);
        assert_eq!(sender.slots.replaced.load(Ordering::Relaxed), 49);
        assert_eq!(sender.video_buffer(4), vec![48; 4]);
        assert_eq!(sender.video_buffer(8), vec![0; 8]);
        // The link is full: both wait.
        let (now, waits) = sender.slots.take(false, false);
        assert!(waits && now.is_empty());
        let (held, waits) = sender.slots.take(true, false);
        assert!(!waits);
        assert_eq!(held.len(), 2);
        let video = held.iter().find(|f| f.z < 0).unwrap();
        assert!(matches!(&video.pixels, FramePixels::Bytes(b) if b[0] == 49));
    }

    #[test]
    fn a_writer_in_the_middle_of_a_picture_stops_for_the_rescue() {
        let (terminal, tty) = UnixStream::pair().unwrap();
        tty.set_nonblocking(true).unwrap();
        let (cancel, wake) = UnixStream::pair().unwrap();
        let slots = Arc::new(Slots::default());
        let mut out = Output {
            tty: File::from(std::os::fd::OwnedFd::from(tty)),
            cancel: wake,
            slots: slots.clone(),
        };
        slots.writes.store(true, Ordering::SeqCst);
        let theirs = slots.clone();
        let writer = std::thread::spawn(move || {
            let written = out.write_all(&vec![b'x'; 1 << 24]);
            theirs.writes.store(false, Ordering::SeqCst);
            (written.is_err(), out.write(b"more").is_err())
        });
        // It waits for a terminal that takes nothing.
        std::thread::sleep(Duration::from_millis(50));
        slots.cut(&cancel);
        assert_eq!(writer.join().unwrap(), (true, true));
        drop(terminal);
    }
}
