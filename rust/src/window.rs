//! The window: terminal setup, the frame loop and input dispatch.

use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::input::{Event, Input, Key, KeyEvent, KeyState, MouseEvent, Parser, RawMouse};
use crate::kitty::{self, Layout, Renderer};
use crate::overlay::{Dialog, Overlay, Text};
use crate::sys::{self, Interest, TermSize, Tty, Wake};

/// Frames sent but not yet acknowledged by the terminal before `present` blocks.
/// Two lets the next frame travel while the terminal handles the last one,
/// while bounding queued up frames, and so latency, to one.
const MAX_IN_FLIGHT: usize = 2;
/// Ask the terminal for progress during large frames as well. Split at the
/// next escape sequence so a query never interrupts a graphics chunk or text.
const BURST_BYTES: usize = 64 * 1024;
/// How long to wait for answers to the startup queries.
const QUERY_TIMEOUT: Duration = Duration::from_secs(3);
/// When frame acknowledgements are overdue, check progress with a tagged query.
const ACK_TIMEOUT: Duration = Duration::from_secs(2);
/// Total time allowed for writing the exit sequences and draining their replies.
const CLOSE_TIMEOUT: Duration = Duration::from_millis(500);
/// How often to check the terminal size when it does not report resizes.
const SIZE_POLL: Duration = Duration::from_millis(250);
/// How long to wait for the rest of an escape sequence before taking the
/// escape byte as the escape key.
const ESCAPE_TIMEOUT: Duration = Duration::from_millis(20);

const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
const SYNC_END: &[u8] = b"\x1b[?2026l";

/// Restores terminal modes and leaves the alternate screen.
const TEARDOWN: &[u8] = b"\x1b[?2048l\x1b[?1004l\x1b[?1016l\x1b[?1006l\x1b[?1003l\
\x1b]111\x1b\\\x1b[0m\x1b[2J\x1b[?7h\x1b[?25h\x1b[?1049l";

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
        // Made before the terminal is set up, which only a window restores.
        let wake = Arc::new(Wake::new()?);
        let (output, size) = if let Some(path) = std::env::var_os("KITBUF_SNAPSHOT") {
            let env = |name| std::env::var(name).ok();
            let (w, h) = env("KITBUF_SNAPSHOT_SIZE")
                .and_then(|s| {
                    let (w, h) = s.split_once('x')?;
                    Some((w.parse().ok()?, h.parse().ok()?))
                })
                .filter(|&(w, h)| w > 0 && h > 0)
                .unwrap_or((1600u16, 900u16));
            let frames_left = env("KITBUF_SNAPSHOT_FRAMES")
                .and_then(|s| s.parse().ok())
                .unwrap_or(60);
            let output = Output::Snapshot {
                path: path.into(),
                frames_left,
            };
            let size = TermSize {
                cols: (w / 10).max(1),
                rows: (h / 20).max(1),
                width_px: w,
                height_px: h,
            };
            (output, size)
        } else {
            let (term, size) = Term::open(self.background)?;
            (Output::Terminal(Box::new(term)), size)
        };
        let (width, height) = size.canvas_size(self.scale);
        let now = Instant::now();
        Ok(Window {
            output,
            wake,
            open: true,
            scale: self.scale,
            size,
            width,
            height,
            pixels: vec![0; width * height],
            dialog: None,
            events: VecDeque::new(),
            keys: Vec::new(),
            mouse: None,
            continuous: self.continuous,
            redraw: true,
            frame_interval: Duration::from_secs(1)
                .checked_div(self.max_fps)
                .unwrap_or_default(),
            next_frame: now,
            fps: Fps {
                show: self.show_fps,
                frames: 0,
                since: now,
                value: 0.0,
            },
        })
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
    output: Output,
    /// Ends waits for input when a [`Waker`] wakes the window.
    wake: Arc<Wake>,
    /// False once closed by ctrl+c or a failing terminal.
    open: bool,
    scale: u32,
    size: TermSize,
    width: usize,
    height: usize,
    pixels: Vec<u32>,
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
}

/// Wakes a [`Window`] from another thread or from a signal handler.
///
/// [`Window::waker`] makes one, and its clones wake the same window. To pass
/// data to the window's thread, send it over a channel of your own before
/// the [`wake`](Self::wake), and drain the channel on [`Event::Wake`].
#[derive(Debug, Clone)]
pub struct Waker(Arc<Wake>);

impl Waker {
    /// Makes [`next_event`](Window::next_event) return [`Event::Wake`] as
    /// soon as it would return input: neither the frame rate limit nor a
    /// slow terminal holds it back. Several wakes before the window sees them
    /// arrive as one. Once the window is dropped, this does nothing.
    ///
    /// It is async-signal-safe, so a signal handler may call it, for example
    /// one registered with `signal_hook::low_level::register`. Unlike a flag
    /// the program checks between events, a wake that comes just before the
    /// window starts to wait still ends that wait.
    pub fn wake(&self) {
        self.0.wake();
    }
}

/// The live terminal connection.
#[derive(Debug)]
struct Term {
    tty: Tty,
    overlay: Overlay,
    last_layout: Option<Layout>,
    parser: Parser,
    pending: VecDeque<Input>,
    pixel_mouse: bool,
    key_releases: bool,
    next_size_poll: Option<Instant>,
    /// Frames sent but not yet acknowledged by the terminal.
    in_flight: usize,
    /// Tag for recovery queries issued after the most recently submitted frame.
    frame_id: u32,
    probe_at: Instant,
    queue: Arc<Mutex<Queue>>,
    writer: Option<JoinHandle<io::Result<()>>>,
}

/// Hands jobs to the writer thread, and pixel buffers back for reuse.
#[derive(Debug, Default)]
struct Queue {
    jobs: VecDeque<Job>,
    closed: bool,
    /// Mode query the writer is waiting for between bursts of a large frame.
    waiting_for_mode: Option<u32>,
    /// A pixel buffer the writer is done with, or an empty one.
    spare: Vec<u32>,
}

fn lock_queue(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug)]
enum Job {
    Frame {
        pixels: Vec<u32>,
        layout: Layout,
        text: Vec<u8>,
    },
    Probe(u32),
}

#[derive(Debug)]
enum Output {
    Terminal(Box<Term>),
    /// Save the canvas to a PNG after the requested number of frames.
    Snapshot {
        path: PathBuf,
        frames_left: u32,
    },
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
    ///
    /// Signals do not end the wait. See [`try_next_event`](Self::try_next_event).
    pub fn next_event(&mut self) -> Option<Event> {
        retry(|| self.try_next_event()).ok().flatten()
    }

    /// Like [`next_event`](Self::next_event), but a signal ends the wait
    /// with [`io::ErrorKind::Interrupted`]. Call it again to resume waiting.
    ///
    /// Use it to respond to signals, for example by checking a flag set by a
    /// signal handler, such as one from `signal-hook`, before waiting again.
    /// Or let the handler call [`Waker::wake`], and use `next_event`.
    ///
    /// # Errors
    ///
    /// Fails with `Interrupted` after a signal, and with the terminal's
    /// error when it fails, which closes the window.
    pub fn try_next_event(&mut self) -> io::Result<Option<Event>> {
        loop {
            if !self.open {
                return Ok(None);
            }
            if let Some(event) = self.events.pop_front() {
                return Ok(Some(event));
            }
            let timeout = self.redraw_due().map_or(Duration::MAX, |due| {
                due.saturating_duration_since(Instant::now())
            });
            self.wait_input(timeout)?;
            if self.events.is_empty()
                && self.open
                && self.redraw_due().is_some_and(|due| due <= Instant::now())
            {
                self.redraw = false;
                return Ok(Some(Event::Redraw));
            }
        }
    }

    /// Asks for an [`Event::Redraw`], for when not drawing
    /// [continuously](Self::set_continuous).
    pub const fn request_redraw(&mut self) {
        self.redraw = true;
    }

    /// A [`Waker`], with which other threads and signal handlers make
    /// [`next_event`](Self::next_event) return [`Event::Wake`].
    #[must_use]
    pub fn waker(&self) -> Waker {
        Waker(Arc::clone(&self.wake))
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
        if let Output::Terminal(term) = &mut self.output {
            term.overlay.put(col, row, &text.into());
        }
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
    /// for the terminal to catch up with earlier frames. If input or a wake
    /// interrupts that wait, the frame is skipped and a fresh redraw is
    /// requested.
    /// Signals do not end the wait. See [`try_present`](Self::try_present).
    ///
    /// # Errors
    ///
    /// Fails if the terminal can no longer be written to.
    pub fn present(&mut self) -> io::Result<()> {
        retry(|| self.try_present())
    }

    /// Like [`present`](Self::present), but a signal ends the wait with
    /// [`io::ErrorKind::Interrupted`]. The frame is kept: call it again to
    /// resume waiting and then show it.
    ///
    /// # Errors
    ///
    /// Fails with `Interrupted` after a signal, and if the terminal can no
    /// longer be written to.
    pub fn try_present(&mut self) -> io::Result<()> {
        if !self.open {
            return Ok(());
        }
        while let Output::Terminal(term) = &self.output {
            let now = Instant::now();
            let timeout = if term.has_room() {
                if now >= self.next_frame {
                    break;
                }
                self.next_frame - now
            } else {
                Duration::MAX
            };
            if self.events.is_empty() {
                self.wait_input(timeout)?;
            }
            if !self.open || !self.events.is_empty() {
                if let Output::Terminal(term) = &mut self.output {
                    term.overlay.discard();
                }
                self.redraw = true;
                return Ok(());
            }
        }
        match &mut self.output {
            Output::Terminal(term) => {
                let layout = Layout {
                    width: self.width,
                    height: self.height,
                    cols: self.size.cols,
                    rows: self.size.rows,
                };
                term.present(&self.pixels, layout, &mut self.fps, self.dialog.as_ref())
                    .inspect_err(|_| self.open = false)?;
            }
            Output::Snapshot { path, frames_left } => {
                *frames_left = frames_left.saturating_sub(1);
                if *frames_left == 0 {
                    self.open = false;
                    std::fs::write(path, kitty::snapshot(&self.pixels, self.width, self.height))?;
                }
            }
        }
        self.next_frame = (self.next_frame + self.frame_interval).max(Instant::now());
        Ok(())
    }

    /// When the next frame is due, if one is wanted and the terminal has room for it.
    fn redraw_due(&self) -> Option<Instant> {
        let ready = match &self.output {
            Output::Terminal(term) => {
                (self.continuous || self.redraw) && term.has_room() && term.pending.is_empty()
            }
            Output::Snapshot { .. } => true,
        };
        ready.then_some(self.next_frame)
    }

    /// Reads and handles input, waiting up to `timeout` for some to arrive
    /// or for a wake.
    fn wait_input(&mut self, timeout: Duration) -> io::Result<()> {
        let woken = match &mut self.output {
            Output::Terminal(term) if term.pending.is_empty() => {
                term.wait_input(timeout, &self.wake).inspect_err(|e| {
                    if e.kind() != io::ErrorKind::Interrupted {
                        self.open = false;
                    }
                })?
            }
            Output::Terminal(_) => false,
            // Snapshots always want a frame, so the timeout is finite.
            Output::Snapshot { .. } => self.wake.wait(timeout)?,
        };
        if woken {
            self.events.push_back(Event::Wake);
        }
        // Dispatch one input at a time so the application can respond to it
        // (for example, open a dialog) before the next input in the same read.
        if let Output::Terminal(term) = &mut self.output
            && let Some(input) = term.pending.pop_front()
        {
            let (key_releases, pixel_mouse) = (term.key_releases, term.pixel_mouse);
            self.handle(input, key_releases, pixel_mouse);
        }
        Ok(())
    }

    fn handle(&mut self, input: Input, key_releases: bool, pixel_mouse: bool) {
        let event = match input {
            Input::Key(key) => {
                if key.state == KeyState::Release {
                    self.keys.retain(|&k| k != key.key);
                } else if key_releases && !self.keys.contains(&key.key) {
                    self.keys.push(key.key);
                }
                if is_quit(&key) {
                    self.open = false;
                    return;
                }
                Event::Key(key)
            }
            Input::Mouse(raw) => {
                let event = self.map_mouse(raw, pixel_mouse);
                self.mouse = Some((event.x, event.y));
                Event::Mouse(event)
            }
            Input::Focus(focused) => {
                if !focused {
                    // Releases are not reported while unfocused.
                    self.keys.clear();
                }
                Event::Focus(focused)
            }
            Input::Resize(size) => return self.resize(size),
            _ => return,
        };
        let choice = match (&mut self.dialog, &event) {
            (Some(dialog), Event::Key(key)) => dialog.key(key),
            (Some(dialog), Event::Mouse(mouse)) => {
                dialog.mouse(mouse, self.size.cols, self.size.rows)
            }
            _ => {
                self.events.push_back(event);
                return;
            }
        };
        self.redraw = true;
        if let Some(ok) = choice {
            self.dialog = None;
            self.events.push_back(Event::Dialog { ok });
        }
    }

    fn map_mouse(&self, raw: RawMouse, pixel_mouse: bool) -> MouseEvent {
        let axis = |raw: i32, cells: u16, cell_size: u16, canvas: usize| {
            let cell = f32::from(cell_size);
            let px = if pixel_mouse {
                raw as f32
            } else {
                ((raw.max(1) - 1) as f32 + 0.5) * cell
            };
            let pos = px * canvas as f32 / (f32::from(cells) * cell);
            (pos, ((px / cell) as i32).clamp(0, i32::from(cells) - 1))
        };
        let (w, h) = self.size.cell_size();
        let (x, col) = axis(raw.x, self.size.cols, w, self.width);
        let (y, row) = axis(raw.y, self.size.rows, h, self.height);
        MouseEvent {
            kind: raw.kind,
            x,
            y,
            col,
            row,
            mods: raw.mods,
        }
    }

    fn resize(&mut self, size: TermSize) {
        let Some(size) = size.grid(self.size.cell_size()) else {
            return;
        };
        if size == self.size {
            return;
        }
        if let Output::Terminal(term) = &mut self.output
            && (size.cols, size.rows) != (self.size.cols, self.size.rows)
        {
            term.overlay.reset(size.cols, size.rows);
        }
        self.size = size;
        self.update_canvas();
        // The image is placed anew, which clears the screen.
        self.redraw = true;
    }

    fn update_canvas(&mut self) {
        let (width, height) = self.size.canvas_size(self.scale);
        if (width, height) != (self.width, self.height) {
            self.width = width;
            self.height = height;
            self.pixels = vec![0; width * height];
            self.events.push_back(Event::Resize { width, height });
            self.redraw = true;
        }
    }
}

/// Calls `f` again for as long as a signal interrupts it.
fn retry<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    loop {
        match f() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

/// Whether a key event is ctrl+c, which closes the window.
fn is_quit(key: &KeyEvent) -> bool {
    key.state != KeyState::Release && key.mods.ctrl && key.key == Key::Char('c')
}

impl Drop for Window {
    fn drop(&mut self) {
        if let Output::Terminal(term) = &mut self.output {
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
    let version = reply.strip_circumfix("kitty(", ')')?;
    let minor: u32 = version
        .strip_prefix("0.")?
        .split('.')
        .next()?
        .parse()
        .ok()?;
    (minor < 49).then_some(version)
}

/// What the terminal said about itself at startup.
#[derive(Debug, Default)]
struct Probe {
    /// Successful replies to the image upload and frame edit probes, in order.
    graphics: [bool; 2],
    keyboard: bool,
    pixel_mouse: Option<bool>,
    resize_reports: Option<bool>,
    /// Cell size in pixels, zero if unknown.
    cell: (u16, u16),
    version: Option<String>,
}

impl Term {
    fn open(background: u32) -> io::Result<(Self, TermSize)> {
        let mut term = Self {
            tty: Tty::open()?,
            overlay: Overlay::default(),
            last_layout: None,
            parser: Parser::default(),
            pending: VecDeque::new(),
            pixel_mouse: false,
            key_releases: false,
            next_size_poll: None,
            in_flight: 0,
            frame_id: 0,
            probe_at: Instant::now(),
            queue: Arc::default(),
            writer: None,
        };
        let probe = term.probe()?;
        for (supported, message) in probe.graphics.into_iter().zip([
            "terminal does not support the kitty graphics protocol",
            "terminal does not support kitty graphics animation",
        ]) {
            if !supported {
                return Err(io::Error::new(io::ErrorKind::Unsupported, message));
            }
        }
        if let Some(version) = probe.version.as_deref().and_then(kitty_before_0_49) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("kitty 0.49 or later required (found {version})"),
            ));
        }
        term.pixel_mouse = probe.pixel_mouse.unwrap_or(false);
        term.key_releases = probe.keyboard;
        if !probe.resize_reports.unwrap_or(false) {
            term.next_size_poll = Some(Instant::now() + SIZE_POLL);
        }

        let size = term.tty.size()?.grid(probe.cell).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "terminal did not report its pixel size",
            )
        })?;

        term.overlay.reset(size.cols, size.rows);
        let [_, r, g, b] = background.to_be_bytes();
        // Keyboard flags 1 + 2 + 8 + 16: disambiguate, releases, all keys as escapes, text.
        let keyboard = if probe.keyboard { "\x1b[>27u" } else { "" };
        let pixel_mouse = if term.pixel_mouse { "\x1b[?1016h" } else { "" };
        let setup = format!(
            "\x1b[?1049h\x1b[?25l\x1b[?7l\x1b]11;rgb:{r:02x}/{g:02x}/{b:02x}\x1b\\\x1b[2J\
             \x1b[?1003h\x1b[?1006h{pixel_mouse}\x1b[?1004h\x1b[?2048h{keyboard}"
        );
        let file = term.tty.file().try_clone()?;
        let queue = Arc::clone(&term.queue);
        let pace_uploads = probe.pixel_mouse.is_some() && probe.resize_reports.is_some();
        term.writer = Some(
            thread::Builder::new()
                .name("kitbuf-writer".into())
                .spawn(move || writer(&file, &queue, pace_uploads))?,
        );
        term.tty
            .write_until(setup.as_bytes(), Instant::now() + QUERY_TIMEOUT)
            .inspect_err(|_| term.close())?;
        Ok((term, size))
    }

    /// Queries the terminal's capabilities.
    fn probe(&mut self) -> io::Result<Probe> {
        let mut out = Vec::new();
        kitty::probe(&mut out);
        out.extend_from_slice(b"\x1b[?u\x1b[?1016$p\x1b[?2048$p\x1b[16t\x1b[>0q");
        let mut probe = Probe::default();
        let mut graphics = probe.graphics.iter_mut();
        let mut user_input = VecDeque::new();
        self.query(out, QUERY_TIMEOUT, |input| match input {
            Input::Graphics {
                id: kitty::PROBE_ID,
                ok,
            } => {
                if let Some(reply) = graphics.next() {
                    *reply = ok;
                }
            }
            Input::KeyboardFlags => probe.keyboard = true,
            Input::Mode { mode: 1016, status } => {
                probe.pixel_mouse = Some(matches!(status, 1..=3));
            }
            Input::Mode { mode: 2048, status } => {
                probe.resize_reports = Some(matches!(status, 1..=3));
            }
            Input::CellSize { width, height } => probe.cell = (width, height),
            Input::Version(version) => probe.version = Some(version),
            Input::Key(_) | Input::Mouse(_) | Input::Focus(_) => user_input.push_back(input),
            _ => {}
        })?;
        user_input.append(&mut self.pending);
        self.pending = user_input;
        Ok(probe)
    }

    /// Appends a device attributes request and consumes replies through its
    /// answer. The write and reads share one deadline.
    fn query(
        &mut self,
        mut commands: Vec<u8>,
        timeout: Duration,
        mut reply: impl FnMut(Input),
    ) -> io::Result<()> {
        commands.extend_from_slice(b"\x1b[c");
        let deadline = Instant::now() + timeout;
        self.tty.write_until(&commands, deadline)?;
        loop {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the terminal did not answer queries",
                ));
            }
            self.read_until(deadline)?;
            while let Some(input) = self.pending.pop_front() {
                if matches!(input, Input::DeviceAttributes) {
                    return Ok(());
                }
                reply(input);
            }
        }
    }

    /// Reads and parses input, waiting up to `timeout` for some to arrive
    /// or, if given, for `wake`, and tells whether it was woken. A signal
    /// interrupts the wait with [`io::ErrorKind::Interrupted`].
    fn read(&mut self, timeout: Duration, wake: Option<&Wake>) -> io::Result<bool> {
        let mut buf = [0; 16384];
        let (n, woken) = self.tty.read(&mut buf, timeout, wake)?;
        if n > 0 {
            self.parser.push(&buf[..n], &mut self.pending);
        }
        Ok(woken)
    }

    /// Reads and parses input, waiting until `deadline` for some to arrive,
    /// also across signals.
    fn read_until(&mut self, deadline: Instant) -> io::Result<()> {
        retry(|| self.read(deadline.saturating_duration_since(Instant::now()), None))?;
        Ok(())
    }

    /// Whether another frame may be sent: fewer than [`MAX_IN_FLIGHT`] are
    /// unacknowledged.
    const fn has_room(&self) -> bool {
        self.in_flight < MAX_IN_FLIGHT
    }

    /// Reads and parses input, waiting up to `timeout` for some to arrive or
    /// for `wake`, and tells whether it was woken. A signal interrupts the
    /// wait with [`io::ErrorKind::Interrupted`] before any input is read, so
    /// calling again resumes it.
    fn wait_input(&mut self, mut timeout: Duration, wake: &Wake) -> io::Result<bool> {
        if !self.has_room() {
            let now = Instant::now();
            if now >= self.probe_at {
                // A slow frame may still be in the writer. Never queue more
                // frames on timeout, or stack probes behind a blocked write.
                self.send(Job::Probe(self.frame_id))?;
                self.probe_at = now + ACK_TIMEOUT;
            }
            timeout = timeout.min(self.probe_at - now);
        }
        if let Some(next) = self.next_size_poll {
            timeout = timeout.min(next.saturating_duration_since(Instant::now()));
        }
        let woken = self.read(timeout, Some(wake))?;
        if !self.key_releases && self.parser.lone_escape() {
            // In legacy mode a lone ESC may be a key. With the kitty keyboard
            // protocol even the Escape key has an unambiguous CSI encoding.
            self.read_until(Instant::now() + ESCAPE_TIMEOUT)?;
            self.parser.flush_escape(&mut self.pending);
        }
        self.pending.retain(|input| {
            match input {
                Input::StatusOk => self.in_flight = self.in_flight.saturating_sub(1),
                Input::Mode { mode, .. } => {
                    let mut queue = lock_queue(&self.queue);
                    if queue.waiting_for_mode == Some(*mode) {
                        queue.waiting_for_mode = None;
                        drop(queue);
                        if let Some(writer) = &self.writer {
                            writer.thread().unpark();
                        }
                    }
                }
                Input::Graphics { id, .. } if *id == self.frame_id => self.in_flight = 0,
                _ => return true,
            }
            false
        });
        if let Some(next) = &mut self.next_size_poll
            && Instant::now() >= *next
        {
            self.pending.push_back(Input::Resize(self.tty.size()?));
            *next = Instant::now() + SIZE_POLL;
        }
        Ok(woken)
    }

    fn present(
        &mut self,
        canvas: &[u32],
        layout: Layout,
        fps: &mut Fps,
        dialog: Option<&Dialog>,
    ) -> io::Result<()> {
        fps.tick();
        if fps.show {
            let label = format!("{} fps", fps.value.round() as u32);
            let col = i32::from(layout.cols) - label.len() as i32;
            self.overlay
                .put(col, i32::from(layout.rows) - 1, &Text::new(label).dim());
        }
        if let Some(dialog) = dialog {
            dialog.draw(&mut self.overlay);
        }
        if self.last_layout.replace(layout) != Some(layout) {
            // A new image clears the screen, text included.
            self.overlay.forget_screen();
        }
        let text = self.overlay.flush();
        let mut pixels = std::mem::take(&mut lock_queue(&self.queue).spare);
        canvas.clone_into(&mut pixels);
        self.send(Job::Frame {
            pixels,
            layout,
            text,
        })?;
        self.in_flight += 1;
        self.frame_id = self.frame_id.wrapping_add(1).max(1);
        self.probe_at = Instant::now() + ACK_TIMEOUT;
        Ok(())
    }

    /// Hands a job to the writer thread, failing with its error if it stopped.
    fn send(&mut self, job: Job) -> io::Result<()> {
        if let Some(writer) = &self.writer
            && !writer.is_finished()
        {
            let mut queue = lock_queue(&self.queue);
            if matches!(job, Job::Probe(_)) && !queue.jobs.is_empty() {
                return Ok(());
            }
            queue.jobs.push_back(job);
            drop(queue);
            writer.thread().unpark();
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

    /// Takes over the tty from the writer, even in the middle of a frame.
    fn close(&mut self) {
        {
            let mut queue = lock_queue(&self.queue);
            queue.closed = true;
            queue.jobs.clear();
        }
        if let Some(writer) = &self.writer {
            writer.thread().unpark();
        }
        // ST and SYNC_END are harmless between frames, and also finish a
        // partial command and synchronized update after a short write.
        let mut out = b"\x1b\\".to_vec();
        out.extend_from_slice(SYNC_END);
        // A delete command also cancels a chunked upload.
        kitty::delete_canvas(&mut out);
        if self.key_releases {
            out.extend_from_slice(b"\x1b[<u");
        }
        out.extend_from_slice(TEARDOWN);
        self.query(out, CLOSE_TIMEOUT, |_| {}).ok();
    }
}

/// The writer thread: encodes frames and writes everything to the terminal.
fn writer(file: &File, queue: &Mutex<Queue>, pace_uploads: bool) -> io::Result<()> {
    sys::block_signals();
    let mut checkpoints: [(u32, &[u8]); 2] = [(1016, b"\x1b[?1016$p"), (2048, b"\x1b[?2048$p")];
    let mut renderer = Renderer::new();
    let mut out = Vec::new();
    loop {
        let job = {
            let mut queue = lock_queue(queue);
            if queue.closed {
                return Ok(());
            }
            queue.jobs.pop_front()
        };
        let Some(job) = job else {
            // An unpark before this call leaves a token, so a new job cannot be missed.
            thread::park();
            continue;
        };
        out.clear();
        match job {
            Job::Frame {
                pixels,
                layout,
                text,
            } => {
                out.extend_from_slice(SYNC_BEGIN);
                let old = renderer.frame(pixels, layout, &mut out);
                lock_queue(queue).spare = old;
                if out.len() == SYNC_BEGIN.len() && text.is_empty() {
                    out.clear();
                } else {
                    out.extend_from_slice(&text);
                    out.extend_from_slice(SYNC_END);
                }
                out.extend_from_slice(b"\x1b[5n");
            }
            Job::Probe(id) => kitty::query(&mut out, id),
        }
        let mut bytes = out.as_slice();
        while pace_uploads
            && let Some(boundary) = bytes
                .get(BURST_BYTES..)
                .and_then(|tail| tail.windows(2).position(|w| w[0] == 0x1b && w[1] != b'\\'))
        {
            let (burst, rest) = bytes.split_at(BURST_BYTES + boundary);
            write_bytes(file, queue, burst)?;
            bytes = rest;

            // One burst can travel while the previous query makes its round trip.
            // Alternate modes so a delayed retry cannot release a later burst.
            while lock_queue(queue).waiting_for_mode.is_some() {
                thread::park_timeout(ACK_TIMEOUT);
                if lock_queue(queue).waiting_for_mode.is_some() {
                    write_bytes(file, queue, checkpoints[1].1)?;
                }
            }
            let (mode, query) = checkpoints[0];
            checkpoints.swap(0, 1);
            lock_queue(queue).waiting_for_mode = Some(mode);
            write_bytes(file, queue, query)?;
        }
        write_bytes(file, queue, bytes)?;
    }
}

fn write_bytes(file: &File, queue: &Mutex<Queue>, mut bytes: &[u8]) -> io::Result<()> {
    while !bytes.is_empty() {
        // Close can take ownership between any two nonblocking writes.
        let state = lock_queue(queue);
        if state.closed {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if sys::write_some(file, &mut bytes)? {
            continue;
        }
        drop(state);
        sys::wait(file, Interest::Write, Duration::from_millis(250))?;
    }
    Ok(())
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
