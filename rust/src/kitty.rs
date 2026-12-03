//! Kitty graphics protocol output: PNG encoding, damage tracking and commands.
//!
//! A single image is placed covering the whole screen below the text layer.
//! Later frames only send the rectangles that changed, as edits of the image's
//! root frame through the animation protocol (`a=f,r=1`). Changed rectangles
//! are found per horizontal band. Small edits carry raw RGB bytes and larger
//! rectangles are PNG encoded in parallel.

use std::io::Write as _;
use std::thread;

use miniz_oxide::deflate::compress_to_vec_zlib;

/// Image id used when probing for protocol support.
pub(crate) const PROBE_ID: u32 = 0x6b62_fffe;
/// Image id used for the canvas, including while a frame is only partly written.
const CANVAS_ID: u32 = 0x6b62_0001;
/// zlib level: frames are optimized for size, since bandwidth is what limits
/// the frame rate over ssh, and encoding happens in parallel.
const ZLIB_LEVEL: u8 = 6;
/// Up to this many raw RGB pixels fit in less space than the PNG headers alone.
const RAW_PIXELS: usize = 16;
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
const UP: u8 = 2;

/// Only the low three bytes of a pixel are visible.
const RGB_MASK: u32 = 0x00ff_ffff;

/// A rectangle in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Rect {
    const fn full(w: usize, h: usize) -> Self {
        Self { x: 0, y: 0, w, h }
    }

    fn rows(self, pixels: &[u32], stride: usize) -> impl Iterator<Item = &[u32]> + Clone {
        pixels[self.y * stride..]
            .chunks_exact(stride)
            .take(self.h)
            .map(move |row| &row[self.x..self.x + self.w])
    }
}

/// Placement of the canvas image on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Layout {
    pub width: usize,
    pub height: usize,
    pub cols: u16,
    pub rows: u16,
}

/// Finishes a graphics command with up to 4096 base64 bytes per chunk.
/// Later chunks start with the supplied continuation header.
fn payload(out: &mut Vec<u8>, continuation: &[u8], mut rest: &[u8]) {
    const RAW_CHUNK: usize = 3072;
    loop {
        let (chunk, tail) = rest.split_at(rest.len().min(RAW_CHUNK));
        out.extend_from_slice(if tail.is_empty() { b",m=0;" } else { b",m=1;" });
        base64(chunk, out);
        out.extend_from_slice(b"\x1b\\");
        if tail.is_empty() {
            break;
        }
        out.extend_from_slice(continuation);
        rest = tail;
    }
}

/// Probes graphics and frame edits with a single black RGB pixel (base64 AAAA).
pub(crate) fn probe(out: &mut Vec<u8>) {
    write!(
        out,
        "\x1b_Ga=t,i={PROBE_ID},f=24,s=1,v=1,t=d,m=0;AAAA\x1b\\\
         \x1b_Ga=f,i={PROBE_ID},r=1,f=24,s=1,v=1,X=1,m=0;AAAA\x1b\\"
    )
    .ok();
    delete(out, PROBE_ID);
}

/// A tagged reply confirms that the terminal reached this point in the stream.
pub(crate) fn query(out: &mut Vec<u8>, id: u32) {
    write!(out, "\x1b_Ga=q,i={id},f=24,s=1,v=1;AAAA\x1b\\").ok();
}

pub(crate) fn delete_canvas(out: &mut Vec<u8>) {
    delete(out, CANVAS_ID);
}

/// Appends the command deleting an image and freeing its data.
fn delete(out: &mut Vec<u8>, id: u32) {
    write!(out, "\x1b_Ga=d,d=I,i={id},q=2,m=0;\x1b\\").ok();
}

/// Keeps track of the image on screen and turns frames into commands.
#[derive(Debug)]
pub(crate) struct Renderer {
    layout: Option<Layout>,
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
            layout: None,
            prev: Vec::new(),
            threads: crate::sys::cpus(),
            filters: [UP; MAX_BANDS],
            frames: 0,
        }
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
        if self.layout != Some(layout) {
            // Replace the canvas inside the synchronized update.
            if self.layout.is_some() {
                delete_canvas(out);
            }
            self.layout = Some(layout);
            self.prev.clear();
            self.prev.resize(pixels.len(), 0);
            let (blank, _) = png(&self.prev, width, Rect::full(width, height), NONE, None);
            out.extend_from_slice(b"\x1b[2J\x1b[H");
            write!(
                out,
                "\x1b_Ga=T,i={CANVAS_ID},p=1,f=100,c={cols},r={rows},C=1,z={Z_INDEX},q=2"
            )
            .ok();
            payload(out, b"\x1b_Gq=2", &blank);
        }

        let bands = (height / MIN_BAND_HEIGHT).clamp(1, self.threads.min(MAX_BANDS));
        let band_height = height.div_ceil(bands);
        let mut dirty = Vec::new();
        for (band, filter) in self.filters[..bands].iter_mut().enumerate() {
            let y = band * band_height;
            let Some(rect) = damage(&self.prev, &pixels, width, y, (y + band_height).min(height))
            else {
                continue;
            };
            if rect.w * rect.h <= RAW_PIXELS {
                edit_header(out, rect);
                write!(out, "f=24,s={},v={}", rect.w, rect.h).ok();
                let mut rgb = [0; RAW_PIXELS * 3];
                let data = &mut rgb[..rect.w * rect.h * 3];
                for (row, dst) in rect.rows(&pixels, width).zip(data.chunks_mut(rect.w * 3)) {
                    rgb_bytes(row, dst);
                }
                payload(out, b"\x1b_Ga=f,q=2", data);
            } else {
                dirty.push((rect, filter, Vec::new()));
            }
        }

        // Periodically try another filter and keep the smaller encoding.
        let step = self
            .frames
            .is_multiple_of(COMPARE_EVERY)
            .then(|| 1 + (self.frames / COMPARE_EVERY % 2) as u8);
        self.frames = self.frames.wrapping_add(1);
        let encode = |(rect, filter, data): &mut (Rect, &mut u8, Vec<u8>)| {
            let other = step.map(|step| (**filter + step) % 3);
            (*data, **filter) = png(&pixels, width, *rect, **filter, other);
        };
        match dirty.as_mut_slice() {
            [] => {}
            [only] => encode(only),
            [first, rest @ ..] => thread::scope(|s| {
                for band in rest {
                    s.spawn(|| encode(band));
                }
                encode(first);
            }),
        }
        for (rect, _, data) in dirty {
            edit_header(out, rect);
            out.extend_from_slice(b"f=100");
            payload(out, b"\x1b_Ga=f,q=2", &data);
        }
        std::mem::replace(&mut self.prev, pixels)
    }
}

fn edit_header(out: &mut Vec<u8>, rect: Rect) {
    write!(
        out,
        "\x1b_Ga=f,i={CANVAS_ID},r=1,x={},y={},X=1,q=2,",
        rect.x, rect.y
    )
    .ok();
}

/// The bounding box of the pixels that differ between two frames in rows `y0..y1`.
fn damage(prev: &[u32], cur: &[u32], width: usize, y0: usize, y1: usize) -> Option<Rect> {
    let rows = |y: usize| {
        let start = y * width;
        (&prev[start..start + width], &cur[start..start + width])
    };
    // Reducing the XORs lets the compiler check whole spans with SIMD.
    let differs = |a: &[u32], b: &[u32]| {
        a.iter().zip(b).fold(0, |diff, (p, q)| diff | (p ^ q)) & RGB_MASK != 0
    };
    let mut changed = (y0..y1).filter(|&y| {
        let (a, b) = rows(y);
        differs(a, b)
    });
    let top = changed.next()?;
    let bottom = changed.next_back().unwrap_or(top);

    // Once a row establishes an edge, only pixels outside it can widen the box.
    let (mut left, mut right) = (width, 0);
    for y in top..=bottom {
        let (a, b) = rows(y);
        let changed = |(p, q): (&u32, &u32)| (p ^ q) & RGB_MASK != 0;
        if differs(&a[..left], &b[..left]) {
            left = a[..left].iter().zip(b).position(changed).unwrap_or(left);
        }
        if differs(&a[right..], &b[right..]) {
            right += a[right..]
                .iter()
                .zip(&b[right..])
                .rposition(changed)
                .map_or(0, |x| x + 1);
        }
        if left == 0 && right == width {
            break;
        }
    }
    Some(Rect {
        x: left,
        y: top,
        w: right - left,
        h: bottom - top + 1,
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
        out.extend_from_slice(&quad(chunk));
    }
    if !rest.is_empty() {
        let mut tail = [0; 3];
        tail[..rest.len()].copy_from_slice(rest);
        let mut last = quad(tail);
        last[rest.len() + 1..].fill(b'=');
        out.extend_from_slice(&last);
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

/// The sorted PNG palette, empty when truecolor is needed.
fn palette<'a>(rows: impl Iterator<Item = &'a [u32]>) -> Vec<u32> {
    let mut colors = Vec::new();
    let mut last = None;
    for p in rows.flatten().map(|p| p & RGB_MASK) {
        if last == Some(p) {
            continue;
        }
        last = Some(p);
        if let Err(i) = colors.binary_search(&p) {
            if colors.len() == 256 {
                return Vec::new();
            }
            colors.insert(i, p);
        }
    }
    colors
}

/// Encodes the whole canvas for a headless snapshot.
pub(crate) fn snapshot(pixels: &[u32], width: usize, height: usize) -> Vec<u8> {
    png(pixels, width, Rect::full(width, height), UP, None).0
}

/// Encodes a rectangle of `0x00RRGGBB` pixels as a PNG, with the same filter
/// type for every row. Returns the image and the filter used. When comparing
/// filters, both candidates compress the same packed pixels.
///
/// Up to 256 colors are sent as indices into a palette, packed into as few
/// bits as they fit in. The palette is sorted, so that similar colors tend to
/// get close indices, which the filters can then predict.
fn png(
    pixels: &[u32],
    stride: usize,
    rect: Rect,
    mut filter: u8,
    other: Option<u8>,
) -> (Vec<u8>, u8) {
    let rows = rect.rows(pixels, stride);
    let palette = palette(rows.clone());
    let bits: usize = match palette.len() {
        0 => 24,
        1..=2 => 1,
        3..=4 => 2,
        5..=16 => 4,
        _ => 8,
    };
    // Filters work on bytes, with whole pixels to the left when they fit.
    let bpp = bits.div_ceil(8);
    let row_len = (rect.w * bits).div_ceil(8);
    let mut scanlines = vec![0; (row_len + 1) * rect.h];
    for (row, scanline) in rows.zip(scanlines.chunks_exact_mut(row_len + 1)) {
        let cur = &mut scanline[1..];
        match palette.as_slice() {
            [] => rgb_bytes(row, cur),
            [_] => {} // Every index is already zero.
            colors => {
                let mut last = (colors[0], 0);
                for (x, p) in row.iter().map(|p| p & RGB_MASK).enumerate() {
                    if p != last.0 {
                        last = (p, colors.partition_point(|&c| c < p) as u8);
                    }
                    let bit = x * bits;
                    cur[bit / 8] |= last.1 << (8 - bits - bit % 8);
                }
            }
        }
    }
    let compress = |rows, filter| compress_rows(rows, row_len + 1, bpp, filter);
    let alternative = other.map(|f| (f, compress(scanlines.clone(), f)));
    let mut idat = compress(scanlines, filter);
    if let Some((f, data)) = alternative
        && data.len() < idat.len()
    {
        (filter, idat) = (f, data);
    }
    let mut ihdr = [0; 13];
    ihdr[..4].copy_from_slice(&(rect.w as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(rect.h as u32).to_be_bytes());
    ihdr[8] = bits.min(8) as u8; // bit depth
    ihdr[9] = if palette.is_empty() { 2 } else { 3 }; // indexed or truecolor
    let mut out = Vec::with_capacity(idat.len() + 69 + 3 * palette.len());
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    png_chunk(&mut out, *b"IHDR", &ihdr);
    if !palette.is_empty() {
        let mut bytes = [0; 3 * 256];
        let plte = &mut bytes[..palette.len() * 3];
        rgb_bytes(&palette, plte);
        png_chunk(&mut out, *b"PLTE", plte);
    }
    png_chunk(&mut out, *b"IDAT", &idat);
    png_chunk(&mut out, *b"IEND", &[]);
    (out, filter)
}

fn rgb_bytes(pixels: &[u32], bytes: &mut [u8]) {
    for (dst, &p) in bytes.as_chunks_mut::<3>().0.iter_mut().zip(pixels) {
        dst.copy_from_slice(&p.to_be_bytes()[1..]);
    }
}

/// Work backwards so each predictor still contains its original byte.
fn subtract_behind(bytes: &mut [u8], offset: usize) {
    for i in (offset..bytes.len()).rev() {
        bytes[i] = bytes[i].wrapping_sub(bytes[i - offset]);
    }
}

fn compress_rows(mut rows: Vec<u8>, stride: usize, bpp: usize, filter: u8) -> Vec<u8> {
    // All filter bytes start at zero, so UP can span row boundaries.
    if filter == UP {
        subtract_behind(&mut rows, stride);
    }
    if filter != NONE {
        for row in rows.chunks_exact_mut(stride) {
            row[0] = filter;
            if filter == SUB {
                subtract_behind(&mut row[1..], bpp);
            }
        }
    }
    compress_to_vec_zlib(&rows, ZLIB_LEVEL)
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
        let rect = Rect::full(257, 2);
        let mut up = vec![UP];
        up.extend((0..257).flat_map(row));
        up.push(UP);
        up.extend([1, 0, 0].repeat(257));
        assert_eq!(
            decode(&png(&pixels, 257, rect, UP, None).0),
            (8, 2, vec![], up)
        );
        let mut sub = vec![SUB, 0, 0, 0];
        sub.extend([0, 0, 1].repeat(255));
        sub.extend([0, 1, 1]);
        let rect = Rect { h: 1, ..rect };
        let (image, filter) = png(&pixels, 257, rect, NONE, Some(SUB));
        assert_eq!(filter, SUB, "the gradient compresses better with SUB");
        assert_eq!(decode(&image), (8, 2, vec![], sub));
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
            decode(&png(&pixels, 2, column, NONE, None).0),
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
        assert_eq!(
            decode(&png(&pixels, 2, square, UP, None).0),
            (2, 3, palette, up)
        );
        // Varying the padding byte must not expand the palette.
        let padded = [0x0011_2233, 0xff11_2233];
        let padded = decode(&snapshot(&padded, 2, 1));
        assert_eq!(padded, (1, 3, vec![0x11, 0x22, 0x33], vec![UP, 0]));
        // A byte per pixel from 17 colors, so sub takes the byte on the left.
        let pixels: Vec<u32> = (0..17).rev().collect();
        let row = Rect::full(17, 1);
        let (depth, kind, palette, sub) = decode(&png(&pixels, 17, row, SUB, None).0);
        assert_eq!((depth, kind, palette.len()), (8, 3, 3 * 17), "header");
        let mut expected = vec![SUB, 16];
        expected.extend([0xff; 16]);
        assert_eq!(sub, expected, "indices 16 down to 0");
    }

    #[test]
    fn damage_finds_bounding_box() {
        let prev = [0; 16];
        let mut cur = prev;
        cur.fill(0xff00_0000); // Padding alone is invisible.
        cur[0] = 1; // Outside the band.
        cur[4 + 2] = 1;
        cur[2 * 4 + 1] = 1;
        assert_eq!(
            damage(&prev, &cur, 4, 1, 4),
            Some(Rect {
                x: 1,
                y: 1,
                w: 2,
                h: 2
            })
        );
    }

    #[test]
    fn commands_are_chunked() {
        let mut out = Vec::new();
        // The spec requires a=f on every chunk of animation frame data.
        out.extend_from_slice(b"\x1b_Ga=f,i=1");
        payload(&mut out, b"\x1b_Ga=f,q=2", &[0; 5000]);
        let expected = format!(
            "\x1b_Ga=f,i=1,m=1;{}\x1b\\\x1b_Ga=f,q=2,m=0;{}=\x1b\\",
            "A".repeat(4096),
            "A".repeat(2571),
        );
        assert_eq!(String::from_utf8(out).expect("ascii"), expected);
    }

    #[test]
    fn frames_send_only_changed_bands() {
        let layout = Layout {
            width: 8,
            height: 192,
            cols: 2,
            rows: 3,
        };
        let mut renderer = Renderer::new();
        renderer.threads = 3;
        let mut pixels = vec![0xff00_0000; layout.width * layout.height];
        let mut out = Vec::new();
        renderer.frame(pixels.clone(), layout, &mut out);
        let placement = str::from_utf8(&out).expect("ASCII");
        assert!(placement.contains("a=T,"), "first frame places the image");
        assert!(
            !placement.contains("a=f,"),
            "the new image is already black"
        );

        pixels[4] = 0xff12_3456;
        pixels[130 * layout.width + 2] = 0x12_3456;
        out.clear();
        renderer.frame(pixels.clone(), layout, &mut out);
        let mut edits = str::from_utf8(&out).expect("ASCII").split("a=f,").skip(1);
        for position in [",x=4,y=0,", ",x=2,y=130,"] {
            let edit = edits.next().expect("frame edit");
            assert!(edit.contains(position), "{position}");
            assert!(edit.contains("f=24,s=1,v=1,m=0;EjRW"), "one raw RGB pixel");
        }
        assert!(edits.next().is_none(), "only two bands changed");

        out.clear();
        renderer.frame(pixels, layout, &mut out);
        assert!(out.is_empty(), "identical frames send no graphics commands");
    }
}
