//! Kitty graphics protocol: capability probe and frame transport.
//!
//! Frames go out in one of two ways. Shared memory hands kitty a POSIX shm
//! object it maps and unlinks; direct transport sends base64 chunks through
//! the TTY, as they are or as PNG. Two image ids alternate so the previous picture stays on screen
//! until its replacement has been placed.

use std::collections::VecDeque;
use std::ffi::CString;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

use crate::png::{Effort, Encoder, Margins};

/// What the terminal answered to the probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    SharedMemory,
    Direct,
}

/// What the terminal said about itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Answers {
    pub transport: Transport,
    /// It takes the hint that a picture is short-lived and keeps it off the disk.
    pub transient: bool,
    /// It reads PNG.
    pub png: bool,
    /// Its own text and background colours.
    pub ink: Option<[u8; 3]>,
    pub paper: Option<[u8; 3]>,
}

#[derive(Debug)]
pub enum ProbeError {
    NoAnswer,
    Refused(String),
    /// A signal or Ctrl-C arrived before the answer.
    Cancelled,
    Io(io::Error),
}

impl std::fmt::Display for ProbeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProbeError::NoAnswer => write!(f, "the terminal did not answer the Kitty graphics query"),
            ProbeError::Refused(why) => write!(f, "the terminal refused Kitty graphics ({why})"),
            ProbeError::Cancelled => write!(f, "cancelled"),
            ProbeError::Io(e) => write!(f, "terminal probe failed: {e}"),
        }
    }
}

impl std::error::Error for ProbeError {}

const PROBE_DIRECT: u32 = 2_000_001;
const PROBE_SHM: u32 = 2_000_002;
const PROBE_TRANSIENT: u32 = 2_000_003;
const PROBE_PNG: u32 = 2_000_004;

/// Whether the terminal is on another machine; sshd sets this.
pub fn remote() -> bool {
    std::env::var_os("SSH_CONNECTION").is_some()
}

/// The multiplexer the player runs in, if any. None of them hands pictures to
/// the terminal behind it in the way they are sent here.
pub fn multiplexer() -> Option<&'static str> {
    let known = [("TMUX", "tmux"), ("ZELLIJ", "Zellij"), ("STY", "GNU Screen")];
    let inside = |(name, _): &(&str, &str)| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    known.into_iter().find(inside).map(|(_, name)| name)
}

pub fn allow_shm() -> bool {
    !remote() && std::env::var_os("KINETTY_NO_SHM").is_none()
}

/// Ask the terminal which transport works. The TTY must already be in raw
/// mode so the answer is not echoed. A DA1 query bounds the wait: terminals
/// that ignore graphics still answer it. Returns what was read as well, for
/// somebody may have typed meanwhile.
pub fn probe(tty: &mut File, allow_shm: bool, cancel: &AtomicBool) -> Result<(Answers, Vec<u8>), ProbeError> {
    let mut query = Vec::new();
    write!(
        query,
        "\x1b_Gi={PROBE_DIRECT},s=1,v=1,a=q,t=d,f=24;{}\x1b\\",
        B64.encode([0u8; 3])
    )
    .map_err(ProbeError::Io)?;
    let mut shm = if allow_shm { SharedFrame::create(3).ok() } else { None };
    if let Some(frame) = &mut shm {
        frame.bytes().fill(0);
        write!(
            query,
            "\x1b_Gi={PROBE_SHM},s=1,v=1,a=q,t=s,f=24;{}\x1b\\",
            B64.encode(frame.name.as_bytes())
        )
        .map_err(ProbeError::Io)?;
    }
    // Kitty 0.48 brought usage hints. Older versions and other terminals drop
    // a command with a key they do not know, so ask on a picture of its own.
    write!(
        query,
        "\x1b_Gi={PROBE_TRANSIENT},s=1,v=1,a=q,t=d,f=24,N=1;{}\x1b\\",
        B64.encode([0u8; 3])
    )
    .map_err(ProbeError::Io)?;
    let (dot, _) = Encoder::new().encode(vec![0; 4], 1, Margins::default(), Effort::Fast);
    write!(query, "\x1b_Gi={PROBE_PNG},a=q,t=d,f=100;{}\x1b\\", B64.encode(dot)).map_err(ProbeError::Io)?;
    query.extend_from_slice(b"\x1b]10;?\x1b\\\x1b]11;?\x1b\\\x1b[c");
    tty.write_all(&query).map_err(ProbeError::Io)?;
    tty.flush().map_err(ProbeError::Io)?;

    // A terminal without an answer is rare, and one on the other side of the
    // world is not.
    let (limit, after) = if remote() {
        (Duration::from_millis(4500), Duration::from_millis(2500))
    } else {
        (Duration::from_millis(1500), Duration::from_millis(300))
    };
    let answer = read_until_da1(tty, limit, after, cancel);
    // Raw mode hands Ctrl-C over as a byte, and no answer contains one.
    if cancel.load(Ordering::SeqCst) || answer.as_ref().is_ok_and(|a| a.contains(&0x03)) {
        return Err(ProbeError::Cancelled);
    }
    let answer = answer.map_err(ProbeError::Io)?;
    drop(shm);
    let text = String::from_utf8_lossy(&answer);
    if !text.contains("\x1b[?") {
        return Err(ProbeError::NoAnswer);
    }
    match graphics_reply(&text, PROBE_DIRECT) {
        Some("OK") => {}
        Some(err) => return Err(ProbeError::Refused(err.into())),
        None => return Err(ProbeError::Refused("no graphics reply".into())),
    }
    let accepted = |id| graphics_reply(&text, id) == Some("OK");
    let answers = Answers {
        transport: if accepted(PROBE_SHM) {
            Transport::SharedMemory
        } else {
            Transport::Direct
        },
        transient: accepted(PROBE_TRANSIENT),
        png: accepted(PROBE_PNG),
        ink: colour_reply(&text, 10),
        paper: colour_reply(&text, 11),
    };
    Ok((answers, answer))
}

/// What the terminal says about the image `id`, in `ESC _ G i=ID,... ; OK ESC \`.
fn graphics_reply(text: &str, id: u32) -> Option<&str> {
    text.split("\x1b_G").skip(1).find_map(|reply| {
        let (keys, said) = reply[..reply.find('\x1b')?].split_once(';')?;
        (crate::input::answered(keys) == Some(id)).then_some(said)
    })
}

/// The answer to a colour query, `ESC ] 11 ; rgb:RRRR/GGGG/BBBB`, with one to
/// four digits a channel.
fn colour_reply(text: &str, what: u8) -> Option<[u8; 3]> {
    let body = text.split_once(&format!("\x1b]{what};rgb:"))?.1;
    let body = &body[..body.find(['\x1b', '\x07'])?];
    let mut channels = body.split('/').map(|c| {
        let max = (1u32 << (4 * c.len().clamp(1, 4))) - 1;
        Some((u32::from_str_radix(c, 16).ok().filter(|v| *v <= max)? * 255 / max) as u8)
    });
    let colour = [channels.next()??, channels.next()??, channels.next()??];
    channels.next().is_none().then_some(colour)
}

/// Read to the last answer. Whoever asks to leave meanwhile still waits for it,
/// `after` at most, or the shell would get it.
fn read_until_da1(tty: &mut File, limit: Duration, after: Duration, cancel: &AtomicBool) -> io::Result<Vec<u8>> {
    // A signal can land just before poll; a short wait notices it anyway.
    const SLICE: Duration = Duration::from_millis(100);
    let mut deadline = Instant::now() + limit;
    let mut leaving = false;
    let mut out = Vec::new();
    let mut buf = [0u8; 512];
    loop {
        if !leaving && (cancel.load(Ordering::SeqCst) || out.contains(&0x03)) {
            leaving = true;
            deadline = deadline.min(Instant::now() + after);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(out);
        }
        let mut pfd = libc::pollfd {
            fd: tty.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for the duration of the call.
        let n = unsafe { libc::poll(&mut pfd, 1, left.min(SLICE).as_millis() as i32 + 1) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if n == 0 {
            continue;
        }
        let got = tty.read(&mut buf)?;
        if got == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&buf[..got]);
        // DA1 answers look like ESC [ ? ... c
        if let Some(p) = find(&out, b"\x1b[?")
            && out[p..].contains(&b'c')
        {
            return Ok(out);
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Memory for one frame, shared with the terminal and used again.
///
/// The terminal removes the name it is given once it has read the pixels, so
/// a buffer keeps a name of its own and every picture goes out under an extra
/// one. Memory that was written before takes a frame five times faster than
/// memory the kernel has to clear and map first.
struct Buffer {
    name: String,
    ptr: *mut u8,
    len: usize,
    /// Held locked, so [`sweep`] can tell a live player's memory from a dead one's.
    _fd: OwnedFd,
}

// SAFETY: the mapping belongs to this value alone and has no thread affinity.
unsafe impl Send for Buffer {}

static NAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn shm_name() -> String {
    format!(
        "/kinetty-{}-{}",
        std::process::id(),
        NAMES.fetch_add(1, Ordering::Relaxed)
    )
}

/// Make something under a name nobody has. A player in another container may
/// have the same process number, and one that was killed leaves its names.
fn under_a_name<T>(make: impl Fn(&str) -> io::Result<T>) -> io::Result<(String, T)> {
    loop {
        let name = shm_name();
        match make(&name) {
            Ok(made) => return Ok((name, made)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
}

impl Buffer {
    fn new(len: usize) -> io::Result<Self> {
        let (name, fd) = under_a_name(|name| {
            let c = CString::new(name).map_err(io::Error::other)?;
            // SAFETY: c is NUL-terminated; O_EXCL makes the name ours alone.
            let fd = unsafe { libc::shm_open(c.as_ptr(), libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600) };
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: fd is a fresh descriptor we own.
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        })?;
        let mapped = (|| {
            // SAFETY: fd is a valid descriptor; the lock ends with it.
            unsafe { libc::flock(fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            // Reserve the pages: a size alone lets the first write into a full
            // /dev/shm kill the process.
            // SAFETY: fd is a valid shm descriptor.
            let full = unsafe { libc::posix_fallocate(fd.as_raw_fd(), 0, len as libc::off_t) };
            if full != 0 {
                return Err(io::Error::from_raw_os_error(full));
            }
            // SAFETY: mapping a descriptor we own with its full length.
            let ptr = unsafe {
                libc::mmap(
                    std::ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd.as_raw_fd(),
                    0,
                )
            };
            if ptr == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            Ok(ptr.cast())
        })();
        match mapped {
            Ok(ptr) => Ok(Buffer {
                name,
                ptr,
                len,
                _fd: fd,
            }),
            Err(e) => {
                unlink_name(&name);
                Err(e)
            }
        }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        unlink_name(&self.name);
        // SAFETY: unmapping exactly the region mmap returned.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
    }
}

fn unlink_name(name: &str) {
    if let Ok(c) = CString::new(name) {
        // SAFETY: NUL-terminated name.
        unsafe { libc::shm_unlink(c.as_ptr()) };
    }
}

fn shm_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new("/dev/shm").join(&name[1..])
}

/// The buffers that wait for a picture, and those the terminal was given,
/// oldest first, with the name each went out under.
struct Pool {
    /// Each with the number of pictures there had been when it was last used.
    free: Vec<(u64, Buffer)>,
    pictures: u64,
    given: VecDeque<(String, Buffer)>,
}

static POOL: Mutex<Pool> = Mutex::new(Pool {
    free: Vec::new(),
    pictures: 0,
    given: VecDeque::new(),
});

fn pool() -> std::sync::MutexGuard<'static, Pool> {
    POOL.lock().unwrap_or_else(|e| e.into_inner())
}

impl Pool {
    fn take(&mut self, len: usize) -> Option<Buffer> {
        // The terminal reads pictures in order and removes each name when it
        // gets there. It may still be copying the newest one whose name is
        // gone; it has finished with all before that.
        let reached = self.given.iter().rposition(|(name, _)| !shm_path(name).exists());
        for (name, buffer) in self.given.drain(..reached.unwrap_or(0)) {
            // One the terminal passed over still has its name.
            unlink_name(&name);
            self.free.push((self.pictures, buffer));
        }
        self.pictures += 1;
        // Pictures of several sizes can take turns, as those of a clip do. A
        // size nobody asks for any more goes after a while.
        let now = self.pictures;
        let mut sizes = vec![len];
        for (_, buffer) in self.free.iter().rev() {
            if sizes.len() <= OTHERS && !sizes.contains(&buffer.len) {
                sizes.push(buffer.len);
            }
        }
        let mut fitting = 0;
        self.free.retain(|(used, buffer)| {
            fitting += usize::from(buffer.len == len);
            now - used <= STALE && sizes.contains(&buffer.len) && (buffer.len != len || fitting <= SPARE + 1)
        });
        let at = self.free.iter().rposition(|(_, buffer)| buffer.len == len)?;
        Some(self.free.remove(at).1)
    }

    fn put_back(&mut self, buffer: Buffer) {
        self.free.push((self.pictures, buffer));
    }

    /// Note a picture the terminal was given, and take back the oldest name
    /// beyond the limit. A terminal that catches up goes straight to the newest.
    fn give(&mut self, name: String, buffer: Buffer) {
        self.given.push_back((name, buffer));
        if self.given.len() > UNREAD
            && let Some((name, _)) = self.given.pop_front()
        {
            unlink_name(&name);
        }
    }
}

/// How many pictures may wait for the terminal. One that stops reading would
/// otherwise collect a picture in memory for every frame played.
const UNREAD: usize = 8;
/// Idle buffers worth keeping.
const SPARE: usize = 1;
/// Other sizes worth keeping: an end of a clip and its strip.
const OTHERS: usize = 2;
/// How many pictures later a buffer of another size is given up. A film goes
/// through them in a second or two.
const STALE: u64 = 60;

/// One picture in shared memory, under a name the terminal may remove.
pub struct SharedFrame {
    name: String,
    buffer: Option<Buffer>,
}

impl SharedFrame {
    pub fn create(len: usize) -> io::Result<Self> {
        let known = pool().take(len);
        let buffer = match known {
            Some(b) => b,
            None => Buffer::new(len)?,
        };
        let (name, ()) = under_a_name(|name| std::fs::hard_link(shm_path(&buffer.name), shm_path(name)))?;
        Ok(SharedFrame {
            name,
            buffer: Some(buffer),
        })
    }

    pub fn bytes(&mut self) -> &mut [u8] {
        let buffer = self.buffer.as_mut().expect("present until the frame is sent");
        // SAFETY: ptr maps len writable bytes for as long as the buffer lives,
        // and this borrow is the only way to them.
        unsafe { std::slice::from_raw_parts_mut(buffer.ptr, buffer.len) }
    }

    fn len(&self) -> usize {
        self.buffer.as_ref().map_or(0, |b| b.len)
    }
}

impl Drop for SharedFrame {
    fn drop(&mut self) {
        // Never sent: the terminal does not know the name.
        if let Some(buffer) = self.buffer.take() {
            unlink_name(&self.name);
            pool().put_back(buffer);
        }
    }
}

/// While this lives, frames may be shared; afterwards none of their memory
/// stays behind.
pub struct Sharing(());

impl Sharing {
    pub fn start() -> Self {
        sweep();
        Sharing(())
    }
}

impl Drop for Sharing {
    fn drop(&mut self) {
        release();
    }
}

pub fn release() {
    let mut pool = pool();
    for (name, _) in pool.given.drain(..) {
        unlink_name(&name);
    }
    pool.free.clear();
}

/// Remove what a killed player left in shared memory. The lock says whether
/// its owner still lives, also when that runs in another container.
fn sweep() {
    use std::os::unix::fs::OpenOptionsExt;
    for entry in std::fs::read_dir("/dev/shm").into_iter().flatten().flatten() {
        let name = entry.file_name();
        let owner = name.to_str().and_then(|n| {
            let (pid, number) = n.strip_prefix("kinetty-")?.split_once('-')?;
            number.parse::<u64>().ok()?;
            pid.parse::<i32>().ok()
        });
        // SAFETY: signal 0 only asks whether the process exists.
        let dead =
            |pid| unsafe { libc::kill(pid, 0) } != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        if !owner.is_some_and(dead) {
            continue;
        }
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(entry.path());
        // SAFETY: a valid descriptor for the duration of the call.
        if file.is_ok_and(|f| unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Where a frame goes, in cells and pixel offsets inside the first cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Placement {
    pub col: u16,
    pub row: u16,
    pub x_off: u32,
    pub y_off: u32,
}

/// A picture sent smaller than it is shown. The terminal stretches it over
/// whole cells; the margins keep it to its place in them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stretch {
    pub cols: u32,
    pub rows: u32,
    pub margins: Margins,
}

/// Pixels ready for the terminal.
pub enum FramePixels {
    Shared(SharedFrame),
    Bytes(Vec<u8>),
    Png(Vec<u8>),
    /// With an alpha that counts.
    Clear(Vec<u8>),
}

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: FramePixels,
    pub place: Placement,
    /// Only a PNG has margins, so only a PNG is stretched.
    pub stretch: Option<Stretch>,
    /// Compressed, as the plan for this picture says. One without a plan goes
    /// as the last picture of the film did.
    pub png: Option<bool>,
    /// Kitty z-index: video sits under text, thumbnails above it.
    pub z: i32,
    pub image_id: u32,
    /// Tell the terminal the picture is soon replaced, see [`Answers`].
    pub transient: bool,
}

/// Ask the terminal to answer with this id once it has read this far.
pub fn mark(out: &mut impl Write, id: u32) -> io::Result<()> {
    write!(out, "\x1b_Gi={id},s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\")
}

impl Frame {
    /// One of the film, not a picture that stands still.
    pub fn films(&self) -> bool {
        crate::render::VIDEO_IDS.contains(&self.image_id)
    }

    /// Turn plain pixels into a PNG and hand their memory back.
    pub fn compress(&mut self, encoder: &mut Encoder) -> Option<Vec<u8>> {
        let FramePixels::Bytes(raw) = &mut self.pixels else {
            return None;
        };
        let raw = std::mem::take(raw);
        let margins = self.stretch.map(|s| s.margins).unwrap_or_default();
        let (png, raw) = encoder.encode(raw, self.width, margins, Effort::Fast);
        self.pixels = FramePixels::Png(png);
        Some(raw)
    }

    /// About how many bytes [`Self::encode`] writes for the pixels.
    pub fn size(&self) -> usize {
        match &self.pixels {
            FramePixels::Shared(shm) => shm.name.len(),
            // Three of four bytes go out, as four of three.
            FramePixels::Bytes(b) => b.len(),
            FramePixels::Png(b) | FramePixels::Clear(b) => b.len().div_ceil(3) * 4,
        }
    }

    /// Escape sequences that display this frame without moving the cursor.
    pub fn encode(&self, out: &mut impl Write) -> io::Result<()> {
        let Placement { col, row, x_off, y_off } = self.place;
        // Save cursor, move, transmit+place, restore cursor.
        write!(out, "\x1b7\x1b[{};{}H", row + 1, col + 1)?;
        let format = match self.pixels {
            FramePixels::Shared(_) | FramePixels::Clear(_) => 32,
            FramePixels::Bytes(_) => 24,
            FramePixels::Png(_) => 100,
        };
        let mut head = format!(
            "a=T,f={format},s={},v={},i={},p=1,q=2,C=1,X={x_off},Y={y_off},z={}",
            self.width, self.height, self.image_id, self.z,
        );
        if let Some(Stretch { cols, rows, .. }) = self.stretch {
            head += &format!(",c={cols},r={rows}");
        }
        if self.transient {
            head += ",N=1";
        }
        match &self.pixels {
            FramePixels::Shared(shm) => {
                write!(
                    out,
                    "\x1b_G{head},t=s,S={};{}\x1b\\",
                    shm.len(),
                    B64.encode(shm.name.as_bytes())
                )?;
            }
            FramePixels::Bytes(bytes) => {
                // Controls are already blended. Drop opaque alpha while packing
                // one Kitty packet, without allocating a second frame.
                let mut rgb = [0; 3072];
                packets(out, &head, bytes.chunks(4096), |chunk, packet| {
                    let pixels = chunk.as_chunks::<4>().0;
                    for (dst, src) in rgb.as_chunks_mut::<3>().0.iter_mut().zip(pixels) {
                        dst.copy_from_slice(&src[..3]);
                    }
                    B64.encode_slice(&rgb[..pixels.len() * 3], packet)
                })?;
            }
            FramePixels::Clear(bytes) => {
                let packed = miniz_oxide::deflate::compress_to_vec_zlib(bytes, 1);
                // It replaces itself many times a second, and the terminal must
                // not draw while the old one is gone.
                out.write_all(b"\x1b[?2026h")?;
                packets(out, &format!("{head},o=z"), packed.chunks(3072), |chunk, packet| {
                    B64.encode_slice(chunk, packet)
                })?;
                out.write_all(b"\x1b[?2026l")?;
            }
            FramePixels::Png(bytes) => {
                packets(out, &head, bytes.chunks(3072), |chunk, packet| {
                    B64.encode_slice(chunk, packet)
                })?;
            }
        }
        out.write_all(b"\x1b8")
    }

    /// After a successful flush the terminal needs the name until it has read
    /// the picture. Kitty removes it then.
    pub fn sent(self) {
        if let FramePixels::Shared(mut shm) = self.pixels
            && let Some(buffer) = shm.buffer.take()
        {
            pool().give(std::mem::take(&mut shm.name), buffer);
        }
    }
}

/// Kitty takes at most 4096 bytes of base64 in one command.
fn packets<'a>(
    out: &mut impl Write,
    head: &str,
    chunks: impl ExactSizeIterator<Item = &'a [u8]>,
    mut fill: impl FnMut(&[u8], &mut [u8]) -> Result<usize, base64::EncodeSliceError>,
) -> io::Result<()> {
    let mut packet = [0; 4096];
    let count = chunks.len();
    for (i, chunk) in chunks.enumerate() {
        let more = u8::from(i + 1 < count);
        if i == 0 {
            write!(out, "\x1b_G{head},t=d,m={more};")?;
        } else {
            write!(out, "\x1b_Gm={more},q=2;")?;
        }
        let n = fill(chunk, &mut packet).expect("one Kitty packet");
        out.write_all(&packet[..n])?;
        out.write_all(b"\x1b\\")?;
    }
    Ok(())
}

/// Move an image that is on the screen, without sending it again.
pub fn place_image(out: &mut Vec<u8>, id: u32, place: Placement, z: i32) {
    let Placement { col, row, x_off, y_off } = place;
    let _ = write!(
        out,
        "\x1b7\x1b[{};{}H\x1b_Ga=p,i={id},p=1,q=2,C=1,X={x_off},Y={y_off},z={z}\x1b\\\x1b8",
        row + 1,
        col + 1
    );
}

/// Delete an image and free its data.
pub fn delete_image(out: &mut Vec<u8>, id: u32) {
    let _ = write!(out, "\x1b_Ga=d,d=I,i={id},q=2\x1b\\");
}

/// Delete every image this program placed.
pub fn delete_all(out: &mut Vec<u8>, ids: &[u32]) {
    for id in ids {
        delete_image(out, *id);
    }
}

/// Set alpha to opaque on an `rgb0` buffer.
pub fn make_opaque(pixels: &mut [u8]) {
    for px in pixels.as_chunks_mut::<4>().0 {
        px[3] = 0xff;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_may_hold_keys_nobody_asked_for() {
        let text = "x\x1b_Gi=1;OK\x1b\\\x1b_Gi=2,I=7,p=1;OK\x1b\\\x1b_GI=3,i=30;ENOTSUP:no; none\x1b\\\x1b[?62c";
        assert_eq!(graphics_reply(text, 1), Some("OK"));
        assert_eq!(graphics_reply(text, 2), Some("OK"));
        assert_eq!(graphics_reply(text, 30), Some("ENOTSUP:no; none"));
        // Neither a part of an id nor another key counts, nor an answer cut short.
        assert_eq!(graphics_reply(text, 3), None);
        assert_eq!(graphics_reply(text, 7), None);
        assert_eq!(graphics_reply("\x1b_Gi=1;O", 1), None);
        assert_eq!(graphics_reply("\x1b_Gi=1\x1b\\", 1), None);
    }

    #[test]
    fn colour_replies_read_in_every_width_and_refuse_nonsense() {
        let text = "\x1b]10;rgb:d8d8/d8d8/dcdc\x1b\\\x1b]11;rgb:10/ff/0\x07\x1b[?62c";
        assert_eq!(colour_reply(text, 10), Some([0xd8, 0xd8, 0xdc]));
        assert_eq!(colour_reply(text, 11), Some([0x10, 0xff, 0]));
        for bad in [
            "rgb:12/34",
            "rgb:1/2/3/4",
            "rgb:xx/00/00",
            "rgb:12345/0/0",
            "rgb://",
            "12/34/56",
        ] {
            assert_eq!(colour_reply(&format!("\x1b]11;{bad}\x1b\\"), 11), None, "{bad}");
        }
        assert_eq!(colour_reply("\x1b]11;rgb:10/10/10", 11), None);
    }

    /// These tests share the pool, and each looks at a size of its own.
    fn picture(shm: SharedFrame) -> Frame {
        Frame {
            width: 1,
            height: 1,
            pixels: FramePixels::Shared(shm),
            place: Placement::default(),
            stretch: None,
            png: None,
            z: -1,
            image_id: 1,
            transient: false,
        }
    }

    static ALONE: Mutex<()> = Mutex::new(());

    /// Declared first, `Sharing` empties the pool before the next test starts.
    fn alone() -> (Sharing, std::sync::MutexGuard<'static, ()>) {
        let guard = ALONE.lock().unwrap_or_else(|e| e.into_inner());
        (Sharing::start(), guard)
    }

    #[test]
    fn a_terminal_that_stops_reading_holds_a_few_frames() {
        let _alone = alone();
        let names: Vec<String> = (0..UNREAD + 3)
            .map(|_| {
                let frame = SharedFrame::create(4096).unwrap();
                let name = frame.name.clone();
                picture(frame).sent();
                name
            })
            .collect();
        let present = |name: &String| shm_path(name).exists();
        assert!(!names[..3].iter().any(present), "old frames stayed");
        assert!(names[3..].iter().all(present), "a waiting frame went");
        drop(_alone);
        assert!(!names.iter().any(present), "frames stayed after the player");
    }

    #[test]
    fn a_picture_the_terminal_may_still_read_is_never_drawn_over() {
        let _alone = alone();
        let send = |value: u8| {
            let mut frame = SharedFrame::create(5000).unwrap();
            frame.bytes().fill(value);
            let (name, own) = (frame.name.clone(), frame.buffer.as_ref().unwrap().name.clone());
            picture(frame).sent();
            (name, own)
        };
        let (first, first_memory) = send(1);
        let mut reading = File::open(shm_path(&first)).unwrap();
        // The terminal removes the name and is still copying.
        unlink_name(&first);
        let (second, second_memory) = send(2);
        assert_ne!(first_memory, second_memory);
        let mut seen = Vec::new();
        reading.read_to_end(&mut seen).unwrap();
        assert_eq!(seen, vec![1; 5000]);
        // It reached the second picture, so the first memory is free again.
        unlink_name(&second);
        assert_eq!(send(3).1, first_memory);
    }

    #[test]
    fn a_picture_the_terminal_passed_over_leaves_nothing_behind() {
        let _alone = alone();
        let send = || {
            let frame = SharedFrame::create(8000).unwrap();
            let name = frame.name.clone();
            picture(frame).sent();
            name
        };
        let (passed, read) = (send(), send());
        unlink_name(&read);
        send();
        assert!(!shm_path(&passed).exists());
    }

    #[test]
    fn unsent_shared_memory_is_used_again_and_its_name_goes() {
        let _alone = alone();
        let frame = SharedFrame::create(6000).unwrap();
        let (name, own) = (frame.name.clone(), frame.buffer.as_ref().unwrap().name.clone());
        drop(frame);
        assert!(!shm_path(&name).exists(), "unsent frame survived drop");
        assert_eq!(SharedFrame::create(6000).unwrap().buffer.as_ref().unwrap().name, own);
        // Two sizes can take turns.
        drop(SharedFrame::create(7000).unwrap());
        assert_eq!(SharedFrame::create(6000).unwrap().buffer.as_ref().unwrap().name, own);
        // A window on the move leaves only the latest sizes behind.
        for size in 8000..8020 {
            drop(SharedFrame::create(size).unwrap());
        }
        let sizes: std::collections::BTreeSet<_> = pool().free.iter().map(|(_, buffer)| buffer.len).collect();
        assert!(sizes.len() <= OTHERS + 1, "{sizes:?}");
        assert!(!shm_path(&own).exists());
        drop(SharedFrame::create(6000).unwrap());
        let own = pool().free.last().unwrap().1.name.clone();
        // Another size after a resize leaves none of the old one behind for long.
        for _ in 0..STALE + 2 {
            drop(SharedFrame::create(7000).unwrap());
        }
        assert!(!shm_path(&own).exists());
    }

    #[test]
    fn a_killed_players_memory_is_swept_and_a_live_ones_is_not() {
        let _alone = alone();
        let mut child = std::process::Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        let dead = shm_path(&format!("/kinetty-{}-7", child.id()));
        let held = shm_path(&format!("/kinetty-{}-8", child.id()));
        let ours = shm_path(&format!("/kinetty-{}-900000000", std::process::id()));
        let other = shm_path(&format!("/kinetty-{}-notes", child.id()));
        for path in [&dead, &held, &ours, &other] {
            std::fs::write(path, b"x").unwrap();
        }
        let lock = File::open(&held).unwrap();
        // SAFETY: a valid descriptor.
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
        sweep();
        let left: Vec<bool> = [&dead, &held, &ours, &other].iter().map(|p| p.exists()).collect();
        for path in [&dead, &held, &ours, &other] {
            let _ = std::fs::remove_file(path);
        }
        assert_eq!(left, [false, true, true, true]);
    }

    #[test]
    fn direct_frames_are_chunked_and_terminated() {
        let original: Vec<u8> = (0..=255).cycle().take(65 * 64 * 4).collect();
        let frame = Frame {
            width: 65,
            height: 64,
            pixels: FramePixels::Bytes(original.clone()),
            place: Placement {
                col: 2,
                row: 3,
                x_off: 1,
                y_off: 0,
            },
            stretch: None,
            png: None,
            z: -1,
            image_id: 1,
            transient: false,
        };
        let mut out = Vec::new();
        frame.encode(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("\x1b7\x1b[4;3H\x1b_Ga=T,f=24,s=65,v=64,i=1,p=1,q=2,C=1,X=1,Y=0,z=-1,t=d,m=1;"));
        assert!(text.ends_with("\x1b\\\x1b8"));
        let pixels: Vec<u8> = text
            .split("\x1b_G")
            .skip(1)
            .flat_map(|packet| {
                let payload = packet.split_once(';').unwrap().1.split_once("\x1b\\").unwrap().0;
                assert!(payload.len() <= 4096);
                B64.decode(payload).unwrap()
            })
            .collect();
        let expected: Vec<_> = original
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| p[..3].iter().copied())
            .collect();
        assert_eq!(pixels, expected);
        assert_eq!(text.matches("\x1b_Gm=1,q=2;").count(), 3);
        assert_eq!(text.matches("\x1b_Gm=0,q=2;").count(), 1);
    }

    #[test]
    fn opaque_sets_every_alpha_byte() {
        let mut px = vec![1, 2, 3, 0, 4, 5, 6, 9];
        make_opaque(&mut px);
        assert_eq!(px, vec![1, 2, 3, 255, 4, 5, 6, 255]);
    }

    #[test]
    fn names_left_by_another_with_the_same_number_are_passed_over() {
        let _alone = alone();
        let next = NAMES.load(Ordering::Relaxed);
        let left: Vec<_> = (next..next + 40)
            .map(|n| shm_path(&format!("/kinetty-{}-{n}", std::process::id())))
            .filter(|path| File::create_new(path).is_ok())
            .collect();
        let shared = SharedFrame::create(12).map(|mut frame| frame.bytes().len());
        for path in left {
            let _ = std::fs::remove_file(path);
        }
        assert_eq!(shared.unwrap(), 12);
    }
}
