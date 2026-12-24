//! Kitty graphics protocol output: PNG encoding, damage tracking and commands.
//!
//! A single image is placed covering the whole screen below the text layer.
//! Later frames only send the rectangles that changed, as edits of the image's
//! root frame through the animation protocol (`a=f,r=1`). Changed rectangles
//! are found per horizontal band and encoded in parallel. They are sent as PNG
//! images, with unchanged pixels transparent where that saves data, or as RGB
//! bytes if that is smaller. Before that, the terminal copies content that moved
//! to its new place (`a=c`), if it can.

use std::io::Write as _;
use std::ops::Range;
use std::thread;

use miniz_oxide::deflate::core::{
    CompressionStrategy, CompressorOxide, TDEFLFlush, compress_to_output,
    create_comp_flags_from_zip_params,
};

/// Image id used when probing for protocol support.
pub(crate) const PROBE_ID: u32 = 0x6b62_fffe;
/// Image id used for the canvas, including while a frame is only partly written.
/// It is short, as every edit repeats it. The images that other programs left on
/// the main screen are not affected, since the alternate screen has its own.
pub(crate) const CANVAS_ID: u32 = 1;
/// zlib level: frames are optimized for size, since bandwidth is what limits
/// the frame rate over ssh, and encoding happens in parallel.
const ZLIB_LEVEL: i32 = 6;
/// Edits of up to this many pixels may be smaller without the headers of a PNG.
const SMALL: usize = 1024;
/// Upper limit of bands encoded in parallel (and so of frame edits per frame).
const MAX_BANDS: usize = 8;
/// Below text and below cells with a non-default background color, so text drawn
/// over the canvas shows its background (anything below `i32::MIN / 2` does that).
const Z_INDEX: i32 = i32::MIN / 2 - 1;
/// Bands are at least this many rows tall.
const MIN_BAND_HEIGHT: usize = 64;
/// Changed rectangles are joined if that adds at most this many pixels.
const MERGE_PIXELS: usize = 4096;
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
/// Set in the pixels to encode, which are `0x01RRGGBB` or [`SKIP`].
const OPAQUE: u32 = 0x0100_0000;
/// A transparent pixel, which leaves the one on screen as it is.
const SKIP: u32 = 0;
/// Unchanged pixels are skipped if their runs have many color changes on average,
/// and sent if they have few. In between, both forms are compared.
const COMPARE_DETAIL: Range<usize> = 4..16;

/// A rectangle in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

impl Rect {
    const fn area(self) -> usize {
        self.w * self.h
    }

    /// The smallest rectangle that covers both.
    fn union(self, other: Self) -> Self {
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        let right = (self.x + self.w).max(other.x + other.w);
        let bottom = (self.y + self.h).max(other.y + other.h);
        Self {
            x,
            y,
            w: right - x,
            h: bottom - y,
        }
    }

    fn rows(self, pixels: &[u32], stride: usize) -> impl Iterator<Item = &[u32]> {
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
    /// Whether to clear the screen and place the image anew.
    pub place: bool,
    /// Whether the terminal confirmed that it can copy through a second frame.
    pub copies: bool,
}

/// Finishes a graphics command with up to 4096 base64 bytes per chunk.
/// Later chunks start with the supplied continuation header.
fn payload(out: &mut Vec<u8>, continuation: &[u8], mut rest: &[u8]) {
    const RAW_CHUNK: usize = 3072;
    loop {
        let (chunk, tail) = rest.split_at(rest.len().min(RAW_CHUNK));
        out.extend_from_slice(if tail.is_empty() { b";" } else { b",m=1;" });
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
        "\x1b_Ga=t,i={PROBE_ID},f=24,s=1,v=1;AAAA\x1b\\\
         \x1b_Ga=f,i={PROBE_ID},r=1,f=24,s=1,v=1,X=1;AAAA\x1b\\"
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
    write!(out, "\x1b_Ga=d,d=I,i={id},q=2;\x1b\\").ok();
}

/// Keeps track of the image on screen and turns frames into commands.
#[derive(Debug)]
pub(crate) struct Renderer {
    /// The last frame sent, used to find what changed.
    prev: Vec<u32>,
    threads: usize,
    /// Per band, the PNG filter that compressed best when last compared.
    filters: [u8; MAX_BANDS],
    frames: usize,
    /// Whether the canvas was given a second frame to copy through, which never
    /// shows.
    scratch: bool,
}

impl Renderer {
    pub(crate) fn new() -> Self {
        Self {
            prev: Vec::new(),
            threads: crate::sys::cpus(),
            filters: [UP; MAX_BANDS],
            frames: 0,
            scratch: false,
        }
    }

    /// Appends the commands updating the screen to `pixels`, then keeps
    /// `pixels` as the new reference frame and returns the last one's buffer,
    /// and whether the screen changes in several steps.
    pub(crate) fn frame(
        &mut self,
        pixels: Vec<u32>,
        layout: Layout,
        out: &mut Vec<u8>,
    ) -> (Vec<u32>, bool) {
        let Layout {
            width,
            height,
            cols,
            rows,
            place,
            copies,
        } = layout;
        let len = out.len();
        if place {
            // Replace the canvas inside the synchronized update.
            if !self.prev.is_empty() {
                delete_canvas(out);
            }
            self.scratch = false;
            self.prev.clear();
            self.prev.resize(pixels.len(), 0);
            let (blank, _) = png(vec![OPAQUE; pixels.len()], width, NONE, None);
            out.extend_from_slice(b"\x1b[0m\x1b[2J\x1b[H");
            // N=1 tells that the image is short-lived. Without this hint, kitty
            // writes all of it to disk after every edit.
            write!(
                out,
                "\x1b_Ga=T,i={CANVAS_ID},p=1,f=100,N=1,c={cols},r={rows},C=1,z={Z_INDEX},q=2"
            )
            .ok();
            payload(out, b"\x1b_Gq=2", &blank);
        } else if copies || !self.scratch {
            self.scroll(&pixels, width, out);
        }

        let bands = (height / MIN_BAND_HEIGHT).clamp(1, self.threads.min(MAX_BANDS));
        let band_height = height.div_ceil(bands);
        let prev = &self.prev;
        let mut edits: Vec<(Rect, &mut u8, Vec<u8>)> = Vec::new();
        for (band, filter) in self.filters[..bands].iter_mut().enumerate() {
            let y = band * band_height;
            let Some(rect) = damage(prev, &pixels, width, y, (y + band_height).min(height)) else {
                continue;
            };
            // One edit is smaller than two and less work for the terminal, but
            // whole bands are encoded in parallel.
            if let Some((last, ..)) = edits.last_mut() {
                let both = last.union(rect);
                let max = last.area() + rect.area() + MERGE_PIXELS;
                if both.area() <= max.min(width * band_height) {
                    *last = both;
                    continue;
                }
            }
            edits.push((rect, filter, Vec::new()));
        }

        // Periodically try another filter and keep the smaller encoding.
        let step = self
            .frames
            .is_multiple_of(COMPARE_EVERY)
            .then(|| 1 + (self.frames / COMPARE_EVERY % 2) as u8);
        self.frames = self.frames.wrapping_add(1);
        let encode = |(rect, filter, command): &mut (Rect, &mut u8, Vec<u8>)| {
            let other = step.map(|step| (**filter + step) % 3);
            (*command, **filter) = edit(prev, &pixels, width, *rect, **filter, other);
        };
        match edits.as_mut_slice() {
            [] => {}
            [only] => encode(only),
            [first, rest @ ..] => thread::scope(|s| {
                for edit in rest {
                    s.spawn(|| encode(edit));
                }
                encode(first);
            }),
        }
        let several = out.len() > len || edits.len() > 1;
        for (_, _, command) in edits {
            out.extend_from_slice(&command);
        }
        (std::mem::replace(&mut self.prev, pixels), several)
    }

    /// Copies content that moved, such as a scrolled page or a dragged map, to
    /// its new place. What still differs after that is sent as usual.
    fn scroll(&mut self, pixels: &[u32], width: usize, out: &mut Vec<u8>) {
        // Parts of the screen can move differently, such as layers of a game.
        for _ in 0..3 {
            let Some((Rect { x, y, w, h }, offset)) = moved(&self.prev, pixels, width) else {
                return;
            };
            // Copies go through a second frame, as they cannot overlap their
            // source. A terminal may not support that, or lack the memory for
            // another frame, so ask at the first move, and wait for the reply.
            if !self.scratch {
                self.scratch = true;
                write!(
                    out,
                    "\x1b_Ga=f,i={CANVAS_ID},r=2,f=24,s=1,v=1,q=2;AAAA\x1b\\\
                     \x1b_Ga=c,i={CANVAS_ID},r=1,c=2;\x1b\\"
                )
                .ok();
                return;
            }
            let from = (y * width + x).wrapping_add_signed(offset);
            let (from_x, from_y) = (from % width, from / width);
            write!(
                out,
                "\x1b_Ga=c,i={CANVAS_ID},r=1,c=2,C=1,q=2\x1b\\\
                 \x1b_Ga=c,i={CANVAS_ID},r=2,c=1,X={from_x},Y={from_y},x={x},y={y},w={w},h={h},C=1,q=2\x1b\\"
            )
            .ok();
            for row in 0..h {
                // In the order that reads rows before it overwrites them.
                let row = if offset < 0 { h - 1 - row } else { row };
                let from = from + row * width;
                self.prev.copy_within(from..from + w, (y + row) * width + x);
            }
        }
    }
}

/// The smallest command found that updates a rectangle of the canvas, and the
/// PNG filter to use next.
fn edit(
    prev: &[u32],
    pixels: &[u32],
    stride: usize,
    rect: Rect,
    filter: u8,
    other: Option<u8>,
) -> (Vec<u8>, u8) {
    let Rect { x, y, w, h } = rect;
    let command = |format: &str, data: &[u8]| {
        let mut out = Vec::new();
        write!(out, "\x1b_Ga=f,i={CANVAS_ID},r=1,x={x},y={y},q=2,{format}").ok();
        payload(&mut out, b"\x1b_Ga=f,q=2", data);
        out
    };
    let mut commands = Vec::new();
    let mut opaque = Vec::with_capacity(w * h);
    for row in rect.rows(pixels, stride) {
        opaque.extend(row.iter().map(|p| p & RGB_MASK | OPAQUE));
    }
    if opaque.len() <= SMALL {
        let mut rgb = vec![0; 3 * opaque.len()];
        rgb_bytes(&opaque, &mut rgb);
        let format = format!("f=24,s={w},v={h}");
        commands.push((command(&format, &rgb), filter));
        let compressed = zlib(&rgb);
        commands.push((command(&format!("{format},o=z"), &compressed), filter));
    }
    let (runs, changes) = unchanged(prev, pixels, stride, rect);
    let detail = changes / runs.len().max(1);
    if detail >= COMPARE_DETAIL.start {
        let mut pixels = opaque.clone();
        for run in runs {
            pixels[run].fill(SKIP);
        }
        let (image, filter) = png(pixels, w, filter, other);
        commands.push((command("f=100", &image), filter));
    }
    if detail < COMPARE_DETAIL.end {
        let (image, filter) = png(opaque, w, filter, other);
        // Overwriting is faster than blending, which skipped pixels need.
        commands.push((command("f=100,X=1", &image), filter));
    }
    let smallest = commands.into_iter().min_by_key(|(data, _)| data.len());
    smallest.unwrap_or_default()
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

/// Finds content that moved since the previous frame: where it is now, and the
/// offset from there to the positions of the same pixels in the previous frame.
///
/// However far content moves, each column of it now crosses each row of where it
/// was. So it is enough to look up spans of pixels from a few columns along a few
/// rows, which limits the work for any content. Some moves are missed.
fn moved(prev: &[u32], cur: &[u32], width: usize) -> Option<(Rect, isize)> {
    const SPAN: usize = 32;
    // About four pixels per row. If few of them changed, a search is not worth it.
    let step = width / 4 + 1;
    let sample = (0..cur.len() - 1).step_by(step);
    let changed: Vec<usize> = sample.filter(|&i| cur[i] != prev[i]).collect();
    if changed.len() < 10 {
        return None;
    }
    let at_most = |n: usize| changed.iter().copied().step_by(changed.len().div_ceil(n));
    // Pixels shift out of the hash after a span.
    let roll = |hash: u64, pixel: &u32| (hash << (64 / SPAN)) ^ u64::from(*pixel);
    let slot = |hash: u64| (hash.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - 13)) as usize;

    // The hashes of spans in a few columns, and where they start.
    let mut table = vec![(0, 0); 1 << 13];
    let (start, end) = (changed[0] / width * width, changed[changed.len() - 1]);
    let starts = at_most(8).flat_map(|i| (start + i % width..end).step_by(width));
    for i in starts.take(1 << 12) {
        let hash = cur[i..].iter().take(SPAN).fold(0, roll);
        let seen = &mut table[slot(hash)];
        // Content in two places does not tell how far it moved.
        *seen = (hash, if seen.0 == hash && seen.1 != i { 0 } else { i });
    }
    // Look them up along a few rows of the previous frame.
    let mut offsets = Vec::new();
    for i in at_most(16) {
        let mut hash = 0;
        for (i, pixel) in (i..).zip(&prev[i..]).take(width) {
            let before = hash;
            hash = roll(before, pixel);
            let (found, at) = table[slot(hash)];
            // The hash stays the same in flat areas.
            if found == hash && at != 0 && hash != before {
                offsets.push((i + 1).wrapping_sub(SPAN + at) as isize);
            }
        }
    }

    // Take the offset at which most edges match, as flat areas do so by chance.
    let equal = |i: usize, offset| prev.get(i.wrapping_add_signed(offset)) == Some(&cur[i]);
    let edge = move |i, offset| equal(i, offset) && cur[i] != cur[i + 1] && equal(i + 1, offset);
    let edges = |offset| at_most(256).filter(move |&i| edge(i, offset));
    let few = offsets.iter().copied().step_by(offsets.len() / 64 + 1);
    let offset = few.max_by_key(|&offset| edges(offset).count())?;
    let mut rows = edges(offset).map(|i| i / width * width);
    let (top, bottom) = (rows.next()?, rows.next_back()?);

    // The columns and rows that have a source.
    let (w, h) = (width as isize, (cur.len() / width) as isize);
    let dy = (offset + w / 2).div_euclid(w);
    let dx = offset - dy * w;
    let xs = (-dx).max(0) as usize..(w - dx.max(0)) as usize;
    let ys = (-dy).max(0) as usize..(h - dy.max(0)) as usize;
    // Find the columns from some rows in between the edges. A pixel counts 1 if
    // only a copy makes it right, and -1 if a copy makes it wrong.
    let mut gains = vec![0; width];
    let every = (bottom - top) / width / 128 + 1;
    for row in (top + xs.start..bottom).step_by(every * width) {
        let from = row.wrapping_add_signed(offset).min(prev.len());
        let pixels = prev[from..].iter().zip(&prev[row..]).zip(&cur[row..]);
        for (gain, ((from, prev), cur)) in gains[xs.clone()].iter_mut().zip(pixels) {
            *gain += i32::from(from == cur) - i32::from(prev == cur);
        }
    }
    let (_, x, w) = best_run(xs, &|x| gains[x]);
    // Then find the rows from some of those columns in the same way.
    let every = w / 128 + 1;
    let gain = |i| i32::from(equal(i, offset)) - i32::from(prev[i] == cur[i]);
    let row = |y| (x..x + w).step_by(every).map(|x| gain(y * width + x)).sum();
    let (sum, y, h) = best_run(ys, &row);
    // A smaller part of the change is not worth the commands and copying.
    let enough = (changed.len() * step / 16).max(1024);
    (sum * every as i32 >= enough as i32).then_some((Rect { x, y, w, h }, offset))
}

/// The part of a range in which the values have the greatest sum: that sum, the
/// start and the length.
fn best_run(range: Range<usize>, value: &dyn Fn(usize) -> i32) -> (i32, usize, usize) {
    let (mut start, mut sum) = (range.start, 0);
    let runs = range.map(|i| {
        if sum < 0 {
            (start, sum) = (i, 0);
        }
        sum += value(i);
        (sum, start, i + 1 - start)
    });
    runs.max().unwrap_or_default()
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

/// The runs of unchanged pixels in the rows of a changed rectangle, and how
/// often the color changes within them.
///
/// Such runs are worth skipping if they have a lot of detail, like a photo
/// behind a moving sprite. Flat areas and gradients compress to almost nothing,
/// so that the edges of the holes would cost more. Runs of one color are left
/// out for this reason.
fn unchanged(
    prev: &[u32],
    pixels: &[u32],
    stride: usize,
    rect: Rect,
) -> (Vec<Range<usize>>, usize) {
    let (mut runs, mut changes) = (Vec::new(), 0);
    let rows = rect.rows(prev, stride).zip(rect.rows(pixels, stride));
    for (row, (old, new)) in rows.enumerate() {
        // How many pixels from `x` on have changed, or have not.
        let count = |x: usize, changed: bool| {
            let pixels = old[x..].iter().zip(&new[x..]);
            pixels
                .take_while(|(p, q)| ((*p ^ *q) & RGB_MASK != 0) == changed)
                .count()
        };
        let mut x = 0;
        while x < rect.w {
            x += count(x, true);
            let start = x;
            x += count(x, false);
            let pairs = new[start..x].windows(2);
            let differ = |pair: &&[u32]| (pair[0] ^ pair[1]) & RGB_MASK != 0;
            let in_run = pairs.filter(differ).count();
            if in_run > 0 {
                runs.push(row * rect.w + start..row * rect.w + x);
                changes += in_run;
            }
        }
    }
    (runs, changes)
}

/// The sorted PNG palette, empty when truecolor is needed.
fn palette(pixels: &[u32]) -> Vec<u32> {
    let mut colors = Vec::new();
    let mut last = None;
    for &p in pixels {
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

/// Encodes pixels as a PNG, with the same filter type for every row. Returns
/// the image and the filter used. When comparing filters, both candidates
/// compress the same packed pixels.
///
/// Up to 256 colors are sent as indices into a palette, packed into as few
/// bits as they fit in. The palette is sorted, so that similar colors tend to
/// get close indices, which the filters can then predict. [`SKIP`] is a color
/// like the others, except that the PNG declares it to be transparent.
fn png(mut pixels: Vec<u32>, width: usize, mut filter: u8, other: Option<u8>) -> (Vec<u8>, u8) {
    let palette = palette(&pixels);
    let mut transparent = Vec::new();
    if palette.first() == Some(&SKIP) {
        transparent = vec![0];
    } else if palette.is_empty() && pixels.contains(&SKIP) {
        // Truecolor has no color to spare, so take the first that no pixel has.
        // Some pixels are skipped, so the others cannot use up this many colors.
        let mut used = vec![false; pixels.len()];
        for p in &pixels {
            if let Some(used) = used.get_mut((p ^ OPAQUE) as usize) {
                *used = true;
            }
        }
        let color = used.iter().position(|used| !used).unwrap_or_default() as u32;
        for p in pixels.iter_mut().filter(|p| **p == SKIP) {
            *p = color;
        }
        let [_, r, g, b] = color.to_be_bytes();
        transparent = vec![0, r, 0, g, 0, b];
    }
    let bits: usize = match palette.len() {
        0 => 24,
        1..=2 => 1,
        3..=4 => 2,
        5..=16 => 4,
        _ => 8,
    };
    // Filters work on bytes, with whole pixels to the left when they fit.
    let bpp = bits.div_ceil(8);
    let row_len = (width * bits).div_ceil(8);
    let height = pixels.len() / width;
    let mut scanlines = vec![0; (row_len + 1) * height];
    let rows = pixels.chunks_exact(width);
    for (row, scanline) in rows.zip(scanlines.chunks_exact_mut(row_len + 1)) {
        let cur = &mut scanline[1..];
        match palette.as_slice() {
            [] => rgb_bytes(row, cur),
            [_] => {} // Every index is already zero.
            colors => {
                let mut last = (colors[0], 0);
                for (x, &p) in row.iter().enumerate() {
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
    ihdr[..4].copy_from_slice(&(width as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(height as u32).to_be_bytes());
    ihdr[8] = bits.min(8) as u8; // bit depth
    ihdr[9] = if palette.is_empty() { 2 } else { 3 }; // indexed or truecolor
    let mut out = Vec::with_capacity(idat.len() + 87 + 3 * palette.len());
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    png_chunk(&mut out, *b"IHDR", &ihdr);
    if !palette.is_empty() {
        let mut bytes = [0; 3 * 256];
        let plte = &mut bytes[..palette.len() * 3];
        rgb_bytes(&palette, plte);
        png_chunk(&mut out, *b"PLTE", plte);
    }
    if !transparent.is_empty() {
        png_chunk(&mut out, *b"tRNS", &transparent);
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
    zlib(&rows)
}

fn zlib(data: &[u8]) -> Vec<u8> {
    let deflate = |strategy: CompressionStrategy| {
        let flags = create_comp_flags_from_zip_params(ZLIB_LEVEL, 1, strategy.into());
        let mut compressor = CompressorOxide::new(flags);
        let (mut out, mut last) = (Vec::new(), 0);
        compress_to_output(&mut compressor, data, TDEFLFlush::Finish, |block| {
            // The first one comes with a header of two bytes.
            last = out.len().max(2);
            out.extend_from_slice(block);
            true
        });
        (out, last)
    };
    let (own, last) = deflate(CompressionStrategy::Default);
    // Ghostty 1.4 drops an image if a block comes with its own codes but has none
    // for distances: https://github.com/google/wuffs/issues/306
    // Only the last block can be small enough to have no repeats. Its header tells
    // that it is the last (bit 0) and has its own codes (bit 2), but none for
    // lengths or distances (no other bits), and can start at any bit of a byte.
    let header = u32::from_le_bytes([own[last], own[last + 1], own[last + 2], 0]);
    let refused = (0..8).any(|bit| header >> bit & 0x1fff == 0b101);
    // Small data may not make up for the space that its own codes take.
    if refused || data.len() <= 3 * SMALL {
        let (fixed, _) = deflate(CompressionStrategy::Fixed);
        if refused || fixed.len() < own.len() {
            return fixed;
        }
    }
    own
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

    /// The bit depth, color type, palette, transparent colors and filtered rows
    /// of a PNG, after checking its signature and checksums.
    fn decode((data, _): &(Vec<u8>, u8)) -> (u8, u8, Vec<u8>, Vec<u8>, Vec<u8>) {
        assert_eq!(&data[..8], b"\x89PNG\r\n\x1a\n", "signature");
        let (mut header, mut palette) = (Vec::new(), Vec::new());
        let (mut transparent, mut rows) = (Vec::new(), Vec::new());
        let mut rest = &data[8..];
        while let Some((len, tail)) = rest.split_first_chunk::<4>() {
            let (chunk, tail) = tail.split_at(4 + u32::from_be_bytes(*len) as usize);
            let (crc, tail) = tail.split_first_chunk::<4>().expect("checksum");
            assert_eq!(crc32(chunk).to_be_bytes(), *crc, "checksum");
            let (kind, body) = chunk.split_at(4);
            match kind {
                b"IHDR" => header = body.to_vec(),
                b"PLTE" => palette = body.to_vec(),
                b"tRNS" => transparent = body.to_vec(),
                b"IDAT" => {
                    rows = miniz_oxide::inflate::decompress_to_vec_zlib(body).expect("valid zlib");
                }
                _ => {}
            }
            rest = tail;
        }
        (header[8], header[9], palette, transparent, rows)
    }

    #[test]
    fn png_has_true_color_above_256_colors() {
        // Two rows of 257 colors: blue counting up, then the same with red.
        let pixels: Vec<u32> = (0..2 * 257)
            .map(|i| OPAQUE | ((i / 257) << 16) | (i % 257))
            .collect();
        let row = |i: u32| [0, (i >> 8) as u8, i as u8];
        let mut up = vec![UP];
        up.extend((0..257).flat_map(row));
        up.push(UP);
        up.extend([1, 0, 0].repeat(257));
        assert_eq!(
            decode(&png(pixels.clone(), 257, UP, None)),
            (8, 2, vec![], vec![], up)
        );
        let mut sub = vec![SUB, 0, 0, 0];
        sub.extend([0, 0, 1].repeat(255));
        sub.extend([0, 1, 1]);
        let image = png(pixels[..257].to_vec(), 257, NONE, Some(SUB));
        assert_eq!(image.1, SUB, "the gradient compresses better with SUB");
        assert_eq!(decode(&image), (8, 2, vec![], vec![], sub));

        // The first color that no pixel has marks the pixels to skip.
        let mut pixels = pixels;
        pixels[1] = SKIP;
        let (.., transparent, rows) = decode(&png(pixels, 257, NONE, None));
        assert_eq!(transparent, [0, 0, 0, 0, 0, 1]);
        assert_eq!(rows[..10], [NONE, 0, 0, 0, 0, 0, 1, 0, 0, 2]);
    }

    #[test]
    fn png_packs_palette_indices() {
        // One bit per pixel: index 0, then index 1.
        let column = vec![0x0144_5566, 0x01aa_bbcc];
        let palette = vec![0x44, 0x55, 0x66, 0xaa, 0xbb, 0xcc];
        assert_eq!(
            decode(&png(column, 1, NONE, None)),
            (1, 3, palette, vec![], vec![NONE, 0, NONE, 0x80])
        );
        // Two bits per pixel, sorted by color: indices 0 1, then 2 3.
        let square = vec![0x0111_2233, 0x0144_5566, 0x0177_8899, 0x01aa_bbcc];
        let palette = (0x11..=0xcc).step_by(0x11).collect();
        let up = vec![UP, 0b0001_0000, UP, 0b1010_0000];
        assert_eq!(
            decode(&png(square, 2, UP, None)),
            (2, 3, palette, vec![], up)
        );
        // Skipped pixels are the first color, and the only transparent one.
        let skips = vec![0x0111_2233, SKIP];
        assert_eq!(
            decode(&png(skips, 2, NONE, None)),
            (
                1,
                3,
                vec![0, 0, 0, 0x11, 0x22, 0x33],
                vec![0],
                vec![NONE, 0x80]
            )
        );
        // A byte per pixel from 17 colors, so sub takes the byte on the left.
        let pixels = (0..17).rev().map(|p| OPAQUE | p).collect();
        let (depth, kind, palette, _, sub) = decode(&png(pixels, 17, SUB, None));
        assert_eq!((depth, kind, palette.len()), (8, 3, 3 * 17), "header");
        let mut expected = vec![SUB, 16];
        expected.extend([0xff; 16]);
        assert_eq!(sub, expected, "indices 16 down to 0");
    }

    #[test]
    fn data_without_repeats_has_no_codes_of_its_own() {
        let first_block = |data: &[u8]| {
            let out = zlib(data);
            let inflated = miniz_oxide::inflate::decompress_to_vec_zlib(&out).expect("valid zlib");
            assert_eq!(inflated, data);
            (out[2] & 0b110 == 0b100, out.len())
        };
        // The numbers up to 31 in four orders, without a sequence of three twice.
        let literals: Vec<u8> = (0..128u32)
            .map(|i| (i * (i / 32 * 2 + 1) % 32) as u8)
            .collect();
        assert!(!first_block(&literals).0, "literals only");
        assert!(first_block(&literals.repeat(2)).0, "repeats");
        // Noise gets a new block every 31 KiB, here for the literals alone.
        let next = |x: &u32| Some(x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223));
        let noise = std::iter::successors(Some(0), next).map(|x| (x >> 26) as u8 + 32);
        let mut noise: Vec<u8> = noise.take(31 * 1024 + 1).collect();
        assert!(first_block(&noise).0, "noise");
        noise.extend(literals);
        assert!(!first_block(&noise).0, "literals only in the last block");
        let (own_codes, len) = first_block(&[0; 10_000]);
        assert!(own_codes && len < 40, "a run, which needs one distance");
    }

    #[test]
    fn unchanged_runs_are_found() {
        let rect = Rect {
            x: 1,
            y: 0,
            w: 9,
            h: 2,
        };
        // Padding is not a change, neither of a pixel nor of the color.
        let prev: Vec<u32> = [[1, 2, 3, 3, 4, 5, 5, 6, 7, 8]; 2].concat();
        let mut cur = prev.clone();
        cur[3] |= 0xff00_0000;
        cur[4] = 9;
        // Three and five pixels around the change, then all nine of the next row.
        assert_eq!(
            unchanged(&prev, &cur, 10, rect),
            (vec![0..3, 4..9, 9..18], 1 + 3 + 6)
        );
        cur[7] = 9;
        // The run of two pixels between the changes has only one color.
        assert_eq!(
            unchanged(&prev, &cur, 10, rect),
            (vec![0..3, 7..9, 9..18], 1 + 1 + 6)
        );
    }

    /// The keys that describe the data of an edit from `prev` to `pixels`, which
    /// are 16 pixels wide.
    fn form(prev: &[u32], pixels: &[u32]) -> String {
        let rect = Rect {
            x: 0,
            y: 0,
            w: 16,
            h: pixels.len() / 16,
        };
        let (command, _) = edit(prev, pixels, 16, rect, UP, None);
        let command = String::from_utf8(command).expect("ASCII");
        let header = command.split(';').next().expect("header");
        header.split(",q=2,").nth(1).expect("form").to_owned()
    }

    const fn noise(i: u32) -> u32 {
        (i * i).wrapping_mul(7919) >> 3 & RGB_MASK
    }

    const fn gradient(i: u32) -> u32 {
        (i % 16 * 3) << 16 | (i / 16 * 2) << 8 | (i % 16 + i / 16)
    }

    #[test]
    fn small_edits_take_their_smallest_form() {
        let form = |pixels: &[u32]| {
            let prev: Vec<u32> = pixels.iter().map(|p| !p).collect();
            form(&prev, pixels)
        };
        let pixels: Vec<u32> = (0..16).map(noise).collect();
        assert_eq!(form(&pixels), "f=24,s=16,v=1", "no repeats");
        let pixels: Vec<u32> = (0..256).map(|i| noise(i) & 0x40_4040).collect();
        assert_eq!(form(&pixels), "f=24,s=16,v=16,o=z", "a few colors");
        let pixels: Vec<u32> = (0..1024).map(gradient).collect();
        assert_eq!(form(&pixels), "f=100,X=1", "a gradient");
    }

    #[test]
    fn unchanged_pixels_are_skipped_if_that_is_smaller() {
        // Every eighth pixel has changed. The others have six color changes per
        // run, which does not tell if it is better to skip them.
        let form = |color: fn(u32) -> u32| {
            let pixels: Vec<u32> = (0..1024).map(color).collect();
            let mut prev = pixels.clone();
            for p in prev.iter_mut().step_by(8) {
                *p = !*p;
            }
            form(&prev, &pixels)
        };
        assert_eq!(form(noise), "f=100");
        assert_eq!(form(gradient), "f=100,X=1");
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
    fn moved_finds_a_pane_between_static_parts() {
        let width = 200;
        let prev: Vec<u32> = (0..200 * 150).map(noise).collect();
        let pane = Rect {
            x: 40,
            y: 30,
            w: 120,
            h: 80,
        };
        let down = width as isize;
        for offset in [10 * down, -10 * down, 7, -7, 25 * down - 30, 3 - 30 * down] {
            let mut cur = prev.clone();
            for y in pane.y..pane.y + pane.h {
                let row = y * width + pane.x;
                let from = row.wrapping_add_signed(offset);
                cur[row..row + pane.w].copy_from_slice(&prev[from..from + pane.w]);
            }
            assert_eq!(moved(&prev, &cur, width), Some((pane, offset)));
        }

        let unrelated: Vec<u32> = prev.iter().rev().copied().collect();
        for cur in [&prev, &unrelated, &vec![0; prev.len()]] {
            assert_eq!(moved(&prev, cur, width), None);
        }
    }

    #[test]
    fn scrolled_content_is_copied() {
        let page: Vec<u32> = (0..100 * 400).map(noise).collect();
        let mut renderer = Renderer::new();
        renderer.threads = 3;
        let mut show = |top: usize, place, copies| {
            let layout = Layout {
                width: 100,
                height: 200,
                cols: 10,
                rows: 3,
                place,
                copies,
            };
            let pixels = page[top * 100..][..100 * 200].to_vec();
            let mut out = Vec::new();
            let (_, several) = renderer.frame(pixels, layout, &mut out);
            assert!(several, "copies and edits show in several steps");
            String::from_utf8(out).expect("ASCII")
        };

        assert!(!show(50, true, false).contains("a=c"), "nothing moved yet");
        let ask = "\x1b_Ga=f,i=1,r=2,f=24,s=1,v=1,q=2;AAAA\x1b\\\x1b_Ga=c,i=1,r=1,c=2;\x1b\\";
        let first = show(60, false, false);
        assert!(first.starts_with(ask), "the first move adds a second frame");
        assert_eq!(
            first.matches("a=c").count(),
            1,
            "no copy back before a reply"
        );
        assert!(!show(50, false, false).contains("a=c"), "asks only once");

        // The rows copied, by where they were and are, and where the others start.
        for (top, from, to, rows, new) in [(60, 10, 0, 190, 190), (30, 0, 30, 170, 0)] {
            let out = show(top, false, true);
            let copy = format!(
                "\x1b_Ga=c,i=1,r=1,c=2,C=1,q=2\x1b\\\
                 \x1b_Ga=c,i=1,r=2,c=1,X=0,Y={from},x=0,y={to},w=100,h={rows},C=1,q=2\x1b\\\
                 \x1b_Ga=f,i=1,r=1,x=0,y={new},"
            );
            assert!(out.starts_with(&copy), "scrolled to {top}");
            assert_eq!(out.matches("a=f,i=1").count(), 1, "one edit for new rows");
        }

        show(0, true, false);
        let first = show(9, false, false);
        assert!(first.starts_with(ask), "a new canvas has one frame");
    }

    #[test]
    fn commands_are_chunked() {
        let mut out = Vec::new();
        // The spec requires a=f on every chunk of animation frame data.
        out.extend_from_slice(b"\x1b_Ga=f,i=1");
        payload(&mut out, b"\x1b_Ga=f,q=2", &[0; 5000]);
        let expected = format!(
            "\x1b_Ga=f,i=1,m=1;{}\x1b\\\x1b_Ga=f,q=2;{}=\x1b\\",
            "A".repeat(4096),
            "A".repeat(2571),
        );
        assert_eq!(String::from_utf8(out).expect("ascii"), expected);
    }

    #[test]
    fn frames_send_only_changed_rectangles() {
        let mut layout = Layout {
            width: 100,
            height: 192,
            cols: 10,
            rows: 3,
            place: true,
            copies: true,
        };
        let mut renderer = Renderer::new();
        renderer.threads = 3;
        let mut pixels = vec![0xff00_0000; layout.width * layout.height];
        let mut out = Vec::new();
        let (_, several) = renderer.frame(pixels.clone(), layout, &mut out);
        assert!(several, "the screen is cleared before the image is placed");
        let placement = str::from_utf8(&out).expect("ASCII");
        assert!(
            placement.contains("\x1b[0m\x1b[2J\x1b[H\x1b_Ga=T,"),
            "first frame resets the style of the text and places the image"
        );
        assert!(
            !placement.contains("a=f,"),
            "the new image is already black"
        );

        layout.place = false;
        pixels[4] = 0xff12_3456;
        pixels[130 * layout.width + 90] = 0x12_3456;
        out.clear();
        let (_, several) = renderer.frame(pixels.clone(), layout, &mut out);
        assert!(several, "two edits");
        let mut edits = str::from_utf8(&out).expect("ASCII").split("a=f,").skip(1);
        for position in [",x=4,y=0,", ",x=90,y=130,"] {
            let edit = edits.next().expect("frame edit");
            assert!(edit.contains(position), "{position}");
            assert!(edit.contains("f=24,s=1,v=1;EjRW"), "one raw RGB pixel");
        }
        assert!(edits.next().is_none(), "only two bands changed");

        // Changes that are close to each other take one edit across bands.
        pixels[63 * layout.width + 4] = 1;
        pixels[64 * layout.width + 2] = 1;
        out.clear();
        let (_, several) = renderer.frame(pixels.clone(), layout, &mut out);
        assert!(!several, "one edit");
        let edits = str::from_utf8(&out).expect("ASCII");
        assert_eq!(edits.matches("a=f,").count(), 1, "{edits}");
        assert!(edits.contains(",x=2,y=63,q=2,f=24,s=3,v=2"), "{edits}");

        out.clear();
        renderer.frame(pixels, layout, &mut out);
        assert!(out.is_empty(), "identical frames send no graphics commands");
    }
}
