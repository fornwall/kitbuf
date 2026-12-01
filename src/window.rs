//! The window: terminal setup, the frame loop and input dispatch.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::input::{Event, Input, Key, KeyEvent, KeyState, MouseEvent, Parser, RawMouse};
use crate::kitty::{self, Layout, Rect, Renderer};
use crate::overlay::{Dialog, Overlay, Text};
use crate::sys::{TermSize, Tty};

/// Frames sent but not yet acknowledged by the terminal before `present` blocks.
/// Two lets the next frame travel while the terminal handles the last one,
/// while bounding queued up frames, and so latency, to one.
const MAX_IN_FLIGHT: usize = 2;
/// How long to wait for answers to the startup queries.
const QUERY_TIMEOUT: Duration = Duration::from_secs(3);
/// After this long without acknowledgements, assume they were lost.
const ACK_TIMEOUT: Duration = Duration::from_secs(10);
/// How often to check the terminal size when it does not report resizes.
const SIZE_POLL: Duration = Duration::from_millis(250);
/// How long to wait for the rest of an escape sequence before taking the
/// escape byte as the escape key.
const ESCAPE_TIMEOUT: Duration = Duration::from_millis(20);
/// Kitty keyboard flags: disambiguate, report releases, all keys as escapes, text.
const KEYBOARD_FLAGS: u8 = 1 | 2 | 8 | 16;

/// Leaves the terminal as it was found, then requests the device attributes,
/// which the terminal answers after any replies still on their way.
const TEARDOWN: &[u8] = b"\x1b[<u\x1b[?2048l\x1b[?1004l\x1b[?1016l\x1b[?1006l\x1b[?1003l\
\x1b]111\x1b\\\x1b[0m\x1b[2J\x1b[?7h\x1b[?25h\x1b[?1049l\x1b[c";

/// Options for opening a [`Window`], created by [`Window::builder`].
#[derive(Debug, Clone, Copy)]
#[must_use]
pub struct Builder {
    scale: u32,
    max_fps: u32,
    continuous: bool,
    show_fps: bool,
    background: u32,
}

impl Default for Builder {
    fn default() -> Self {
        Self {
            scale: 2,
            max_fps: 60,
            continuous: true,
            show_fps: false,
            background: 0,
        }
    }
}

impl Builder {
    /// Size of a canvas pixel in terminal pixels, 2 by default. Higher is faster and blockier.
    pub fn scale(mut self, scale: u32) -> Self {
        self.scale = scale.max(1);
        self
    }

    /// Upper limit on frames per second (60 by default), or 0 for no limit.
    pub const fn max_fps(mut self, fps: u32) -> Self {
        self.max_fps = fps;
        self
    }

    /// Whether every frame is drawn (the default), or only those asked for.
    /// See [`Window::set_continuous`].
    pub const fn continuous(mut self, continuous: bool) -> Self {
        self.continuous = continuous;
        self
    }

    /// Shows a frame rate counter in the lower right corner.
    pub const fn show_fps(mut self, show: bool) -> Self {
        self.show_fps = show;
        self
    }

    /// Color, as `0x00RRGGBB`, of the terminal background around the canvas. Black by default.
    pub const fn background(mut self, color: u32) -> Self {
        self.background = color;
        self
    }

    /// Opens the window: switches to the alternate screen and starts reading input.
    ///
    /// # Errors
    ///
    /// Fails if there is no terminal, or if it does not support the kitty
    /// graphics protocol with animation (Ghostty 1.4+ and kitty 0.49+ do).
    pub fn open(self) -> io::Result<Window> {
        let (term, snapshot, size) = if let Some(path) = std::env::var_os("KITBUF_SNAPSHOT") {
            let env = |name| std::env::var(name).ok();
            let (w, h) = env("KITBUF_SNAPSHOT_SIZE")
                .and_then(|s| {
                    s.split_once('x')
                        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                })
                .unwrap_or((1600, 900));
            let frames_left = env("KITBUF_SNAPSHOT_FRAMES")
                .and_then(|s| s.parse().ok())
                .unwrap_or(60);
            let snapshot = Snapshot {
                path: path.into(),
                frames_left,
            };
            let size = TermSize {
                cols: w / 10,
                rows: h / 20,
                width_px: w,
                height_px: h,
            };
            (None, Some(snapshot), size)
        } else {
            let (term, size) = Term::open(self.background)?;
            (Some(term), None, size)
        };
        let mut window = Window {
            term,
            snapshot,
            open: true,
            scale: self.scale,
            size: TermSize::default(),
            width: 0,
            height: 0,
            pixels: Vec::new(),
            overlay: Overlay::default(),
            dialog: None,
            events: VecDeque::new(),
            keys: Vec::new(),
            mouse: None,
            continuous: self.continuous,
            redraw: true,
            frame_interval: Duration::from_secs(1)
                .checked_div(self.max_fps)
                .unwrap_or_default(),
            next_frame: Instant::now(),
            fps: Fps {
                show: self.show_fps,
                frames: 0,
                since: Instant::now(),
                value: 0.0,
            },
            last_layout: None,
        };
        window.resize(size);
        window.events.clear();
        Ok(window)
    }
}

/// A full-screen pixel canvas in the terminal.
///
/// Loop over [`next_event`](Self::next_event). On [`Event::Redraw`], draw
/// into [`pixels`](Self::pixels), overlay [`text`](Self::text) if you like,
/// and call [`present`](Self::present) to show the frame. Dropping the window
/// restores the terminal.
#[derive(Debug)]
pub struct Window {
    term: Option<Term>,
    snapshot: Option<Snapshot>,
    /// False once closed by ctrl+c or a failing terminal.
    open: bool,
    scale: u32,
    size: TermSize,
    width: usize,
    height: usize,
    pixels: Vec<u32>,
    overlay: Overlay,
    dialog: Option<Dialog>,
    /// Events for [`Window::next_event`] to return.
    events: VecDeque<Event>,
    /// Keys held down, in a list as there are only ever a few.
    keys: Vec<Key>,
    mouse: Option<(f32, f32)>,
    /// Whether every frame is drawn, or only those asked for.
    continuous: bool,
    /// Whether a frame was asked for, by the program or for a change kitbuf made.
    redraw: bool,
    /// Minimum time between frames, zero for no limit.
    frame_interval: Duration,
    /// When the next frame may be sent.
    next_frame: Instant,
    fps: Fps,
    last_layout: Option<Layout>,
}

/// The live terminal connection.
#[derive(Debug)]
struct Term {
    tty: Tty,
    parser: Parser,
    pending: Vec<Input>,
    pixel_mouse: bool,
    key_releases: bool,
    poll_size: bool,
    /// Frames sent but not yet acknowledged by the terminal.
    in_flight: usize,
    /// When the last frame was sent.
    sent_at: Instant,
    queue: Arc<Queue>,
    writer: Option<JoinHandle<io::Result<()>>>,
}

/// Hands jobs to the writer thread, and pixel buffers back for reuse.
#[derive(Debug, Default)]
struct Queue {
    state: Mutex<Queued>,
    /// Notified when a job is added.
    added: Condvar,
}

#[derive(Debug, Default)]
struct Queued {
    jobs: Vec<Job>,
    /// A pixel buffer the writer is done with, or an empty one.
    spare: Vec<u32>,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, Queued> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug)]
enum Job {
    Frame {
        pixels: Vec<u32>,
        layout: Layout,
        text: Vec<u8>,
    },
    Close,
}

/// Headless mode for screenshots and tests, enabled by `KITBUF_SNAPSHOT`.
#[derive(Debug)]
struct Snapshot {
    path: PathBuf,
    /// Frames to show before saving the canvas to `path` and closing.
    frames_left: u32,
}

#[derive(Debug)]
struct Fps {
    show: bool,
    frames: u32,
    since: Instant,
    value: f32,
}

impl Window {
    /// Opens a window with default options. See [`Window::builder`] for more control.
    ///
    /// # Errors
    ///
    /// Fails if there is no terminal, or if it does not support the kitty
    /// graphics protocol with animation (Ghostty 1.4+ and kitty 0.49+ do).
    pub fn open() -> io::Result<Self> {
        Builder::default().open()
    }

    /// Options for opening a window.
    pub fn builder() -> Builder {
        Builder::default()
    }

    /// Waits for the next event, or returns `None` once ctrl+c has closed the
    /// window or the terminal has failed.
    ///
    /// Input comes first. [`Event::Redraw`] follows when no input is waiting,
    /// a frame is wanted (see [`set_continuous`](Self::set_continuous)), the
    /// frame rate limit allows it and the terminal has caught up with earlier
    /// frames. So frames are drawn from the freshest input, and over a slow
    /// link the frame rate drops instead of latency building up.
    pub fn next_event(&mut self) -> Option<Event> {
        loop {
            if !self.open {
                return None;
            }
            if let Some(event) = self.events.pop_front() {
                return Some(event);
            }
            let timeout = self.redraw_due().map_or(Duration::MAX, |due| {
                due.saturating_duration_since(Instant::now())
            });
            self.wait_input(timeout);
            if self.events.is_empty()
                && self.open
                && self.redraw_due().is_some_and(|due| due <= Instant::now())
            {
                self.redraw = false;
                return Some(Event::Redraw);
            }
        }
    }

    /// Asks for an [`Event::Redraw`], for when not drawing
    /// [continuously](Self::set_continuous).
    pub const fn request_redraw(&mut self) {
        self.redraw = true;
    }

    /// Whether every frame is drawn (the default), or only those asked for.
    ///
    /// Continuously, [`Event::Redraw`] comes for every frame, as animation
    /// needs. Otherwise it only comes after [`request_redraw`](Self::request_redraw)
    /// or when kitbuf needs one, such as after a resize, and the window does
    /// no work while it waits for input.
    pub const fn set_continuous(&mut self, continuous: bool) {
        self.continuous = continuous;
    }

    /// Canvas size in pixels.
    #[must_use]
    pub const fn size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// The canvas, `width * height` pixels as `0x00RRGGBB`, row by row from the top left.
    ///
    /// The contents stay as they are between frames.
    pub fn pixels(&mut self) -> &mut [u32] {
        &mut self.pixels
    }

    /// Terminal size in text cells (columns, rows), for use with [`text`](Self::text).
    #[must_use]
    pub fn cells(&self) -> (i32, i32) {
        (self.size.cols.into(), self.size.rows.into())
    }

    /// Size of a canvas pixel in terminal pixels.
    #[must_use]
    pub const fn scale(&self) -> u32 {
        self.scale
    }

    /// Changes the size of a canvas pixel, resizing the canvas.
    pub fn set_scale(&mut self, scale: u32) {
        self.scale = scale.max(1);
        self.update_canvas();
    }

    /// Whether the frame rate counter is shown.
    #[must_use]
    pub const fn show_fps(&self) -> bool {
        self.fps.show
    }

    /// Shows or hides the frame rate counter.
    pub const fn set_show_fps(&mut self, show: bool) {
        self.fps.show = show;
        self.redraw = true;
    }

    /// Whether a key is held down.
    #[must_use]
    pub fn is_key_down(&self, key: Key) -> bool {
        self.keys.contains(&key)
    }

    /// The last known mouse position on the canvas, in canvas pixels.
    #[must_use]
    pub const fn mouse_pos(&self) -> Option<(f32, f32)> {
        self.mouse
    }

    /// Draws text over the canvas in the next frame, starting at a zero based
    /// cell. Text is clipped to the screen, and each char takes up one cell.
    ///
    /// Like the pixels, text is drawn per frame: call this before every
    /// [`present`](Self::present) that should show it.
    pub fn text(&mut self, col: i32, row: i32, text: impl Into<Text>) {
        self.overlay.put(col, row, &text.into());
    }

    /// Opens a modal dialog with the message and OK and Cancel buttons.
    ///
    /// While it is open, the dialog takes all key and mouse input. When it is
    /// closed, [`Event::Dialog`] tells whether OK was chosen.
    pub fn dialog(&mut self, message: &str) {
        self.dialog = Some(Dialog::new(message));
        self.redraw = true;
    }

    /// Shows the canvas and text drawn since the last frame.
    ///
    /// Call it on [`Event::Redraw`]. At other times, it first waits as
    /// [`next_event`](Self::next_event) would for the frame rate limit and
    /// for the terminal to catch up with earlier frames.
    ///
    /// # Errors
    ///
    /// Fails if the terminal can no longer be written to.
    pub fn present(&mut self) -> io::Result<()> {
        if !self.open {
            return Ok(());
        }
        if let Some(term) = &mut self.term
            && let Err(e) = term.wait_ready(self.next_frame)
        {
            self.open = false;
            return Err(e);
        }
        self.fps.tick();
        if self.fps.show {
            let label = format!("{} fps", self.fps.value.round() as u32);
            let (cols, rows) = self.cells();
            let col = cols - label.len() as i32;
            self.overlay.put(col, rows - 1, &Text::new(label).dim());
        }
        if let Some(dialog) = &self.dialog {
            dialog.draw(&mut self.overlay);
        }
        let layout = Layout {
            width: self.width,
            height: self.height,
            cols: self.size.cols,
            rows: self.size.rows,
        };
        if self.last_layout != Some(layout) {
            // A new image clears the screen, text included.
            self.overlay.forget_screen();
            self.last_layout = Some(layout);
        }
        let mut text = Vec::new();
        self.overlay.flush(&mut text);
        self.next_frame = (self.next_frame + self.frame_interval).max(Instant::now());
        if let Some(snapshot) = &mut self.snapshot {
            snapshot.frames_left = snapshot.frames_left.saturating_sub(1);
            if snapshot.frames_left == 0 {
                self.open = false;
                let rect = Rect {
                    x: 0,
                    y: 0,
                    w: self.width,
                    h: self.height,
                };
                std::fs::write(
                    &snapshot.path,
                    kitty::encode(&self.pixels, self.width, rect, None).0,
                )?;
            }
            return Ok(());
        }
        let Some(term) = &mut self.term else {
            return Ok(());
        };
        let mut pixels = std::mem::take(&mut term.queue.lock().spare);
        pixels.clear();
        pixels.extend_from_slice(&self.pixels);
        let job = Job::Frame {
            pixels,
            layout,
            text,
        };
        if let Err(e) = term.send(job) {
            self.open = false;
            return Err(e);
        }
        term.in_flight += 1;
        term.sent_at = Instant::now();
        Ok(())
    }

    /// When the next frame is due, if one is wanted and the terminal has room for it.
    fn redraw_due(&self) -> Option<Instant> {
        let wanted = self.continuous || self.redraw || self.snapshot.is_some();
        let room = self.term.as_ref().is_none_or(Term::has_room);
        (wanted && room).then_some(self.next_frame)
    }

    /// Reads and handles input, waiting up to `timeout` for some to arrive.
    fn wait_input(&mut self, timeout: Duration) {
        match &mut self.term {
            Some(term) => {
                if term.wait_input(timeout).is_err() {
                    self.open = false;
                }
            }
            // Snapshots always want a frame, so the timeout is finite.
            None => thread::sleep(timeout),
        }
        self.handle_pending();
    }

    /// Handles the input read from the terminal so far.
    fn handle_pending(&mut self) {
        let inputs = self
            .term
            .as_mut()
            .map_or_default(|t| std::mem::take(&mut t.pending));
        for input in inputs {
            self.handle(input);
        }
    }

    fn handle(&mut self, input: Input) {
        match input {
            Input::Key(key) => {
                if key.state == KeyState::Release {
                    self.keys.retain(|&k| k != key.key);
                } else if self.term.as_ref().is_some_and(|t| t.key_releases)
                    && !self.keys.contains(&key.key)
                {
                    self.keys.push(key.key);
                }
                if is_quit(&key) {
                    self.open = false;
                } else if let Some(dialog) = &mut self.dialog {
                    // The focused button may change, or the dialog close.
                    self.redraw = true;
                    if let Some(ok) = dialog.key(&key) {
                        self.dialog = None;
                        self.events.push_back(Event::Dialog { ok });
                    }
                } else {
                    self.events.push_back(Event::Key(key));
                }
            }
            Input::Mouse(raw) => {
                let event = self.map_mouse(raw);
                self.mouse = Some((event.x, event.y));
                if let Some(dialog) = &mut self.dialog {
                    self.redraw = true;
                    if let Some(ok) = dialog.mouse(&event, self.size.cols, self.size.rows) {
                        self.dialog = None;
                        self.events.push_back(Event::Dialog { ok });
                    }
                } else {
                    self.events.push_back(Event::Mouse(event));
                }
            }
            Input::Focus(focused) => {
                if !focused {
                    // Releases are not reported while unfocused.
                    self.keys.clear();
                }
                self.events.push_back(Event::Focus(focused));
            }
            Input::Resize(size) => self.resize(size),
            _ => {}
        }
    }

    fn map_mouse(&self, raw: RawMouse) -> MouseEvent {
        let TermSize { cols, rows, .. } = self.size;
        let (cell_w, cell_h) = self.cell_size();
        let pixel_mouse = self.term.as_ref().is_some_and(|t| t.pixel_mouse);
        let (px, py) = if pixel_mouse {
            (raw.x as f32, raw.y as f32)
        } else {
            (
                (raw.x.saturating_sub(1) as f32 + 0.5) * cell_w,
                (raw.y.saturating_sub(1) as f32 + 0.5) * cell_h,
            )
        };
        let col = ((px / cell_w) as i32).min(i32::from(cols) - 1);
        let row = ((py / cell_h) as i32).min(i32::from(rows) - 1);
        let x = px * self.width as f32 / (f32::from(cols) * cell_w);
        let y = py * self.height as f32 / (f32::from(rows) * cell_h);
        MouseEvent {
            kind: raw.kind,
            x,
            y,
            col,
            row,
            mods: raw.mods,
        }
    }

    /// Size of a text cell in terminal pixels.
    fn cell_size(&self) -> (f32, f32) {
        let TermSize {
            cols,
            rows,
            width_px,
            height_px,
        } = self.size;
        (
            (width_px / cols.max(1)).max(1).into(),
            (height_px / rows.max(1)).max(1).into(),
        )
    }

    fn resize(&mut self, size: TermSize) {
        if size.cols == 0
            || size.rows == 0
            || size.width_px == 0
            || size.height_px == 0
            || size == self.size
        {
            return;
        }
        if (size.cols, size.rows) != (self.size.cols, self.size.rows) {
            self.overlay.reset(size.cols, size.rows);
        }
        self.size = size;
        self.update_canvas();
        // The image is placed anew, which clears the screen.
        self.redraw = true;
    }

    fn update_canvas(&mut self) {
        let (cell_w, cell_h) = self.cell_size();
        let scale = self.scale as f32;
        let width = ((f32::from(self.size.cols) * cell_w / scale) as usize).max(1);
        let height = ((f32::from(self.size.rows) * cell_h / scale) as usize).max(1);
        if (width, height) != (self.width, self.height) {
            self.width = width;
            self.height = height;
            self.pixels = vec![0; width * height];
            self.events.push_back(Event::Resize { width, height });
            self.redraw = true;
        }
    }
}

/// Whether a key event is ctrl+c, which closes the window.
fn is_quit(key: &KeyEvent) -> bool {
    key.state != KeyState::Release && key.mods.ctrl && key.key == Key::Char('c')
}

impl Drop for Window {
    fn drop(&mut self) {
        if let Some(term) = self.term.take() {
            term.close();
        }
    }
}

impl Fps {
    fn tick(&mut self) {
        self.frames += 1;
        let elapsed = self.since.elapsed().as_secs_f32();
        if elapsed >= 0.5 {
            self.value = self.frames as f32 / elapsed;
            self.frames = 0;
            self.since = Instant::now();
        }
    }
}

/// The version of kitty from an XTVERSION reply like `kitty(0.45.0)`, if it
/// is older than 0.49: those break chunked animation frame data.
fn kitty_before_0_49(reply: &str) -> Option<&str> {
    let version = reply.strip_prefix("kitty(")?.strip_suffix(')')?;
    let mut numbers = version.split('.').map(|n| n.parse::<u32>().unwrap_or(0));
    let major_minor = (numbers.next().unwrap_or(0), numbers.next().unwrap_or(0));
    (major_minor < (0, 49)).then_some(version)
}

/// What the terminal said about itself at startup.
#[derive(Debug, Default)]
struct Probe {
    graphics: Vec<String>,
    keyboard: bool,
    pixel_mouse: bool,
    resize_reports: bool,
    /// Cell size in pixels, zero if unknown.
    cell: (u16, u16),
    version: Option<String>,
}

impl Term {
    fn open(background: u32) -> io::Result<(Self, TermSize)> {
        let mut term = Self {
            tty: Tty::open()?,
            parser: Parser::default(),
            pending: Vec::new(),
            pixel_mouse: false,
            key_releases: false,
            poll_size: false,
            in_flight: 0,
            sent_at: Instant::now(),
            queue: Arc::default(),
            writer: None,
        };
        let probe = term.probe()?;
        let unsupported = |what: &str, reply: Option<&String>| {
            let reply = reply.map_or_else(String::new, |r| format!(" (it replied {r:?})"));
            let tmux = if std::env::var_os("TMUX").is_some() {
                "; tmux is not supported"
            } else {
                ""
            };
            io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "this terminal does not support {what}{reply}, which kitbuf needs (Ghostty 1.4+ and kitty 0.49+ do){tmux}"
                ),
            )
        };
        match probe.graphics.as_slice() {
            [] => return Err(unsupported("the kitty graphics protocol", None)),
            [ok, ..] if ok != "OK" => {
                return Err(unsupported("the kitty graphics protocol", Some(ok)));
            }
            [_] => return Err(unsupported("kitty graphics animation", None)),
            [_, ok, ..] if ok != "OK" => {
                return Err(unsupported("kitty graphics animation", Some(ok)));
            }
            _ => {}
        }
        if let Some(version) = probe.version.as_deref().and_then(kitty_before_0_49) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "kitty {version} garbles animation frames sent in chunks, which kitbuf needs: \
                     please upgrade to kitty 0.49 or later"
                ),
            ));
        }
        term.pixel_mouse = probe.pixel_mouse;
        term.key_releases = probe.keyboard;
        term.poll_size = !probe.resize_reports;

        let mut size = term.tty.size()?;
        if size.width_px == 0 || size.height_px == 0 {
            let (w, h) = probe.cell;
            size.width_px = size.cols.saturating_mul(w);
            size.height_px = size.rows.saturating_mul(h);
        }
        if size.width_px == 0 || size.height_px == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the terminal does not report its size in pixels",
            ));
        }

        let [r, g, b] = [
            background >> 16 & 0xff,
            background >> 8 & 0xff,
            background & 0xff,
        ];
        let keyboard = if probe.keyboard {
            format!("\x1b[>{KEYBOARD_FLAGS}u")
        } else {
            String::new()
        };
        let setup = format!(
            "\x1b[?1049h\x1b[?25l\x1b[?7l\x1b]11;rgb:{r:02x}/{g:02x}/{b:02x}\x1b\\\x1b[2J\
             \x1b[?1003h\x1b[?1006h\x1b[?1016h\x1b[?1004h\x1b[?2048h{keyboard}"
        );
        let mut file = term.tty.file().try_clone()?;
        file.write_all(setup.as_bytes())?;
        let queue = Arc::clone(&term.queue);
        term.writer = Some(
            thread::Builder::new()
                .name("kitbuf-writer".into())
                .spawn(move || writer(file, &queue))?,
        );
        Ok((term, size))
    }

    /// Queries the terminal's capabilities, ending with a device attributes
    /// request that every terminal answers.
    fn probe(&mut self) -> io::Result<Probe> {
        let mut out = Vec::new();
        kitty::probe(&mut out);
        out.extend_from_slice(b"\x1b[?u\x1b[?1016$p\x1b[?2048$p\x1b[16t\x1b[>0q\x1b[c");
        self.tty.file().write_all(&out)?;
        let deadline = Instant::now() + QUERY_TIMEOUT;
        let mut probe = Probe::default();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the terminal did not answer queries",
                ));
            }
            self.read(left)?;
            for input in self.pending.drain(..) {
                match input {
                    Input::Graphics {
                        id: kitty::PROBE_ID,
                        message,
                    } => probe.graphics.push(message),
                    Input::KeyboardFlags => probe.keyboard = true,
                    Input::Mode { mode: 1016, status } => {
                        probe.pixel_mouse = matches!(status, 1 | 2);
                    }
                    Input::Mode { mode: 2048, status } => {
                        probe.resize_reports = matches!(status, 1 | 2);
                    }
                    Input::CellSize { width, height } => probe.cell = (width, height),
                    Input::Version(version) => probe.version = Some(version),
                    Input::DeviceAttributes => return Ok(probe),
                    _ => {}
                }
            }
        }
    }

    /// Reads and parses input, waiting up to `timeout` for some to arrive.
    fn read(&mut self, mut timeout: Duration) -> io::Result<()> {
        let mut buf = [0; 16384];
        while self.tty.wait_readable(timeout)? {
            let n = self.tty.file().read(&mut buf)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the terminal went away",
                ));
            }
            self.parser.push(&buf[..n]);
            timeout = Duration::ZERO;
            if n < buf.len() {
                break;
            }
        }
        self.parser.parse(false, &mut self.pending);
        let before = self.pending.len();
        self.pending.retain(|i| !matches!(i, Input::StatusOk));
        self.in_flight = self.in_flight.saturating_sub(before - self.pending.len());
        Ok(())
    }

    /// Whether another frame may be sent: fewer than [`MAX_IN_FLIGHT`] are
    /// unacknowledged.
    const fn has_room(&self) -> bool {
        self.in_flight < MAX_IN_FLIGHT
    }

    /// Reads and parses input, waiting up to `timeout` for some to arrive.
    fn wait_input(&mut self, mut timeout: Duration) -> io::Result<()> {
        if !self.has_room() {
            let left = (self.sent_at + ACK_TIMEOUT).saturating_duration_since(Instant::now());
            if left.is_zero() {
                // Somehow the acknowledgements got lost: carry on regardless.
                self.in_flight = 0;
                return Ok(());
            }
            timeout = timeout.min(left);
        }
        if self.poll_size {
            timeout = timeout.min(SIZE_POLL);
        }
        self.read(timeout)?;
        if self.parser.has_pending() {
            // Possibly a lone escape key press: give the rest a moment to arrive.
            self.read(ESCAPE_TIMEOUT)?;
            self.parser.parse(true, &mut self.pending);
        }
        if self.poll_size {
            self.pending.push(Input::Resize(self.tty.size()?));
        }
        Ok(())
    }

    /// Waits until another frame may be sent: when the terminal has room for
    /// it and `deadline` has passed. Returns early on ctrl+c, so that closing
    /// stays responsive.
    fn wait_ready(&mut self, deadline: Instant) -> io::Result<()> {
        loop {
            let quit = self
                .pending
                .iter()
                .any(|i| matches!(i, Input::Key(k) if is_quit(k)));
            let now = Instant::now();
            if quit || self.has_room() && now >= deadline {
                return Ok(());
            }
            let timeout = if self.has_room() {
                deadline - now
            } else {
                Duration::MAX
            };
            self.wait_input(timeout)?;
        }
    }

    /// Hands a job to the writer thread, failing with its error if it stopped.
    fn send(&mut self, job: Job) -> io::Result<()> {
        if self.writer.as_ref().is_some_and(|w| !w.is_finished()) {
            self.queue.lock().jobs.push(job);
            self.queue.added.notify_one();
            return Ok(());
        }
        match self.writer.take().map(JoinHandle::join) {
            Some(Ok(Err(e))) => Err(e),
            _ => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the terminal writer stopped",
            )),
        }
    }

    /// Stops the writer, which deletes the image, and restores the terminal.
    /// Then waits briefly for the device attributes reply, which comes after
    /// any other replies still on their way, so that they do not end up in
    /// the shell.
    fn close(mut self) {
        if self.send(Job::Close).is_ok()
            && let Some(writer) = self.writer.take()
        {
            writer.join().ok();
        }
        if self.tty.file().write_all(TEARDOWN).is_err() {
            return;
        }
        let deadline = Instant::now() + QUERY_TIMEOUT;
        while !self
            .pending
            .iter()
            .any(|i| matches!(i, Input::DeviceAttributes))
        {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || self.read(left).is_err() {
                return;
            }
        }
    }
}

/// The writer thread: encodes frames and writes everything to the terminal.
fn writer(mut file: File, queue: &Queue) -> io::Result<()> {
    let mut renderer = Renderer::new();
    let mut out = Vec::new();
    loop {
        let jobs = std::mem::take(
            &mut queue
                .added
                .wait_while(queue.lock(), |q| q.jobs.is_empty())
                .unwrap_or_else(PoisonError::into_inner)
                .jobs,
        );
        for job in jobs {
            out.clear();
            match job {
                Job::Frame {
                    pixels,
                    layout,
                    text,
                } => {
                    out.extend_from_slice(b"\x1b[?2026h");
                    let old = renderer.frame(pixels, layout, &mut out);
                    queue.lock().spare = old;
                    out.extend_from_slice(&text);
                    // Synchronized update end, then a status request whose answer
                    // tells that the terminal has processed the frame.
                    out.extend_from_slice(b"\x1b[?2026l\x1b[5n");
                    file.write_all(&out)?;
                }
                Job::Close => {
                    if let Some(id) = renderer.image_id() {
                        kitty::delete(&mut out, id);
                    }
                    return file.write_all(&out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::kitty_before_0_49;

    #[test]
    fn old_kitty_is_detected() {
        assert_eq!(kitty_before_0_49("kitty(0.45.0)"), Some("0.45.0"));
        assert_eq!(kitty_before_0_49("kitty(0.49.0)"), None);
        assert_eq!(kitty_before_0_49("kitty(0.51.1)"), None);
        assert_eq!(kitty_before_0_49("kitty(1.0.0)"), None);
        assert_eq!(kitty_before_0_49("ghostty 1.4.0"), None);
    }
}
