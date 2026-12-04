//! Fireworks over a sleeping city, drawn with additive glow and fading trails.
//!
//! Rockets launch on their own and burst into peonies, rings, hearts, golden
//! willows, and crackling or strobing stars. Click to send a rocket to the
//! pointer (hold and drag for a stream of them), right click for an instant
//! burst, and press space for a grand finale. `f` toggles the frame rate
//! counter, and escape or `q` asks whether to quit.

use std::f32::consts::TAU;
use std::hash::{BuildHasher, RandomState};
use std::time::Instant;

use kitbuf::{Button, Event, Key, KeyState, MouseKind, Text, Window, WindowOptions, rgb};

type Vec2 = (f32, f32);
/// Linear light, where 1.0 is bright and more glows towards white.
type Color = [f32; 3];

/// Marks scene pixels that hide the fireworks: the buildings.
const SOLID: u32 = 1 << 24;
const ROCKET: Color = [1.6, 1.2, 0.8];
const GOLD: Color = [1.2, 0.7, 0.25];
const WHITE: Color = [4.0; 3];
const EMBER: Color = [0.3, 0.06, 0.0];
const FAR_CITY: u32 = rgb(14, 12, 30);
const NEAR_CITY: u32 = rgb(5, 5, 11);
const WINDOW: u32 = rgb(190, 140, 70);
/// Seconds of simulation per update. Fixed, so the show looks and runs the same at any frame rate.
const STEP: f32 = 1.0 / 60.0;

/// A xorshift pseudo random number generator.
struct Rng(u64);

impl Rng {
    const fn bits(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A number in `low..high`.
    fn range(&mut self, low: f32, high: f32) -> f32 {
        low + (high - low) * (self.bits() >> 40) as f32 / (1 << 24) as f32
    }

    fn chance(&mut self, probability: f32) -> bool {
        self.range(0.0, 1.0) < probability
    }
}

/// How a shell bursts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Peony,
    Ring,
    Heart,
    Willow,
    Crackle,
    Strobe,
}

const SHAPES: [Shape; 6] = [
    Shape::Peony,
    Shape::Ring,
    Shape::Heart,
    Shape::Willow,
    Shape::Crackle,
    Shape::Strobe,
];

/// What a particle is, which decides how it moves and what it does.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// Climbs until it stops, then bursts into the shape with the hue.
    Rocket(Shape, f32),
    Star,
    /// Sheds embers that hang in the air.
    Willow,
    /// Pops into white flashes when it burns out.
    Crackle,
    /// Flickers on and off.
    Strobe,
    /// Trails behind rockets and willows.
    Spark,
}

struct Particle {
    kind: Kind,
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    /// Colors at birth and at death.
    colors: [Color; 2],
    age: f32,
    life: f32,
}

impl Particle {
    const fn new(kind: Kind, (x, y): Vec2, (vx, vy): Vec2, colors: [Color; 2], life: f32) -> Self {
        Self {
            kind,
            x,
            y,
            vx,
            vy,
            colors,
            age: 0.0,
            life,
        }
    }

    /// Moves forward in time, slowed by drag and pulled down by gravity.
    fn step(&mut self, screen_height: f32) {
        // Drag, as the fraction of speed lost per second, and gravity, in screen heights per s².
        let (drag, gravity) = match self.kind {
            Kind::Rocket(..) => (0.0, 1.0),
            Kind::Willow => (2.0, 0.3),
            Kind::Spark => (3.0, 0.1),
            _ => (2.0, 0.15),
        };
        let damp = 1.0 - drag * STEP;
        self.vx *= damp;
        self.vy = (self.vy + gravity * screen_height * STEP) * damp;
        self.x += self.vx * STEP;
        self.y += self.vy * STEP;
        self.age += STEP;
    }

    /// A spark falling off somewhere along the path since the last step.
    fn spark(&self, from: Vec2, rng: &mut Rng, life: f32) -> Self {
        let (dx, dy) = (self.x - from.0, self.y - from.1);
        let s = rng.range(0.0, 1.0);
        let at = (from.0 + dx * s, from.1 + dy * s);
        let drift = self.vy * rng.range(-0.05, 0.05);
        let vel = (self.vx * 0.2 + drift, self.vy * 0.2);
        let colors = [self.colors[0].map(|c| c * 0.5), EMBER];
        Self::new(Kind::Spark, at, vel, colors, life * rng.range(0.5, 1.0))
    }

    /// Adds the path since the last step to the light, so fast particles leave unbroken streaks.
    fn draw(&self, light: &mut [Color], width: usize, from: Vec2, rng: &mut Rng) {
        let t = self.age / self.life;
        // Fresh stars burn white hot, and old ones sputter.
        let heat = (1.0 - self.age * 8.0).max(0.0);
        let mut bright = (1.0 - t) * (1.0 - t).sqrt();
        if (t > 0.7 && rng.chance(0.3)) || (self.kind == Kind::Strobe && rng.chance(0.75)) {
            bright *= 0.15;
        }
        // Light builds up where a particle lingers, so slow ones give off less per step.
        let (dx, dy) = (self.x - from.0, self.y - from.1);
        let length = dx.abs().max(dy.abs());
        bright *= length.clamp(0.15, 1.0);
        let [start, end] = self.colors;
        let color: Color = std::array::from_fn(|i| {
            let c = start[i] + (end[i] - start[i]) * t;
            (c + (1.5 - c) * heat) * bright
        });
        let steps = length.ceil().max(1.0);
        for i in 1..=steps as usize {
            let s = i as f32 / steps;
            splat(light, width, from.0 + dx * s, from.1 + dy * s, color);
        }
    }
}

/// Adds light at a point, spread over the four nearest pixels.
fn splat(light: &mut [Color], width: usize, x: f32, y: f32, color: Color) {
    let height = light.len() / width;
    if x < 0.0 || y < 0.0 || x >= (width - 1) as f32 || y >= (height - 1) as f32 {
        return;
    }
    let (fx, fy) = (x.fract(), y.fract());
    let i = y as usize * width + x as usize;
    for (dy, wy) in [(0, 1.0 - fy), (width, fy)] {
        for (dx, wx) in [(0, 1.0 - fx), (1, fx)] {
            for (c, add) in light[i + dy + dx].iter_mut().zip(color) {
                *c += add * wx * wy;
            }
        }
    }
}

/// A saturated color for a hue in turns, with a little white mixed in.
fn hue_color(hue: f32) -> Color {
    [0.0, 4.0, 2.0].map(|offset| {
        let c = ((hue * 6.0 + offset).rem_euclid(6.0) - 3.0).abs() - 1.0;
        c.clamp(0.0, 1.0) * 0.8 + 0.2
    })
}

/// A random point on or just inside the unit sphere, seen from the side.
fn sphere(rng: &mut Rng) -> Vec2 {
    let z = rng.range(-1.0, 1.0);
    let (sin, cos) = rng.range(0.0, TAU).sin_cos();
    let r = (1.0 - z * z).sqrt() * rng.range(0.9, 1.0);
    (r * cos, r * sin)
}

/// A point on a circle seen at an angle: squashed, then rotated.
fn ring(t: f32, squash: f32, (sin, cos): Vec2) -> Vec2 {
    let (x, y) = (t.cos(), t.sin() * squash);
    (x * cos - y * sin, x * sin + y * cos)
}

/// The classic heart curve, scaled to about unit size.
fn heart(t: f32) -> Vec2 {
    let (sin, cos) = t.sin_cos();
    let y = 13.0 * cos - 5.0 * (2.0 * t).cos() - 2.0 * (3.0 * t).cos() - (4.0 * t).cos();
    (16.0 * sin.powi(3) / 17.0, -y / 17.0)
}

/// The fireworks show: particles, the light they leave behind, and the scenery.
struct Show {
    width: usize,
    height: usize,
    /// Light per pixel, fading a little every step to leave trails.
    light: Vec<Color>,
    /// Night sky and city, with `SOLID` set on buildings.
    scene: Vec<u32>,
    particles: Vec<Particle>,
    /// Light of recent bursts reflected by the sky and the city.
    glow: Color,
    rng: Rng,
    /// Seconds until the next automatic launch.
    next_launch: f32,
    /// Seconds left of the finale.
    finale: f32,
}

impl Show {
    fn new(width: usize, height: usize) -> Self {
        let mut show = Self {
            width,
            height,
            light: Vec::new(),
            scene: Vec::new(),
            particles: Vec::new(),
            glow: [0.0; 3],
            rng: Rng(RandomState::new().hash_one(0) | 1),
            next_launch: 0.0,
            // Open with a short barrage.
            finale: 0.7,
        };
        show.resize(width, height);
        show
    }

    /// Starts over with a new sky and city for a new canvas size.
    fn resize(&mut self, width: usize, height: usize) {
        (self.width, self.height) = (width, height);
        self.light = vec![[0.0; 3]; width * height];
        self.particles.clear();
        let u = height as f32;
        // A deep blue sky, warming to purple at the horizon, with stars.
        self.scene = Vec::from_fn(width * height, |i| {
            let t = (((i / width) as f32 / u).powi(2) * 30.0) as u8;
            rgb(2 + t, 3 + t / 3, 12 + t + t / 5)
        });
        for _ in 0..width * height / 900 {
            let x = self.rng.range(0.0, width as f32) as usize;
            let y = (self.rng.range(0.0, 1.0).powi(2) * 0.8 * u) as usize;
            let v = self.rng.range(30.0, 150.0) as u8;
            self.scene[y * width + x] = rgb(v, v, v.saturating_add(25));
        }
        // A row of distant buildings, and a nearer one with lit windows.
        for (color, tallest, near) in [(FAR_CITY, 0.24, false), (NEAR_CITY, 0.15, true)] {
            let mut x0 = 0;
            while x0 < width {
                let x1 = (x0 + 3 + (self.rng.range(0.03, 0.09) * u) as usize).min(width);
                let top = height - (self.rng.range(0.04, tallest) * u) as usize;
                let lit = self.rng.bits() & self.rng.bits();
                for (y, x) in (top..height).flat_map(|y| (x0..x1).map(move |x| (y, x))) {
                    let (dx, dy) = (x - x0, y - top);
                    let on = (lit >> ((dx / 4 * 7 + dy / 5 * 13) % 64)) & 1 == 1;
                    let window = near && on && dx % 4 != 0 && dy % 5 >= 3 && x + 1 < x1;
                    self.scene[y * width + x] = SOLID | if window { WINDOW } else { color };
                }
                let gap = self.rng.range(0.0, 0.02 * u) as usize;
                x0 = x1 + if near { gap } else { 0 };
            }
        }
    }

    /// A random firework shape and hue.
    fn pick(&mut self) -> (Shape, f32) {
        let shape = SHAPES[self.rng.bits() as usize % SHAPES.len()];
        (shape, self.rng.range(0.0, 1.0))
    }

    /// Sends a rocket up from the bottom to burst at (`x`, `y`).
    fn launch(&mut self, x: f32, y: f32, (shape, hue): (Shape, f32)) {
        let u = self.height as f32;
        let start = (x + self.rng.range(-0.15, 0.15) * u, u + 2.0);
        // Just fast enough to coast to a stop at the target.
        let vy = -(2.0 * u * (start.1 - y).max(4.0)).sqrt();
        let vel = ((x - start.0) * u / -vy, vy);
        let rocket = Particle::new(Kind::Rocket(shape, hue), start, vel, [ROCKET; 2], 9.0);
        self.particles.push(rocket);
    }

    /// Launches a random firework to burst at (`x`, `y`).
    fn fire(&mut self, x: f32, y: f32) {
        let what = self.pick();
        self.launch(x, y, what);
    }

    /// Bursts a firework at (`x`, `y`), lighting up the sky and the city.
    fn burst(&mut self, x: f32, y: f32, (shape, hue): (Shape, f32)) {
        let rng = &mut self.rng;
        let (base, other) = (hue_color(hue), hue_color(hue + rng.range(0.25, 0.75)));
        let speed = rng.range(0.35, 0.55) * self.height as f32;
        let (squash, tilt) = (rng.range(0.25, 1.0), rng.range(0.0, TAU).sin_cos());
        let (kind, colors, life) = match shape {
            Shape::Peony | Shape::Ring if rng.chance(0.4) => (Kind::Star, [base, other], 1.7),
            Shape::Peony | Shape::Ring => (Kind::Star, [base; 2], 1.7),
            Shape::Heart => (Kind::Star, [hue_color(0.96); 2], 1.8),
            Shape::Willow => (Kind::Willow, [GOLD, EMBER], 3.2),
            Shape::Crackle => (Kind::Crackle, [[1.2, 0.95, 0.6]; 2], 1.0),
            Shape::Strobe => (Kind::Strobe, [[0.9, 0.95, 1.2]; 2], 2.0),
        };
        let count = if shape == Shape::Ring { 80 } else { 120 };
        for i in 0..count {
            let t = i as f32 / count as f32 * TAU;
            let (dx, dy) = match shape {
                Shape::Ring => ring(t, squash, tilt),
                Shape::Heart => heart(t),
                _ => sphere(rng),
            };
            // Peonies have a pistil: a smaller sphere of another color inside.
            let pistil = shape == Shape::Peony && i % 4 == 0;
            let v = if pistil { speed * 0.45 } else { speed };
            let colors = if pistil { [other; 2] } else { colors };
            let life = life * rng.range(0.75, 1.25);
            let star = Particle::new(kind, (x, y), (dx * v, dy * v), colors, life);
            self.particles.push(star);
        }
        for (glow, c) in self.glow.iter_mut().zip(colors[0]) {
            *glow = (*glow + c * 0.25).min(1.0);
        }
    }

    /// Launches rockets on its own, much faster during the finale.
    fn autopilot(&mut self) {
        self.finale = (self.finale - STEP).max(0.0);
        self.next_launch -= STEP;
        if self.next_launch > 0.0 {
            return;
        }
        let (w, u) = (self.width as f32, self.height as f32);
        if self.finale <= 0.0 && self.rng.chance(0.2) {
            // A salvo: the same firework fanned out in a V across the sky.
            let (what, count) = (self.pick(), if self.rng.chance(0.5) { 3_i32 } else { 5 });
            let y = self.rng.range(0.15, 0.3) * u;
            for i in 0..count {
                let x = w * (i + 1) as f32 / (count + 1) as f32;
                self.launch(x, y + (i - count / 2).abs() as f32 * 0.05 * u, what);
            }
            self.next_launch = self.rng.range(1.5, 2.5);
        } else {
            let (x, y) = (self.rng.range(0.1, 0.9) * w, self.rng.range(0.12, 0.45) * u);
            self.fire(x, y);
            let pace = if self.finale > 0.0 { 0.12 } else { 1.0 };
            self.next_launch = self.rng.range(0.2, 0.9) * pace;
        }
    }

    /// Moves time forward: fades the trails, then moves and draws every particle.
    fn update(&mut self) {
        const FADE: f32 = 0.86;
        self.autopilot();
        self.light.iter_mut().flatten().for_each(|c| *c *= FADE);
        self.glow = self.glow.map(|g| g * FADE);
        let (u, mut born, mut bursts) = (self.height as f32, Vec::new(), Vec::new());
        self.particles.retain_mut(|p| {
            let from = (p.x, p.y);
            p.step(u);
            match p.kind {
                Kind::Rocket(shape, hue) if p.vy >= 0.0 => {
                    bursts.push((p.x, p.y, (shape, hue)));
                    return false;
                }
                Kind::Rocket(..) => born.extend((0..3).map(|_| p.spark(from, &mut self.rng, 0.8))),
                Kind::Willow => born.push(p.spark(from, &mut self.rng, 2.0)),
                Kind::Crackle if p.age >= p.life => {
                    for _ in 0..3 {
                        let (dx, dy) = sphere(&mut self.rng);
                        let vel = (dx * 0.1 * u, dy * 0.1 * u);
                        let life = self.rng.range(0.05, 0.12);
                        born.push(Particle::new(Kind::Star, (p.x, p.y), vel, [WHITE; 2], life));
                    }
                }
                _ => {}
            }
            if p.age >= p.life {
                return false;
            }
            p.draw(&mut self.light, self.width, from, &mut self.rng);
            true
        });
        if self.particles.len() < 50_000 {
            self.particles.append(&mut born);
        }
        for (x, y, what) in bursts {
            self.burst(x, y, what);
        }
    }

    /// Composes the scene and the light into the canvas.
    fn render(&self, pixels: &mut [u32]) {
        let sky = self.glow.map(|g| (g * 18.0) as u32);
        let city = self.glow.map(|g| (g * 30.0) as u32);
        // A soft shoulder, so that bright light and overlaps glow white.
        let tone = |v: f32| (255.0 * v / (0.6 + v)) as u32;
        for ((pixel, &bg), light) in pixels.iter_mut().zip(&self.scene).zip(&self.light) {
            let channel = |i: usize| {
                let base = (bg >> (16 - 8 * i)) & 0xff;
                let add = if bg & SOLID == 0 {
                    sky[i] + tone(light[i])
                } else {
                    city[i]
                };
                (base + add).min(255) << (16 - 8 * i)
            };
            *pixel = channel(0) | channel(1) | channel(2);
        }
    }
}

fn main() -> std::io::Result<()> {
    let mut window = Window::open(WindowOptions {
        show_fps: true,
        ..Default::default()
    })?;
    let (width, height) = window.size();
    let mut show = Show::new(width, height);
    let (mut held, mut stream) = (false, 0.0);
    let mut last = Instant::now();
    // Time passed but not yet simulated.
    let mut lag = 0.0;

    while let Some(event) = window.next_event()? {
        match event {
            Event::Key(k) if k.state == KeyState::Press => match k.key {
                Key::Escape | Key::Char('q') => window.dialog("Leave the fireworks?"),
                Key::Char('f') => window.set_show_fps(!window.show_fps()),
                Key::Char(' ') => (show.finale, show.next_launch) = (4.0, 0.0),
                _ => {}
            },
            Event::Mouse(m) => match m.kind {
                MouseKind::Press(Button::Left) => (held, stream) = (true, 0.0),
                MouseKind::Release(Button::Left) => held = false,
                MouseKind::Press(Button::Right) => {
                    let what = show.pick();
                    show.burst(m.x, m.y, what);
                }
                _ => {}
            },
            Event::Resize { width, height } => show.resize(width, height),
            Event::Focus(false) | Event::Dialog { ok: false } => held = false,
            Event::Dialog { ok: true } => break,
            Event::Redraw => {
                // Catch up in fixed steps, but skip time lost to long stalls.
                let now = Instant::now();
                lag = (lag + now.duration_since(last).as_secs_f32()).min(0.25);
                last = now;
                let steps = (lag / STEP) as u32;
                lag -= steps as f32 * STEP;
                for _ in 0..steps {
                    // Holding the button down sends a stream of rockets to the pointer.
                    if held && let Some((x, y)) = window.mouse_position() {
                        stream -= STEP;
                        if stream <= 0.0 {
                            show.fire(x, y);
                            stream = 0.12;
                        }
                    }
                    show.update();
                }
                show.render(window.pixels());

                window.text(1, 0, Text::new(" kitbuf fireworks ").reverse().bold());
                let (_, rows) = window.cells();
                let hint =
                    "click/drag launch · right click burst · space finale · f fps · esc quit";
                window.text(1, rows - 1, Text::new(hint).dim());
                window.present()?;
                window.request_redraw();
            }
            _ => {}
        }
    }
    Ok(())
}
