//! An interactive Mandelbrot set explorer with smooth coloring and relief lighting.
//!
//! Left alone, it tours the set: it zooms deep into a famous place and back
//! out, then moves on to the next. Any input takes over. Drag with the left
//! mouse button to pan and scroll to zoom around the pointer, or use the
//! arrow keys and `+` / `-`. Keys `1` to `4` dive into the places of the tour,
//! `r` resets the view, space restarts the tour, `f` toggles the frame rate
//! counter, and escape or `q` asks whether to quit.
//!
//! Rendering uses all cores, quickly while the view moves and with 3×3
//! supersampling once it rests, after which it waits for input without
//! drawing frames. `f64` math allows zooming about 10¹³ times.

use std::f64::consts::TAU;
use std::num::NonZero;
use std::ops::Range;
use std::sync::{LazyLock, Mutex};
use std::thread;
use std::time::Instant;

use kitbuf::{
    Button, Event, Key, KeyEvent, KeyState, MouseEvent, MouseKind, Text, Window, WindowOptions, rgb,
};

/// Smallest view height, where `f64` runs out of precision.
const MIN_SPAN: f64 = 3e-13;
/// Largest view height.
const MAX_SPAN: f64 = 8.0;
/// Squared escape radius, large for smooth coloring and lighting.
const ESCAPE: f64 = 1e6;
/// Seconds for the tour to zoom into a place and back out.
const TOUR_PERIOD: f64 = 140.0;
/// Deepest view height the tour reaches.
const TOUR_SPAN: f64 = 2e-12;
/// Places for keys 1 to 4 and the tour: name, center and view height.
///
/// The centers are Misiurewicz points, which stay on the boundary of the set
/// however deep the zoom goes, and need few iterations nearby.
#[rustfmt::skip]
const PLACES: [(&str, f64, f64, f64); 4] = [
    ("Seahorse valley", -0.745_158_063_801_619_5, 0.112_574_916_205_416_53, 2e-3),
    ("Elephant valley", 0.294_475_523_624_633_14, 0.016_316_441_734_205_107, 6e-3),
    ("Double spiral", -0.775_683_768_009_053_8, 0.136_467_368_294_690_1, 3e-5),
    ("Snowflake", -0.101_096_363_845_622_16, 0.956_286_510_809_141_5, 4e-4),
];
/// Ultra Fractal's classic gradient: positions and colors of its stops.
const STOPS: [(f64, [f64; 3]); 5] = [
    (0.0, [0.0, 7.0, 100.0]),
    (0.16, [32.0, 107.0, 203.0]),
    (0.42, [237.0, 255.0, 255.0]),
    (0.6425, [255.0, 170.0, 0.0]),
    (0.8575, [0.0, 2.0, 0.0]),
];
/// The gradient, sampled finely.
static GRADIENT: LazyLock<Vec<[f32; 3]>> = LazyLock::new(|| gradient(4096));

/// The visible part of the complex plane.
#[derive(Default)]
struct View {
    /// Real part of the center.
    x: f64,
    /// Imaginary part of the center.
    y: f64,
    /// Height of the view.
    span: f64,
}

impl View {
    /// The whole set, fitting the canvas.
    fn home((width, height): (usize, usize)) -> Self {
        let (x, y) = (-0.65, 0.0);
        let span = 2.6_f64.max(3.2 * height as f64 / width as f64);
        Self { x, y, span }
    }

    /// The tour `t` seconds in, and the name of the place it heads for.
    fn tour(t: f64, size: (usize, usize)) -> (Self, &'static str) {
        let home = Self::home(size);
        let (name, x, y, _) = PLACES[(t / TOUR_PERIOD) as usize % PLACES.len()];
        let depth = 0.5 - 0.5 * (t / TOUR_PERIOD * TAU).cos();
        let span = home.span * (TOUR_SPAN / home.span).powf(depth);
        // Approach the place faster than the zoom goes, so that it ends up in the center.
        let pull = (span / home.span).powf(1.5);
        let (x, y) = (x + (home.x - x) * pull, y + (home.y - y) * pull);
        (Self { x, y, span }, name)
    }

    /// Zooms by `factor` (below 1 zooms in), keeping the point at canvas pixel `at` in place.
    fn zoom(&mut self, factor: f64, at: (f64, f64), (width, height): (usize, usize)) {
        let span = (self.span * factor).clamp(MIN_SPAN, MAX_SPAN);
        let shift = self.span / height as f64 * (1.0 - span / self.span);
        self.x += (at.0 - width as f64 / 2.0) * shift;
        self.y -= (at.1 - height as f64 / 2.0) * shift;
        self.span = span;
    }

    /// Moves the view by canvas pixels.
    fn pan(&mut self, (dx, dy): (f64, f64), height: usize) {
        self.x += dx * self.span / height as f64;
        self.y -= dy * self.span / height as f64;
    }

    /// Iteration limit, growing with the zoom depth.
    fn max_iter(&self) -> u32 {
        (300.0 + (3.0 / self.span).log2().max(0.0) * 90.0) as u32
    }

    /// Renders some rows on all cores, with each thread taking the next row
    /// when done with one. Pixels average `samples` × `samples` points.
    fn render(&self, pixels: &mut [u32], size: (usize, usize), rows: Range<usize>, samples: usize) {
        static THREADS: LazyLock<usize> =
            LazyLock::new(|| thread::available_parallelism().map_or(4, NonZero::get));
        let (width, height) = size;
        let max_iter = self.max_iter();
        let sub = self.span / height as f64 / samples as f64;
        let left = self.x - sub * (width * samples) as f64 / 2.0;
        let top = self.y + sub * (height * samples) as f64 / 2.0;
        let threads = (*THREADS).min(rows.len());
        let lines = pixels[rows.start * width..rows.end * width].chunks_exact_mut(width);
        let queue = Mutex::new(rows.zip(lines));
        let next = || queue.lock().expect("a render thread panicked").next();
        let render_rows = || {
            while let Some((row, line)) = next() {
                for (col, out) in line.iter_mut().enumerate() {
                    let mut sum = [0.0; 3];
                    for i in 0..samples * samples {
                        let cr = left + ((col * samples + i % samples) as f64 + 0.5) * sub;
                        let ci = top - ((row * samples + i / samples) as f64 + 0.5) * sub;
                        let c = color(cr, ci, sub, max_iter);
                        sum = [0, 1, 2].map(|k| sum[k] + c[k]);
                    }
                    let [r, g, b] = sum.map(|c| (c / (samples * samples) as f32) as u8);
                    *out = rgb(r, g, b);
                }
            }
        };
        thread::scope(|scope| {
            for _ in 1..threads {
                scope.spawn(render_rows);
            }
            render_rows();
        });
    }
}

/// The gradient sampled at `size` points, with smooth cubic interpolation between the stops.
fn gradient(size: usize) -> Vec<[f32; 3]> {
    // The stops repeat every cycle, so that each has neighbors on both sides.
    let stop = |k: usize| {
        let (pos, color) = STOPS[k % STOPS.len()];
        (pos + (k / STOPS.len()) as f64, color)
    };
    let slope = |k: usize| {
        let ((pos0, color0), (pos1, color1)) = (stop(k - 1), stop(k + 1));
        [0, 1, 2].map(|c| (color1[c] - color0[c]) / (pos1 - pos0))
    };
    Vec::from_fn(size, |i| {
        let pos = 1.0 + i as f64 / size as f64;
        let k = STOPS.len() + STOPS.iter().rposition(|s| s.0 + 1.0 <= pos).unwrap_or(0);
        let ((pos0, color0), (pos1, color1)) = (stop(k), stop(k + 1));
        let (slope0, slope1) = (slope(k), slope(k + 1));
        let s = (pos - pos0) / (pos1 - pos0);
        // Cubic Hermite interpolation.
        [0, 1, 2].map(|c| {
            let tangents = (s - 1.0) * slope0[c] + s * slope1[c];
            let value = color0[c]
                + s * s * (3.0 - 2.0 * s) * (color1[c] - color0[c])
                + s * (s - 1.0) * tangents * (pos1 - pos0);
            value.clamp(0.0, 255.0) as f32
        })
    })
}

/// Colors the point `c = cr + ci·i`, standing for an area of size `pixel`:
/// black inside the set, and outside by how fast the iteration escapes.
fn color(cr: f64, ci: f64, pixel: f64, max_iter: u32) -> [f32; 3] {
    const BLACK: [f32; 3] = [0.0; 3];
    // Skip the main cardioid and the period 2 bulb, which are all inside.
    let q = (cr - 0.25) * (cr - 0.25) + ci * ci;
    if q * (q + cr - 0.25) <= 0.25 * ci * ci || (cr + 1.0) * (cr + 1.0) + ci * ci <= 0.0625 {
        return BLACK;
    }
    // z, its derivative with respect to c, and an earlier z for detecting cycles.
    let (mut x, mut y, mut dx, mut dy, mut px, mut py) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
    for n in 0..max_iter {
        let (x2, y2) = (x * x, y * y);
        if x2 + y2 > ESCAPE {
            // The continuous iteration count picks the color, without visible bands.
            let smooth = f64::from(n) + 1.0 - (0.5 * (x2 + y2).ln()).log2();
            let index = (smooth.max(0.0).sqrt() * 0.32 + 0.53).fract() * GRADIENT.len() as f64;
            // Light from the upper right, as if the escape speed was a height map.
            let (ux, uy) = (x * dx + y * dy, y * dx - x * dy);
            let light = ((ux * 0.6 + uy * 0.8) / ux.hypot(uy) + 1.2) / 2.2;
            // Darken where the estimated distance to the set is below a pixel,
            // as the color is noise there.
            let z = (x2 + y2).sqrt();
            let edge = 0.3 + 0.7 * (2.0 * z * z.ln() / dx.hypot(dy) / pixel).min(1.0);
            let shade = ((0.25 + 0.75 * light) * edge) as f32;
            return GRADIENT[index as usize % GRADIENT.len()].map(|c| c * shade);
        }
        (dx, dy) = (2.0 * (x * dx - y * dy) + 1.0, 2.0 * (x * dy + y * dx));
        (x, y) = (x2 - y2 + cr, 2.0 * x * y + ci);
        // Back where it was: caught in a cycle, so inside.
        if (x - px).abs() + (y - py).abs() < 1e-16 {
            return BLACK;
        }
        if n.is_power_of_two() {
            (px, py) = (x, y);
        }
    }
    BLACK
}

/// What is on screen and where it is going.
#[derive(Default)]
struct Explorer {
    /// Canvas size in pixels.
    size: (usize, usize),
    view: View,
    /// Name of the place last visited.
    place: &'static str,
    /// Seconds into the tour, while touring.
    tour: Option<f64>,
    /// Zoom still to animate, as a logarithm (positive zooms in).
    zoom: f64,
    /// Canvas pixel that stays in place while zooming.
    anchor: (f64, f64),
    /// Pan still to animate, in canvas pixels.
    pan: (f64, f64),
    /// Pointer position while dragging.
    drag: Option<(f64, f64)>,
    /// Whether the view changed, and how many rows have been redrawn sharp since it last did.
    moved: bool,
    sharp_rows: usize,
}

impl Explorer {
    /// Shows the whole set, and optionally starts the tour.
    fn new(size: (usize, usize), tour: Option<f64>) -> Self {
        Self {
            size,
            view: View::home(size),
            tour,
            moved: true,
            ..Self::default()
        }
    }

    /// Handles a key press or repeat, which ends the tour.
    fn key(&mut self, key: &KeyEvent) {
        self.tour = None;
        let center = (self.size.0 as f64 / 2.0, self.size.1 as f64 / 2.0);
        let step = self.size.0.min(self.size.1) as f64 / 5.0;
        let press = key.state == KeyState::Press;
        match key.key {
            Key::Char('+' | '=') => (self.zoom, self.anchor) = (self.zoom + 0.5, center),
            Key::Char('-') => (self.zoom, self.anchor) = (self.zoom - 0.5, center),
            Key::Left => self.pan.0 -= step,
            Key::Right => self.pan.0 += step,
            Key::Up => self.pan.1 -= step,
            Key::Down => self.pan.1 += step,
            Key::Char('r') if press => *self = Self::new(self.size, None),
            Key::Char(' ') if press => *self = Self::new(self.size, Some(0.0)),
            Key::Char(digit @ '1'..='4') if press => {
                let (name, x, y, span) = PLACES[digit as usize - '1' as usize];
                // Start further out and dive in.
                let span = span * 40.0;
                self.view = View { x, y, span };
                (self.place, self.zoom, self.anchor) = (name, 40_f64.ln(), center);
                self.pan = (0.0, 0.0);
            }
            _ => {}
        }
    }

    /// Handles a mouse event. Pressing the left button or scrolling ends the tour.
    fn mouse(&mut self, mouse: &MouseEvent) {
        let at = (f64::from(mouse.x), f64::from(mouse.y));
        match mouse.kind {
            MouseKind::Press(Button::Left) => (self.drag, self.tour) = (Some(at), None),
            MouseKind::Release(Button::Left) => self.drag = None,
            MouseKind::Move => {
                if let Some(from) = &mut self.drag {
                    self.view.pan((from.0 - at.0, from.1 - at.1), self.size.1);
                    *from = at;
                    self.moved = true;
                }
            }
            MouseKind::Scroll { dy, .. } => {
                (self.zoom, self.anchor, self.tour) = (self.zoom - f64::from(dy) * 0.3, at, None);
            }
            MouseKind::Press(_) | MouseKind::Release(_) => {}
        }
    }

    /// Whether there is more to show without input: the tour, an easing zoom
    /// or pan, or rows still to sharpen.
    fn busy(&self) -> bool {
        self.tour.is_some() || self.easing() || self.moved || self.sharp_rows < self.size.1
    }

    /// Whether the zoom or pan is still easing towards its target.
    fn easing(&self) -> bool {
        self.zoom.abs() > 1e-4 || self.pan.0.abs() + self.pan.1.abs() > 0.01
    }

    /// Advances the tour, and eases the zoom and pan towards their targets.
    fn animate(&mut self, dt: f64) {
        if let Some(t) = &mut self.tour {
            *t += dt;
            (self.view, self.place) = View::tour(*t, self.size);
            self.moved = true;
        }
        if self.easing() {
            let ease = 1.0 - (-12.0 * dt).exp();
            let (zoom, pan) = (self.zoom * ease, (self.pan.0 * ease, self.pan.1 * ease));
            self.view.zoom((-zoom).exp(), self.anchor, self.size);
            self.view.pan(pan, self.size.1);
            self.zoom -= zoom;
            self.pan = (self.pan.0 - pan.0, self.pan.1 - pan.1);
            self.moved = true;
        }
    }

    /// Renders quickly while the view moves. Once it rests, sharpens a band of rows per frame.
    fn draw(&mut self, window: &mut Window) {
        let (size, view) = (self.size, &self.view);
        if self.moved {
            (self.moved, self.sharp_rows) = (false, 0);
            view.render(window.pixels(), size, 0..size.1, 1);
        } else if self.sharp_rows < size.1 {
            let rows = self.sharp_rows..(self.sharp_rows + size.1 / 8 + 1).min(size.1);
            self.sharp_rows = rows.end;
            view.render(window.pixels(), size, rows, 3);
        }

        let title = match self.place {
            "" => " mandelbrot ".to_owned(),
            place => format!(" mandelbrot · {place} "),
        };
        window.text(1, 0, Text::new(&title).fg(0x10_1010).bg(0xff_ffff).bold());
        // As many digits as it takes to tell neighboring pixels apart.
        let digits = (-(view.span / size.1 as f64).log10()).ceil().max(3.0) as usize;
        let zoom = View::home(size).span / view.span;
        let touring = self.tour.map_or("", |_| " · touring");
        let info = format!(
            " {:+.digits$} {:+.digits$}i · zoom {zoom:.1e} · {} iterations{touring} ",
            view.x,
            view.y,
            view.max_iter(),
        );
        window.text(1, 1, Text::new(&info).bg(0).dim());
        let (_, rows) = window.cells();
        let hints = concat!(
            " drag/arrows move · scroll/+/- zoom · 1-4 places",
            " · r reset · space tour · f fps · esc quit ",
        );
        window.text(1, rows - 1, Text::new(hints).bg(0).dim());
    }
}

fn main() -> std::io::Result<()> {
    let mut window = Window::open(WindowOptions {
        show_fps: true,
        ..Default::default()
    })?;
    let mut explorer = Explorer::new(window.size(), Some(0.0));
    // When the last frame was drawn, unless the explorer was resting.
    let mut last = None;
    while let Some(event) = window.next_event()? {
        match event {
            Event::Key(k) if k.state != KeyState::Release => match k.key {
                Key::Escape | Key::Char('q') if k.state == KeyState::Press => {
                    window.dialog("Leave the Mandelbrot set?");
                }
                Key::Char('f') if k.state == KeyState::Press => {
                    window.set_show_fps(!window.show_fps());
                }
                _ => explorer.key(&k),
            },
            Event::Mouse(m) => explorer.mouse(&m),
            Event::Resize { width, height } => {
                (explorer.size, explorer.moved) = ((width, height), true);
            }
            Event::Dialog { ok: true } => break,
            Event::Focus(false) | Event::Dialog { ok: false } => explorer.drag = None,
            Event::Redraw => {
                let now = Instant::now();
                let dt = last.map_or(0.0, |last: Instant| {
                    now.duration_since(last).as_secs_f64().min(0.1)
                });
                last = Some(now);
                explorer.animate(dt);
                explorer.draw(&mut window);
                window.present()?;
            }
            _ => {}
        }
        // Draw every frame while there is something to show, else wait for input.
        let busy = explorer.busy();
        window.set_continuous(busy);
        if !busy {
            last = None;
        }
    }
    Ok(())
}
