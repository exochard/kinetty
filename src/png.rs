//! PNG, for pictures that cross a network and for pictures that are kept.
//!
//! Every strip of rows is compressed on a thread of its own and ends on a
//! byte, so the strips join into one stream.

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

/// The least work, for a picture that is late already, and more of it for one
/// that is kept.
pub const FAST: i32 = 1;
pub const SMALL: i32 = 6;

/// Encode opaque `rgba` rows of `width` pixels.
pub fn encode(rgba: &[u8], width: u32, margins: Margins, level: i32) -> Vec<u8> {
    let Margins {
        left,
        top,
        right,
        bottom,
    } = margins;
    let height = (rgba.len() / 4 / width.max(1) as usize) as u32;
    let (full_w, full_h) = (left + width + right, top + height + bottom);
    let framed = margins != Margins::default();

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut head = [full_w.to_be_bytes(), full_h.to_be_bytes()].concat();
    // Eight bits a channel, RGB, no interlacing.
    head.extend([8, 2, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &head);
    if framed {
        let clear = CLEAR.map(|c| [0, c]);
        chunk(&mut out, b"tRNS", clear.as_flattened());
    }

    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get().div_ceil(2))
        .min(4);
    let strips = (full_w as usize * full_h as usize / STRIP).clamp(1, threads);
    let rows = |i: usize| full_h * i as u32 / strips as u32;
    let row = |y: u32, line: &mut [u8]| {
        for pixel in line.as_chunks_mut::<3>().0 {
            *pixel = CLEAR;
        }
        let Some(y) = y.checked_sub(top).filter(|y| *y < height) else {
            return;
        };
        let from = &rgba[y as usize * width as usize * 4..][..width as usize * 4];
        let to = &mut line[left as usize * 3..][..width as usize * 3];
        for (to, from) in to.as_chunks_mut::<3>().0.iter_mut().zip(from.as_chunks::<4>().0) {
            to.copy_from_slice(&from[..3]);
        }
        if framed {
            for pixel in to.as_chunks_mut::<3>().0 {
                if *pixel == CLEAR {
                    pixel[1] = 1;
                }
            }
        }
    };
    let strip = |i: usize| {
        let filtered = filter(rows(i)..rows(i + 1), full_w as usize * 3, &row);
        let flags = create_comp_flags_from_zip_params(level, -15, 0) | deflate_flags::TDEFL_COMPUTE_ADLER32;
        let mut deflate = CompressorOxide::new(flags);
        let mut data = Vec::with_capacity(filtered.len() / 2);
        let flush = if i + 1 == strips {
            TDEFLFlush::Finish
        } else {
            TDEFLFlush::Sync
        };
        compress_to_output(&mut deflate, &filtered, flush, |bytes| {
            data.extend_from_slice(bytes);
            true
        });
        (data, deflate.adler32(), filtered.len())
    };
    let done: Vec<_> = std::thread::scope(|scope| {
        let strip = &strip;
        let others: Vec<_> = (1..strips).map(|i| scope.spawn(move || strip(i))).collect();
        let first = strip(0);
        std::iter::once(first)
            .chain(others.into_iter().map(|t| t.join().expect("a strip")))
            .collect()
    });

    let mut sum = 1;
    let count = done.len();
    for (i, (mut data, own, len)) in done.into_iter().enumerate() {
        sum = joined(sum, own, len);
        if i == 0 {
            data.splice(0..0, [0x78, 0x01]);
        }
        if i + 1 == count {
            data.extend(sum.to_be_bytes());
        }
        chunk(&mut out, b"IDAT", &data);
    }
    chunk(&mut out, b"IEND", &[]);
    out
}

/// Each row as its difference to the row above or to the pixel before,
/// whichever is smaller.
fn filter(rows: std::ops::Range<u32>, len: usize, row: &impl Fn(u32, &mut [u8])) -> Vec<u8> {
    let mut out = vec![0; rows.len() * (len + 1)];
    let [mut above, mut line, mut other] = [(); 3].map(|()| vec![0; len]);
    if let Some(y) = rows.start.checked_sub(1) {
        row(y, &mut above);
    }
    let size = |v: &[u8]| v.iter().map(|b| u32::from((*b as i8).unsigned_abs())).sum::<u32>();
    for (y, out) in rows.zip(out.chunks_exact_mut(len + 1)) {
        row(y, &mut line);
        let (kind, up) = out.split_at_mut(1);
        for ((d, a), b) in up.iter_mut().zip(&line).zip(&above) {
            *d = a.wrapping_sub(*b);
        }
        other[..3].copy_from_slice(&line[..3]);
        for ((d, a), b) in other[3..].iter_mut().zip(&line[3..]).zip(&line) {
            *d = a.wrapping_sub(*b);
        }
        kind[0] = 2;
        if size(&other) < size(up) {
            kind[0] = 1;
            up.copy_from_slice(&other);
        }
        std::mem::swap(&mut above, &mut line);
    }
    out
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(kind);
    out.extend(data);
    let mut crc = crc32fast::Hasher::new();
    crc.update(kind);
    crc.update(data);
    out.extend(crc.finalize().to_be_bytes());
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
        for (w, h) in [(1, 1), (3, 2), (1, 700), (700, 1), (333, 97), (1280, 720)] {
            let rgba = picture(w, h);
            let (dw, dh, clear, pixels) = decode(&encode(&rgba, w, Margins::default(), SMALL));
            assert_eq!((dw, dh, clear), (w, h, None));
            assert!(pixels == colours(&rgba), "{w}x{h}");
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
        let (dw, dh, clear, pixels) = decode(&encode(&rgba, w, margins, FAST));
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
