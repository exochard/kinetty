//! PNG, for pictures that cross a network and for pictures that are kept.
//!
//! Every strip of rows is compressed by a thread of its own and ends on a
//! byte, so the strips join into one stream. The threads and their memory stay
//! from one picture to the next.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;

use miniz_oxide::deflate::core::{
    CompressorOxide, TDEFLFlush, compress_to_output, create_comp_flags_from_zip_params, deflate_flags,
};

/// Rows and columns around a picture that stay clear, so what lies behind it
/// shows there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Margins {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

/// The colour that stands for clear. The picture itself never has it.
const CLEAR: [u8; 3] = [1, 0, 1];
/// Less than this per thread costs more to hand out than it saves.
const STRIP: usize = 96 * 1024;

/// How much work goes into a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effort {
    /// The least, for one that is late already.
    Fast,
    /// For one that is kept.
    Small,
}

/// Opaque `rgba` rows of `width` pixels, and how they are to be encoded.
struct Picture {
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    margins: Margins,
    effort: Effort,
    strips: u32,
}

impl Picture {
    /// With its margins. No PNG is empty, so no picture shows as one clear pixel.
    fn size(&self) -> (u32, u32) {
        let Margins {
            left,
            top,
            right,
            bottom,
        } = self.margins;
        ((left + self.width + right).max(1), (top + self.height + bottom).max(1))
    }

    fn framed(&self) -> bool {
        self.margins != Margins::default()
    }

    /// Row `y` of the whole as RGB.
    fn row(&self, y: u32, line: &mut [u8]) {
        let y = y.checked_sub(self.margins.top).filter(|y| *y < self.height);
        if self.framed() || y.is_none() {
            line.as_chunks_mut::<3>().0.fill(CLEAR);
        }
        let Some(y) = y else { return };
        let width = self.width as usize;
        let from = self.rgba[y as usize * width * 4..][..width * 4].as_chunks::<4>().0;
        let to = line[self.margins.left as usize * 3..][..width * 3]
            .as_chunks_mut::<3>()
            .0;
        if self.framed() {
            for (to, [r, g, b, _]) in to.iter_mut().zip(from) {
                *to = [*r, *g, *b];
                if *to == CLEAR {
                    to[1] = 1;
                }
            }
        } else {
            for (to, [r, g, b, _]) in to.iter_mut().zip(from) {
                *to = [*r, *g, *b];
            }
        }
    }
}

/// What a thread keeps between two strips.
struct Desk {
    deflate: Option<(Effort, CompressorOxide)>,
    filtered: Vec<u8>,
    lines: [Vec<u8>; 3],
}

impl Desk {
    fn new() -> Self {
        Desk {
            deflate: None,
            filtered: Vec::new(),
            lines: Default::default(),
        }
    }

    /// Compress strip `i` into `out`, as one finished chunk.
    fn strip(&mut self, picture: &Picture, i: u32, mut out: Vec<u8>) -> Strip {
        let (width, height) = picture.size();
        let rows = |i: u32| (u64::from(height) * u64::from(i) / u64::from(picture.strips)) as u32;
        self.filter(picture, rows(i)..rows(i + 1), width as usize * 3);
        let deflate = match &mut self.deflate {
            Some((effort, deflate)) if *effort == picture.effort => {
                deflate.reset();
                deflate
            }
            other => {
                let level = match picture.effort {
                    Effort::Fast => 1,
                    Effort::Small => 6,
                };
                let flags = create_comp_flags_from_zip_params(level, -15, 0) | deflate_flags::TDEFL_COMPUTE_ADLER32;
                &mut other.insert((picture.effort, CompressorOxide::new(flags))).1
            }
        };
        let flush = if i + 1 == picture.strips {
            TDEFLFlush::Finish
        } else {
            TDEFLFlush::Sync
        };
        out.clear();
        chunk(&mut out, b"IDAT", |out| {
            if i == 0 {
                out.extend([0x78, 0x01]);
            }
            compress_to_output(deflate, &self.filtered, flush, |bytes| {
                out.extend_from_slice(bytes);
                true
            });
        });
        Strip {
            chunk: out,
            sum: deflate.adler32(),
            len: self.filtered.len(),
        }
    }

    /// Each row as its difference to the row above or to the pixel before,
    /// whichever is smaller. PNG's other filters make a film no smaller.
    fn filter(&mut self, picture: &Picture, rows: std::ops::Range<u32>, len: usize) {
        self.filtered.clear();
        self.filtered.resize(rows.len() * (len + 1), 0);
        let [above, line, other] = &mut self.lines;
        for line in [&mut *above, &mut *line, &mut *other] {
            line.clear();
            line.resize(len, 0);
        }
        if let Some(y) = rows.start.checked_sub(1) {
            picture.row(y, above);
        }
        let size = |v: &[u8]| v.iter().map(|b| u32::from((*b as i8).unsigned_abs())).sum::<u32>();
        for (y, out) in rows.zip(self.filtered.chunks_exact_mut(len + 1)) {
            picture.row(y, line);
            let (kind, best) = out.split_at_mut(1);
            for ((d, a), b) in best.iter_mut().zip(&*line).zip(&*above) {
                *d = a.wrapping_sub(*b);
            }
            kind[0] = 2;
            other[..3].copy_from_slice(&line[..3]);
            for ((d, a), b) in other[3..].iter_mut().zip(&line[3..]).zip(&*line) {
                *d = a.wrapping_sub(*b);
            }
            if size(other) < size(best) {
                kind[0] = 1;
                best.copy_from_slice(other);
            }
            std::mem::swap(above, line);
        }
    }
}

struct Strip {
    chunk: Vec<u8>,
    sum: u32,
    len: usize,
}

/// A picture, which strip of it, and memory for the chunk.
type Order = (Arc<Picture>, u32, Vec<u8>);

struct Worker {
    /// None once it is to end.
    work: Option<Sender<Order>>,
    done: Receiver<Strip>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn start() -> std::io::Result<Self> {
        let (work, orders) = channel::<Order>();
        let (tx, done) = channel();
        let thread = std::thread::Builder::new().name("png".into()).spawn(move || {
            let mut desk = Desk::new();
            for (picture, i, out) in orders {
                let strip = desk.strip(&picture, i, out);
                // Whoever waits for the last strip wants the pixels back.
                drop(picture);
                if tx.send(strip).is_err() {
                    return;
                }
            }
        })?;
        Ok(Worker {
            work: Some(work),
            done,
            thread: Some(thread),
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.work = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Its threads start with the first picture large enough to share, and end
/// with it.
pub struct Encoder {
    most: usize,
    workers: Vec<Worker>,
    desk: Desk,
    /// Memory of chunks that have been joined.
    spare: Vec<Vec<u8>>,
}

impl Encoder {
    pub fn new() -> Self {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2));
        Encoder {
            most: threads.min(4),
            workers: Vec::new(),
            desk: Desk::new(),
            spare: Vec::new(),
        }
    }

    /// Encode opaque `rgba` rows of `width` pixels, and give their memory back.
    pub fn encode(&mut self, rgba: Vec<u8>, width: u32, margins: Margins, effort: Effort) -> (Vec<u8>, Vec<u8>) {
        let mut picture = Picture {
            height: (rgba.len() / 4 / width.max(1) as usize) as u32,
            rgba,
            width,
            margins,
            effort,
            strips: 1,
        };
        let (full_w, full_h) = picture.size();
        let strips = (full_w as usize * full_h as usize / STRIP).clamp(1, self.most);
        while self.workers.len() + 1 < strips
            && let Ok(worker) = Worker::start()
        {
            self.workers.push(worker);
        }
        picture.strips = strips.min(self.workers.len() + 1) as u32;
        let picture = Arc::new(picture);
        let mut spare = || self.spare.pop().unwrap_or_default();
        let handed = (1..picture.strips).zip(&self.workers).map(|(i, worker)| {
            let work = worker.work.as_ref().expect("until it ends");
            let _ = work.send((picture.clone(), i, spare()));
            worker
        });
        let handed: Vec<&Worker> = handed.collect();
        let first = self.desk.strip(&picture, 0, spare());
        let others = handed.into_iter().map(|worker| worker.done.recv().expect("a strip"));
        let strips: Vec<Strip> = std::iter::once(first).chain(others).collect();

        let all: usize = strips.iter().map(|strip| strip.chunk.len()).sum();
        // The rest of a PNG is a hundred bytes.
        let mut out = Vec::with_capacity(all + 128);
        out.extend(b"\x89PNG\r\n\x1a\n");
        chunk(&mut out, b"IHDR", |out| {
            out.extend(full_w.to_be_bytes());
            out.extend(full_h.to_be_bytes());
            // Eight bits a channel, RGB, no interlacing.
            out.extend([8, 2, 0, 0, 0]);
        });
        if picture.framed() {
            chunk(&mut out, b"tRNS", |out| {
                out.extend(CLEAR.map(|c| [0, c]).as_flattened())
            });
        }
        let mut sum = 1;
        for strip in strips {
            sum = joined(sum, strip.sum, strip.len);
            out.extend(&strip.chunk);
            self.spare.push(strip.chunk);
        }
        // The stream may go on in a chunk of its own.
        chunk(&mut out, b"IDAT", |out| out.extend(sum.to_be_bytes()));
        chunk(&mut out, b"IEND", |_| ());
        (out, Arc::into_inner(picture).map(|p| p.rgba).unwrap_or_default())
    }
}

/// A chunk around what `fill` writes.
fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], fill: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.extend([0; 4]);
    out.extend(kind);
    fill(out);
    let len = (out.len() - start - 8) as u32;
    out[start..start + 4].copy_from_slice(&len.to_be_bytes());
    let sum = crc32fast::hash(&out[start + 4..]);
    out.extend(sum.to_be_bytes());
}

/// The Adler-32 sum of two pieces from the sum of each.
fn joined(first: u32, second: u32, second_len: usize) -> u32 {
    const BASE: u64 = 65521;
    let (a1, b1) = (u64::from(first & 0xffff), u64::from(first >> 16));
    let (a2, b2) = (u64::from(second & 0xffff), u64::from(second >> 16));
    let len = second_len as u64 % BASE;
    let a = (a1 + a2 + BASE - 1) % BASE;
    let b = (b1 + b2 + len * a1 + BASE - len) % BASE;
    (b << 16 | a) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read a PNG of RGB rows back, checking every sum on the way.
    fn decode(png: &[u8]) -> (u32, u32, Option<Vec<u8>>, Vec<[u8; 3]>) {
        let mut rest = png.strip_prefix(b"\x89PNG\r\n\x1a\n").unwrap();
        let number = |b: &[u8]| u32::from_be_bytes(b[..4].try_into().unwrap());
        let (mut size, mut clear, mut data) = ((0, 0), None, Vec::new());
        while !rest.is_empty() {
            let len = number(rest) as usize;
            let (kind, body) = rest[4..8 + len].split_at(4);
            assert_eq!(crc32fast::hash(&rest[4..8 + len]), number(&rest[8 + len..]));
            match kind {
                b"IHDR" => size = (number(body), number(&body[4..])),
                b"tRNS" => clear = Some(body.to_vec()),
                b"IDAT" => data.extend_from_slice(body),
                _ => assert_eq!(kind, b"IEND"),
            }
            rest = &rest[12 + len..];
        }
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib(&data).unwrap();
        let len = size.0 as usize * 3;
        let mut above = vec![0u8; len];
        let mut pixels = Vec::new();
        for row in raw.chunks_exact(len + 1) {
            let mut line = row[1..].to_vec();
            for i in 0..len {
                let left = if i < 3 { 0 } else { line[i - 3] };
                line[i] = line[i].wrapping_add(match row[0] {
                    1 => left,
                    2 => above[i],
                    kind => panic!("filter {kind}"),
                });
            }
            pixels.extend(line.as_chunks::<3>().0);
            above = line;
        }
        assert_eq!(pixels.len(), size.0 as usize * size.1 as usize);
        (size.0, size.1, clear, pixels)
    }

    /// Smooth, with noise in every third row and some of the clear colour.
    fn picture(width: u32, height: u32) -> Vec<u8> {
        let mut seed = 1u32;
        (0..width * height)
            .flat_map(|i| {
                let (x, y) = (i % width, i / width);
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let noise = if y % 3 == 0 { (seed >> 16) as u8 } else { 0 };
                let [r, g, b] = if x == y {
                    CLEAR
                } else {
                    [(x / 3) as u8, (y / 2) as u8 ^ noise, noise]
                };
                [r, g, b, 255]
            })
            .collect()
    }

    fn colours(rgba: &[u8]) -> Vec<[u8; 3]> {
        rgba.as_chunks::<4>().0.iter().map(|p| [p[0], p[1], p[2]]).collect()
    }

    #[test]
    fn a_picture_of_any_size_reads_back_as_it_was() {
        // One after the other, as the pictures of a film.
        let mut encoder = Encoder::new();
        for (w, h) in [(1280, 720), (1, 1), (3, 2), (1, 700), (700, 1), (333, 97), (1280, 720)] {
            for effort in [Effort::Small, Effort::Fast] {
                let rgba = picture(w, h);
                let (png, back) = encoder.encode(rgba.clone(), w, Margins::default(), effort);
                assert!(back == rgba, "{w}x{h}");
                let (dw, dh, clear, pixels) = decode(&png);
                assert_eq!((dw, dh, clear), (w, h, None));
                assert!(pixels == colours(&rgba), "{w}x{h}");
            }
        }
    }

    #[test]
    fn no_picture_is_a_png_too() {
        for (rgba, width) in [(vec![], 0), (vec![], 9), (vec![0; 40], 0)] {
            let (png, _) = Encoder::new().encode(rgba, width, Margins::default(), Effort::Fast);
            decode(&png);
        }
    }

    #[test]
    fn margins_are_clear_and_the_picture_is_not() {
        let margins = Margins {
            left: 5,
            top: 3,
            right: 7,
            bottom: 2,
        };
        let (w, h) = (640u32, 360u32);
        let rgba = picture(w, h);
        let (dw, dh, clear, pixels) = decode(&Encoder::new().encode(rgba.clone(), w, margins, Effort::Fast).0);
        assert_eq!((dw, dh), (w + 12, h + 5));
        assert_eq!(clear.as_deref(), Some(&[0, 1, 0, 0, 0, 1][..]));
        let own = colours(&rgba);
        for (i, pixel) in pixels.iter().enumerate() {
            let (x, y) = (i as u32 % dw, i as u32 / dw);
            let inside = (5..5 + w).contains(&x) && (3..3 + h).contains(&y);
            let expected = match inside.then(|| own[((y - 3) * w + x - 5) as usize]) {
                Some(CLEAR) => [1, 1, 1],
                Some(colour) => colour,
                None => CLEAR,
            };
            assert_eq!(*pixel, expected, "{x},{y}");
        }
    }
}
