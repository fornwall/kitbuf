//! Kitty graphics protocol output: PNG encoding, damage tracking and commands.
//!
//! A single image is placed covering the whole screen below the text layer.
//! Later frames only send the rectangles that changed, as edits of the image's
//! root frame through the animation protocol (`a=f,r=1`). Changed rectangles
//! are found per horizontal band, and the bands are PNG encoded in parallel.

use std::thread;

use miniz_oxide::deflate::compress_to_vec_zlib;

/// Image id used when probing for protocol support.
pub(crate) const PROBE_ID: u32 = 0x6b62_fffe;
/// First image id used for the canvas.
const FIRST_ID: u32 = 0x6b62_0001;
/// zlib level: frames are optimized for size, since bandwidth is what limits
/// the frame rate over ssh, and encoding happens in parallel.
const ZLIB_LEVEL: u8 = 6;
/// Upper limit of bands encoded in parallel (and so of frame edits per frame).
const MAX_BANDS: usize = 8;
/// Below text and below cells with a non-default background color, so text drawn
/// over the canvas shows its background (anything below `i32::MIN / 2` does that).
const Z_INDEX: i32 = i32::MIN / 2 - 1;
/// Bands are at least this many rows tall.
const MIN_BAND_HEIGHT: usize = 64;
/// Frames between comparisons of the PNG filters in each band.
const COMPARE_EVERY: usize = 8;
/// PNG filter types: none, sub (difference to the pixel on the left) and up
/// (difference to the pixel above). Up suits gradients, sub horizontal ones,
/// and none can be best for areas with few colors.
const NONE: u8 = 0;
const SUB: u8 = 1;
pub(crate) const UP: u8 = 2;

/// A rectangle in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

/// Placement of the canvas image on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Layout {
    pub width: usize,
    pub height: usize,
    pub cols: u16,
    pub rows: u16,
}

/// Appends a graphics command, splitting the base64 payload into chunks of at
/// most 4096 bytes. Chunks after the first get the `more` keys: just `q` if
/// any, except for animation frames, which also need `a=f`.
fn command(out: &mut Vec<u8>, keys: &str, more: &str, payload: &[u8]) {
    const RAW_CHUNK: usize = 3072;
    let (mut keys, mut rest) = (keys, payload);
    loop {
        let (chunk, tail) = rest.split_at(rest.len().min(RAW_CHUNK));
        out.extend_from_slice(b"\x1b_G");
        out.extend_from_slice(keys.as_bytes());
        if !keys.is_empty() {
            out.push(b',');
        }
        out.extend_from_slice(if tail.is_empty() { b"m=0;" } else { b"m=1;" });
        base64(chunk, out);
        out.extend_from_slice(b"\x1b\\");
        if tail.is_empty() {
            break;
        }
        (keys, rest) = (more, tail);
    }
}

/// Appends the queries probing for graphics and animation support.
pub(crate) fn probe(out: &mut Vec<u8>) {
    let id = PROBE_ID;
    let pixel = [0, 0, 0];
    command(out, &format!("a=t,i={id},f=24,s=1,v=1,t=d"), "", &pixel);
    command(
        out,
        &format!("a=f,i={id},r=1,f=24,s=1,v=1,X=1"),
        "a=f",
        &pixel,
    );
    delete(out, id);
}

/// Appends the command deleting an image and freeing its data.
pub(crate) fn delete(out: &mut Vec<u8>, id: u32) {
    command(out, &format!("a=d,d=I,i={id},q=2"), "q=2", &[]);
}

/// Keeps track of the image on screen and turns frames into commands.
#[derive(Debug)]
pub(crate) struct Renderer {
    image: Option<(u32, Layout)>,
    next_id: u32,
    /// The last frame sent, used to find what changed.
    prev: Vec<u32>,
    threads: usize,
    /// Per band, the PNG filter that compressed best when last compared.
    filters: [u8; MAX_BANDS],
    frames: usize,
}

impl Renderer {
    pub(crate) fn new() -> Self {
        Self {
            image: None,
            next_id: FIRST_ID,
            prev: Vec::new(),
            threads: crate::sys::cpus(),
            filters: [UP; MAX_BANDS],
            frames: 0,
        }
    }

    /// The id of the image currently on screen.
    pub(crate) fn image_id(&self) -> Option<u32> {
        self.image.map(|(id, _)| id)
    }

    /// Appends the commands updating the screen to `pixels`, then keeps
    /// `pixels` as the new reference frame and returns the previous one.
    pub(crate) fn frame(
        &mut self,
        pixels: Vec<u32>,
        layout: Layout,
        out: &mut Vec<u8>,
    ) -> Vec<u32> {
        let Layout {
            width,
            height,
            cols,
            rows,
        } = layout;
        let (id, fresh) = match self.image {
            Some((id, l)) if l == layout => (id, false),
            old => {
                // A new blank image placed over the whole screen, below the text.
                let id = self.next_id;
                self.next_id = if id == PROBE_ID - 1 { FIRST_ID } else { id + 1 };
                let rect = Rect {
                    x: 0,
                    y: 0,
                    w: width,
                    h: height,
                };
                let blank = png(&vec![0; width * height], width, rect, NONE);
                out.extend_from_slice(b"\x1b[2J\x1b[H");
                let keys = format!("a=T,i={id},p=1,f=100,c={cols},r={rows},C=1,z={Z_INDEX},q=2");
                command(out, &keys, "q=2", &blank);
                if let Some((old, _)) = old {
                    delete(out, old);
                }
                self.image = Some((id, layout));
                (id, true)
            }
        };

        let bands = (height / MIN_BAND_HEIGHT).clamp(1, self.threads.min(MAX_BANDS));
        let band_height = height.div_ceil(bands);
        let dirty: Vec<(usize, Rect)> = (0..height)
            .step_by(band_height.max(1))
            .enumerate()
            .filter_map(|(band, y)| {
                let y1 = (y + band_height).min(height);
                let rect = if fresh {
                    Some(Rect {
                        x: 0,
                        y,
                        w: width,
                        h: y1 - y,
                    })
                } else {
                    damage(&self.prev, &pixels, width, y, y1)
                };
                rect.map(|r| (band, r))
            })
            .collect();

        // A band tends to keep showing the same kind of content, and so to
        // compress best with the same filter: now and then, try one of the
        // others in turn, and keep whichever compresses better.
        let round = self.frames / COMPARE_EVERY;
        let compare = self.frames.is_multiple_of(COMPARE_EVERY);
        self.frames = self.frames.wrapping_add(1);
        let (filters, frame) = (self.filters, &pixels);
        let encode_band = move |(band, rect): (usize, Rect)| {
            let filter = filters[band];
            let data = png(frame, width, rect, filter);
            if compare {
                let other = (filter + 1 + (round % 2) as u8) % 3;
                let alternative = png(frame, width, rect, other);
                if alternative.len() < data.len() {
                    return (alternative, other);
                }
            }
            (data, filter)
        };
        let mut encoded = vec![(Vec::new(), NONE); dirty.len()];
        thread::scope(|s| {
            // Threads encode all bands but the first, which this thread does.
            let mut bands = encoded.iter_mut().zip(&dirty);
            let first = bands.next();
            for (slot, &band) in bands {
                s.spawn(move || *slot = encode_band(band));
            }
            if let Some((slot, &band)) = first {
                *slot = encode_band(band);
            }
        });
        for (&(band, rect), (data, filter)) in dirty.iter().zip(encoded) {
            self.filters[band] = filter;
            let keys = format!("a=f,i={id},r=1,x={},y={},f=100,X=1,q=2", rect.x, rect.y);
            command(out, &keys, "a=f,q=2", &data);
        }
        std::mem::replace(&mut self.prev, pixels)
    }
}

/// The bounding box of the pixels that differ between two frames in rows `y0..y1`.
fn damage(prev: &[u32], cur: &[u32], width: usize, y0: usize, y1: usize) -> Option<Rect> {
    let mut bounds: Option<(usize, usize, usize, usize)> = None;
    for y in y0..y1 {
        let a = &prev[y * width..(y + 1) * width];
        let b = &cur[y * width..(y + 1) * width];
        if a == b {
            continue;
        }
        let changed = |(p, q): (&u32, &u32)| p != q;
        let first = a.iter().zip(b).position(changed).unwrap_or(0);
        let last = a.iter().zip(b).rposition(changed).map_or(width, |x| x + 1);
        bounds = Some(match bounds {
            None => (first, last, y, y + 1),
            Some((x0, x1, top, _)) => (x0.min(first), x1.max(last), top, y + 1),
        });
    }
    bounds.map(|(x0, x1, top, bottom)| Rect {
        x: x0,
        y: top,
        w: x1 - x0,
        h: bottom - top,
    })
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(data: &[u8], out: &mut Vec<u8>) {
    let quad = |[a, b, c]: [u8; 3]| {
        let n = u32::from(a) << 16 | u32::from(b) << 8 | u32::from(c);
        [18, 12, 6, 0].map(|s| BASE64[(n >> s & 63) as usize])
    };
    out.reserve(data.len().div_ceil(3) * 4);
    let (chunks, rest) = data.as_chunks::<3>();
    for &chunk in chunks {
        out.extend(quad(chunk));
    }
    if !rest.is_empty() {
        let mut tail = [0; 3];
        tail[..rest.len()].copy_from_slice(rest);
        let mut last = quad(tail);
        last[rest.len() + 1..].fill(b'=');
        out.extend(last);
    }
}

const CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 0 {
                c >> 1
            } else {
                0xedb8_8320 ^ (c >> 1)
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0, |c, &b| {
        CRC_TABLE[((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8)
    })
}

fn png_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// The distinct pixels, sorted, unless there are more than 256.
fn palette<'a>(rows: impl Iterator<Item = &'a [u32]>) -> Option<Vec<u32>> {
    let mut colors = Vec::new();
    let mut last = None;
    for &p in rows.flatten() {
        if last != Some(p) {
            last = Some(p);
            if let Err(i) = colors.binary_search(&p) {
                if colors.len() == 256 {
                    return None;
                }
                colors.insert(i, p);
            }
        }
    }
    Some(colors)
}

/// Encodes a rectangle of `0x00RRGGBB` pixels as a PNG, with the same filter
/// type for every row.
///
/// Up to 256 colors are sent as indices into a palette, packed into as few
/// bits as they fit in. The palette is sorted, so that similar colors tend to
/// get close indices, which the filters can then predict.
pub(crate) fn png(pixels: &[u32], stride: usize, rect: Rect, filter: u8) -> Vec<u8> {
    let rows = (rect.y..rect.y + rect.h).map(|y| &pixels[y * stride + rect.x..][..rect.w]);
    let palette = palette(rows.clone());
    let bits: usize = palette.as_ref().map_or(24, |p| match p.len() {
        0..=2 => 1,
        3..=4 => 2,
        5..=16 => 4,
        _ => 8,
    });
    // Filters work on bytes, with whole pixels to the left when they fit.
    let bpp = bits.div_ceil(8);
    let row_len = (rect.w * bits).div_ceil(8);
    let mut filtered = Vec::with_capacity((row_len + 1) * rect.h);
    let mut prev = vec![0; row_len];
    let mut cur = vec![0; row_len];
    for row in rows {
        match &palette {
            Some(colors) => {
                cur.fill(0);
                let mut last = (colors[0], 0);
                for (x, &p) in row.iter().enumerate() {
                    if p != last.0 {
                        last = (p, colors.partition_point(|&c| c < p) as u8);
                    }
                    let bit = x * bits;
                    cur[bit / 8] |= last.1 << (8 - bits - bit % 8);
                }
            }
            None => {
                for (dst, &p) in cur.as_chunks_mut::<3>().0.iter_mut().zip(row) {
                    dst.copy_from_slice(&p.to_be_bytes()[1..]);
                }
            }
        }
        filtered.push(filter);
        match filter {
            UP => filtered.extend(cur.iter().zip(&prev).map(|(c, p)| c.wrapping_sub(*p))),
            SUB => {
                // The first pixel has nothing on its left.
                filtered.extend_from_slice(&cur[..bpp]);
                filtered.extend(cur[bpp..].iter().zip(&cur).map(|(c, l)| c.wrapping_sub(*l)));
            }
            _ => filtered.extend_from_slice(&cur),
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    let mut ihdr = [0; 13];
    ihdr[..4].copy_from_slice(&(rect.w as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(rect.h as u32).to_be_bytes());
    ihdr[8] = bits.min(8) as u8; // bit depth
    ihdr[9] = if palette.is_some() { 3 } else { 2 }; // indexed or truecolor
    let idat = compress_to_vec_zlib(&filtered, ZLIB_LEVEL);
    let mut out = Vec::with_capacity(idat.len() + 64 + 3 * 256);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    png_chunk(&mut out, *b"IHDR", &ihdr);
    if let Some(colors) = &palette {
        let plte: Vec<u8> = colors
            .iter()
            .flat_map(|c| {
                let [_, r, g, b] = c.to_be_bytes();
                [r, g, b]
            })
            .collect();
        png_chunk(&mut out, *b"PLTE", &plte);
    }
    png_chunk(&mut out, *b"IDAT", &idat);
    png_chunk(&mut out, *b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_and_crc_match_reference() {
        for (input, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ] {
            let mut out = Vec::new();
            base64(input.as_bytes(), &mut out);
            assert_eq!(out, expected.as_bytes(), "base64 of {input:?}");
        }
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    /// The bit depth, color type, palette and filtered rows of a PNG, after
    /// checking its signature and checksums.
    fn decode(data: &[u8]) -> (u8, u8, Vec<u8>, Vec<u8>) {
        assert_eq!(&data[..8], b"\x89PNG\r\n\x1a\n", "signature");
        let (mut header, mut palette, mut rows) = (Vec::new(), Vec::new(), Vec::new());
        let mut rest = &data[8..];
        while let Some((len, tail)) = rest.split_first_chunk::<4>() {
            let (chunk, tail) = tail.split_at(4 + u32::from_be_bytes(*len) as usize);
            let (crc, tail) = tail.split_first_chunk::<4>().expect("checksum");
            assert_eq!(crc32(chunk).to_be_bytes(), *crc, "checksum");
            let (kind, body) = chunk.split_at(4);
            match kind {
                b"IHDR" => header = body.to_vec(),
                b"PLTE" => palette = body.to_vec(),
                b"IDAT" => {
                    rows = miniz_oxide::inflate::decompress_to_vec_zlib(body).expect("valid zlib");
                }
                _ => {}
            }
            rest = tail;
        }
        (header[8], header[9], palette, rows)
    }

    #[test]
    fn png_has_true_color_above_256_colors() {
        // Two rows of 257 colors: blue counting up, then the same with red.
        let pixels: Vec<u32> = (0..2 * 257)
            .map(|i| ((i / 257) << 16) | (i % 257))
            .collect();
        let row = |i: u32| [0, (i >> 8) as u8, i as u8];
        let rect = Rect {
            x: 0,
            y: 0,
            w: 257,
            h: 2,
        };
        let mut up = vec![UP];
        up.extend((0..257).flat_map(row));
        up.push(UP);
        up.extend([1, 0, 0].repeat(257));
        assert_eq!(decode(&png(&pixels, 257, rect, UP)), (8, 2, vec![], up));
        let mut sub = vec![SUB, 0, 0, 0];
        sub.extend([0, 0, 1].repeat(255));
        sub.extend([0, 1, 1]);
        let rect = Rect { h: 1, ..rect };
        assert_eq!(decode(&png(&pixels, 257, rect, SUB)), (8, 2, vec![], sub));
    }

    #[test]
    fn png_packs_palette_indices() {
        let pixels = [0x0011_2233, 0x0044_5566, 0x0077_8899, 0x00aa_bbcc];
        let column = Rect {
            x: 1,
            y: 0,
            w: 1,
            h: 2,
        };
        let palette = vec![0x44, 0x55, 0x66, 0xaa, 0xbb, 0xcc];
        // One bit per pixel: index 0, then index 1.
        let plain = vec![NONE, 0, NONE, 0x80];
        assert_eq!(
            decode(&png(&pixels, 2, column, NONE)),
            (1, 3, palette, plain)
        );
        // Two bits per pixel, sorted by color: indices 0 1, then 2 3.
        let square = Rect {
            x: 0,
            w: 2,
            ..column
        };
        let palette = (0x11..=0xcc).step_by(0x11).collect();
        let up = vec![UP, 0b0001_0000, UP, 0b1010_0000];
        assert_eq!(decode(&png(&pixels, 2, square, UP)), (2, 3, palette, up));
        // A byte per pixel from 17 colors, so sub takes the byte on the left.
        let pixels: Vec<u32> = (0..17).rev().collect();
        let row = Rect {
            x: 0,
            y: 0,
            w: 17,
            h: 1,
        };
        let (depth, kind, palette, sub) = decode(&png(&pixels, 17, row, SUB));
        assert_eq!((depth, kind, palette.len()), (8, 3, 3 * 17), "header");
        let mut expected = vec![SUB, 16];
        expected.extend([0xff; 16]);
        assert_eq!(sub, expected, "indices 16 down to 0");
    }

    #[test]
    fn damage_finds_bounding_box() {
        let prev = vec![0; 16];
        let mut cur = prev.clone();
        assert_eq!(damage(&prev, &cur, 4, 0, 4), None);
        cur[4 + 2] = 1;
        cur[2 * 4 + 1] = 1;
        assert_eq!(
            damage(&prev, &cur, 4, 0, 4),
            Some(Rect {
                x: 1,
                y: 1,
                w: 2,
                h: 2
            })
        );
        assert_eq!(
            damage(&prev, &cur, 4, 2, 4),
            Some(Rect {
                x: 1,
                y: 2,
                w: 1,
                h: 1
            })
        );
    }

    #[test]
    fn commands_are_chunked() {
        let mut out = Vec::new();
        command(&mut out, "a=d,i=1", "q=2", &[]);
        // The spec requires a=f on every chunk of animation frame data.
        command(&mut out, "a=f,i=1", "a=f,q=2", &[0; 5000]);
        let expected = format!(
            "\x1b_Ga=d,i=1,m=0;\x1b\\\x1b_Ga=f,i=1,m=1;{}\x1b\\\x1b_Ga=f,q=2,m=0;{}=\x1b\\",
            "A".repeat(4096),
            "A".repeat(2571),
        );
        assert_eq!(String::from_utf8(out).expect("ascii"), expected);
    }

    #[test]
    fn unchanged_frames_send_nothing() {
        let layout = Layout {
            width: 8,
            height: 130,
            cols: 2,
            rows: 2,
        };
        let mut renderer = Renderer::new();
        let mut out = Vec::new();
        renderer.frame(vec![7; 8 * 130], layout, &mut out);
        assert!(!out.is_empty(), "first frame creates the image");
        out.clear();
        renderer.frame(vec![7; 8 * 130], layout, &mut out);
        assert!(out.is_empty(), "nothing changed");
        let mut changed = vec![7; 8 * 130];
        changed[100 * 8 + 3] = 0;
        renderer.frame(changed, layout, &mut out);
        let text = String::from_utf8(out).expect("ascii");
        assert!(
            text.contains(&format!("a=f,i={FIRST_ID},r=1,x=3,y=100,")),
            "edits one pixel: {text}"
        );
    }
}
