//! Kitty graphics protocol: capability probe and frame transport.
//!
//! Frames go out in one of two ways. Shared memory hands kitty a POSIX shm
//! object it maps and unlinks; direct transport sends base64 chunks through
//! the TTY. Two image ids alternate so the previous picture stays on screen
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

pub fn allow_shm() -> bool {
    std::env::var_os("SSH_CONNECTION").is_none() && std::env::var_os("KINETTY_NO_SHM").is_none()
}

/// Ask the terminal which transport works. The TTY must already be in raw
/// mode so the answer is not echoed. A DA1 query bounds the wait: terminals
/// that ignore graphics still answer it. `cancel` ends the wait early.
pub fn probe(tty: &mut File, allow_shm: bool, cancel: &AtomicBool) -> Result<Answers, ProbeError> {
    let mut query = Vec::new();
    write!(
        query,
        "\x1b_Gi={PROBE_DIRECT},s=1,v=1,a=q,t=d,f=24;{}\x1b\\",
        B64.encode([0u8; 3])
    )
    .map_err(ProbeError::Io)?;
    let shm = if allow_shm { SharedFrame::create(3).ok() } else { None };
    if let Some(frame) = &shm {
        let mut mapped = frame.map().map_err(ProbeError::Io)?;
        mapped.bytes().fill(0);
        drop(mapped);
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
    query.extend_from_slice(b"\x1b]10;?\x1b\\\x1b]11;?\x1b\\\x1b[c");
    tty.write_all(&query).map_err(ProbeError::Io)?;
    tty.flush().map_err(ProbeError::Io)?;

    let answer = read_until_da1(tty, Duration::from_millis(1500), cancel);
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
    let reply = |id: u32| -> Option<String> {
        let start = text.find(&format!("\x1b_Gi={id};"))? + format!("\x1b_Gi={id};").len();
        let end = text[start..].find('\x1b')? + start;
        Some(text[start..end].to_string())
    };
    match reply(PROBE_DIRECT) {
        Some(ok) if ok == "OK" => {}
        Some(err) => return Err(ProbeError::Refused(err)),
        None => return Err(ProbeError::Refused("no graphics reply".into())),
    }
    let accepted = |id| reply(id).is_some_and(|r| r == "OK");
    Ok(Answers {
        transport: if accepted(PROBE_SHM) {
            Transport::SharedMemory
        } else {
            Transport::Direct
        },
        transient: accepted(PROBE_TRANSIENT),
        ink: colour_reply(&text, 10),
        paper: colour_reply(&text, 11),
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

fn read_until_da1(tty: &mut File, limit: Duration, cancel: &AtomicBool) -> io::Result<Vec<u8>> {
    // A signal can land just before poll; a short wait notices it anyway.
    const SLICE: Duration = Duration::from_millis(100);
    let deadline = Instant::now() + limit;
    let mut out = Vec::new();
    let mut buf = [0u8; 512];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || cancel.load(Ordering::SeqCst) || out.contains(&0x03) {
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

/// A POSIX shared-memory object sized for one frame.
pub struct SharedFrame {
    name: String,
    sent: bool,
    fd: OwnedFd,
    len: usize,
}

impl SharedFrame {
    pub fn create(len: usize) -> io::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!("/tp-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
        let c = CString::new(name.clone()).map_err(io::Error::other)?;
        // SAFETY: c is NUL-terminated; O_EXCL makes the name ours alone.
        let fd = unsafe { libc::shm_open(c.as_ptr(), libc::O_CREAT | libc::O_EXCL | libc::O_RDWR, 0o600) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fd is a fresh descriptor we own.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // Reserve the pages: a size alone lets the first write into a full
        // /dev/shm kill the process.
        // SAFETY: fd is a valid shm descriptor.
        let full = unsafe { libc::posix_fallocate(fd.as_raw_fd(), 0, len as libc::off_t) };
        if full != 0 {
            unlink_name(&name);
            return Err(io::Error::from_raw_os_error(full));
        }
        Ok(SharedFrame {
            name,
            fd,
            len,
            sent: false,
        })
    }

    pub fn map(&self) -> io::Result<Mapping> {
        // SAFETY: mapping a descriptor we own with its full length.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                self.len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                self.fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Mapping {
            ptr: ptr.cast(),
            len: self.len,
        })
    }
}

impl Drop for SharedFrame {
    fn drop(&mut self) {
        if !self.sent {
            unlink_name(&self.name);
        }
    }
}

fn unlink_name(name: &str) {
    if let Ok(c) = CString::new(name) {
        // SAFETY: NUL-terminated name.
        unsafe { libc::shm_unlink(c.as_ptr()) };
    }
}

pub struct Mapping {
    ptr: *mut u8,
    len: usize,
}

impl Mapping {
    pub fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: ptr maps len writable bytes until Drop.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: unmapping exactly the region mmap returned.
        unsafe { libc::munmap(self.ptr.cast(), self.len) };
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

/// Pixels ready for the terminal.
pub enum FramePixels {
    Shared(SharedFrame),
    Bytes(Vec<u8>),
}

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: FramePixels,
    pub place: Placement,
    /// Kitty z-index: video sits under text, thumbnails above it.
    pub z: i32,
    pub image_id: u32,
    /// Tell the terminal the picture is soon replaced, see [`Answers`].
    pub transient: bool,
}

impl Frame {
    /// Escape sequences that display this frame without moving the cursor.
    pub fn encode(&self, out: &mut impl Write) -> io::Result<()> {
        let Placement { col, row, x_off, y_off } = self.place;
        // Save cursor, move, transmit+place, restore cursor.
        write!(out, "\x1b7\x1b[{};{}H", row + 1, col + 1)?;
        let depth = match self.pixels {
            FramePixels::Shared(_) => 32,
            FramePixels::Bytes(_) => 24,
        };
        let head = format!(
            "a=T,f={depth},s={},v={},i={},p=1,q=2,C=1,X={x_off},Y={y_off},z={}{}",
            self.width,
            self.height,
            self.image_id,
            self.z,
            if self.transient { ",N=1" } else { "" }
        );
        match &self.pixels {
            FramePixels::Shared(shm) => {
                write!(
                    out,
                    "\x1b_G{head},t=s,S={};{}\x1b\\",
                    shm.len,
                    B64.encode(shm.name.as_bytes())
                )?;
            }
            FramePixels::Bytes(bytes) => {
                // Controls are already blended. Drop opaque alpha while packing
                // one Kitty packet, without allocating a second frame.
                let mut rgb = [0; 3072];
                let mut packet = [0; 4096];
                let chunks = bytes.chunks(4096);
                let count = chunks.len();
                for (i, chunk) in chunks.enumerate() {
                    let more = u8::from(i + 1 < count);
                    if i == 0 {
                        write!(out, "\x1b_G{head},t=d,m={more};")?;
                    } else {
                        write!(out, "\x1b_Gm={more},q=2;")?;
                    }
                    let pixels = chunk.as_chunks::<4>().0;
                    for (dst, src) in rgb.as_chunks_mut::<3>().0.iter_mut().zip(pixels) {
                        dst.copy_from_slice(&src[..3]);
                    }
                    let n = B64
                        .encode_slice(&rgb[..pixels.len() * 3], &mut packet)
                        .expect("one Kitty packet");
                    out.write_all(&packet[..n])?;
                    out.write_all(b"\x1b\\")?;
                }
            }
        }
        out.write_all(b"\x1b8")
    }

    /// After a successful flush the terminal needs the name until it maps
    /// the frame. Kitty unlinks the object itself once it has read it.
    pub fn sent(self) {
        if let FramePixels::Shared(mut shm) = self.pixels {
            shm.sent = true;
            keep_until_read(&mut SENT.lock().unwrap_or_else(|e| e.into_inner()), shm.name.clone());
        }
    }
}

/// How many frames may wait for the terminal. One that stops reading would
/// otherwise collect a picture in memory for every frame played.
const UNREAD: usize = 8;

/// Note a frame the terminal was given, and remove the oldest beyond the
/// limit. A terminal that keeps up has already removed that one itself; one
/// that catches up goes straight to the newest.
fn keep_until_read(sent: &mut VecDeque<String>, name: String) {
    sent.push_back(name);
    if sent.len() > UNREAD
        && let Some(oldest) = sent.pop_front()
    {
        unlink_name(&oldest);
    }
}

static SENT: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

/// Remove the frames the terminal was given and never read, which would
/// otherwise stay in memory after the player has gone.
pub fn unlink_unread() {
    for name in SENT.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        unlink_name(&name);
    }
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

    #[test]
    fn a_terminal_that_stops_reading_holds_a_few_frames() {
        let present = |name: &str| std::path::Path::new("/dev/shm").join(&name[1..]).exists();
        let mut sent = VecDeque::new();
        let names: Vec<String> = (0..UNREAD + 3)
            .map(|_| {
                let mut frame = SharedFrame::create(4).unwrap();
                frame.sent = true;
                keep_until_read(&mut sent, frame.name.clone());
                frame.name.clone()
            })
            .collect();
        assert!(names[..3].iter().all(|n| !present(n)), "old frames stayed");
        assert!(names[3..].iter().all(|n| present(n)), "a waiting frame went");
        for name in &sent {
            unlink_name(name);
        }
    }

    #[test]
    fn unsent_shared_memory_is_unlinked_even_on_early_return() {
        let frame = SharedFrame::create(4).unwrap();
        let name = CString::new(frame.name.clone()).unwrap();
        drop(frame);
        // SAFETY: name is a NUL-terminated POSIX shared memory name.
        let fd = unsafe { libc::shm_open(name.as_ptr(), libc::O_RDONLY, 0) };
        if fd >= 0 {
            // SAFETY: the successful call returned a fresh descriptor.
            drop(unsafe { OwnedFd::from_raw_fd(fd) });
            unlink_name(name.to_str().unwrap());
            panic!("unsent frame survived drop");
        }
        assert_eq!(io::Error::last_os_error().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn flushed_frame_is_still_available_to_the_terminal() {
        let shm = SharedFrame::create(4).unwrap();
        let name = CString::new(shm.name.clone()).unwrap();
        Frame {
            width: 1,
            height: 1,
            pixels: FramePixels::Shared(shm),
            place: Placement::default(),
            z: -1,
            image_id: 1,
            transient: false,
        }
        .sent();
        // SAFETY: name is NUL-terminated. Simulate Kitty opening and unlinking it.
        let fd = unsafe { libc::shm_open(name.as_ptr(), libc::O_RDONLY, 0) };
        unlink_name(name.to_str().unwrap());
        assert!(fd >= 0);
        // SAFETY: the successful call returned a fresh descriptor.
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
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
}
