//! The window: terminal setup, the frame loop and input dispatch.

use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::input::{Event, Input, Key, KeyEvent, KeyState, Mods, MouseEvent, Parser, RawMouse};
use crate::kitty::{self, Layout, Renderer};
use crate::overlay::{Dialog, Overlay, Text};
use crate::sys::{self, TermSize, Tty, Wake};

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

const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";
const SYNC_END: &[u8] = b"\x1b[?2026l";

/// Pops the keyboard flags, restores terminal modes and leaves the alternate screen.
const TEARDOWN: &[u8] = b"\x1b[<u\x1b[?2048l\x1b[?2004l\x1b[?1004l\x1b[?1016l\x1b[?1006l\
\x1b[?1003l\x1b]111\x1b\\\x1b[0m\x1b[2J\x1b[?7h\x1b[?25h\x1b[?1049l";

/// Options for [`Window::open`].
///
/// Set the fields that differ from the defaults:
///
/// ```no_run
/// use kitbuf::{Window, WindowOptions};
///
/// let window = Window::open(WindowOptions {
///     scale: 3,
///     show_fps: true,
///     ..Default::default()
/// })?;
/// # Ok::<(), std::io::Error>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowOptions {
    /// Size of a canvas pixel in terminal pixels, 2 by default. Higher is
    /// faster and blockier. 0 counts as 1.
    pub scale: u32,
    /// Upper limit on frames per second, 60 by default, or 0 for no limit.
    pub max_fps: u32,
    /// Shows a frame rate counter in the lower right corner. Off by default.
    pub show_fps: bool,
    /// Color, as `0x00RRGGBB`, of the terminal background around the
    /// canvas. Black by default.
    pub background: u32,
}

impl Default for WindowOptions {
    fn default() -> Self {
        Self {
            scale: 2,
            max_fps: 60,
            show_fps: false,
            background: 0,
        }
    }
}

/// A full-screen pixel canvas in the terminal.
///
/// Loop over [`next_event`](Self::next_event). On [`Event::Redraw`], draw
/// into [`pixels`](Self::pixels), overlay [`text`](Self::text) if you like,
/// and call [`present`](Self::present) to show the frame. To animate, call
/// [`request_redraw`](Self::request_redraw) on each redraw. Dropping the
/// window restores the terminal.
#[derive(Debug)]
pub struct Window {
    term: Term,
    /// Ends waits for input when a [`Waker`] wakes the window.
    wake: Arc<Wake>,
    /// False once closed by ctrl+c or a failing terminal.
    open: bool,
    scale: u32,
    size: TermSize,
    width: usize,
    height: usize,
    pixels: Vec<u32>,
    /// Text for the next frame, and what is on screen.
    overlay: Overlay,
    /// The layout on the screen, or none if the image has to be placed anew.
    layout: Option<Layout>,
    dialog: Option<Dialog>,
    /// Events for [`Window::next_event`] to return.
    events: VecDeque<Event>,
    /// Keys held down with their numbers, in a list as there are only ever a few.
    keys: Vec<(Key, u32)>,
    /// Whether the terminal has taken the keyboard flags. Keys typed before
    /// come in the legacy encoding, which reports no releases.
    kitty_keys: bool,
    mouse: Option<(f32, f32)>,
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
    parser: Parser,
    pending: VecDeque<Input>,
    pixel_mouse: bool,
    next_size_poll: Option<Instant>,
    /// Whether the terminal confirmed that it can copy through a second frame
    /// of the canvas.
    copies: bool,
    /// Frames sent but not yet acknowledged by the terminal.
    in_flight: usize,
    /// Tag for recovery queries issued after the most recently submitted frame,
    /// never the id of the canvas.
    frame_id: u32,
    /// The frame that placed the canvas.
    placed: u32,
    probe_at: Instant,
    queue: Arc<Mutex<Queue>>,
    writer: Option<JoinHandle<io::Result<()>>>,
}

/// Hands jobs to the writer thread, and pixel buffers back for reuse.
#[derive(Debug, Default)]
struct Queue {
    jobs: VecDeque<Job>,
    closed: bool,
    /// Modes the writer asked for after bursts of a large frame, until the
    /// terminal answers.
    unanswered: Vec<u32>,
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
struct Fps {
    show: bool,
    frames: u32,
    since: Instant,
    value: f32,
}

impl Window {
    /// Opens a window: switches to the alternate screen and starts reading
    /// input. Pass `Default::default()` for the default [`WindowOptions`].
    ///
    /// # Errors
    ///
    /// Fails with [`io::ErrorKind::Unsupported`] if the terminal lacks
    /// something kitbuf needs: the kitty graphics protocol with animation,
    /// the kitty keyboard protocol (Ghostty 1.4+ and kitty 0.49+ have both),
    /// or reporting its size in pixels. Check for that kind to fall back to
    /// output without kitbuf. Other errors mean that there is no terminal, or
    /// that it failed or did not answer.
    pub fn open(options: WindowOptions) -> io::Result<Self> {
        let scale = options.scale.max(1);
        // Made before the terminal is set up, which only a window restores.
        let wake = Arc::new(Wake::new()?);
        let (term, size) = Term::open(options.background)?;
        let (width, height) = size.canvas_size(scale);
        let mut overlay = Overlay::default();
        overlay.reset(size.cols, size.rows);
        let now = Instant::now();
        Ok(Self {
            term,
            wake,
            open: true,
            scale,
            size,
            width,
            height,
            pixels: vec![0; width * height],
            overlay,
            layout: None,
            dialog: None,
            events: VecDeque::new(),
            keys: Vec::new(),
            kitty_keys: false,
            mouse: None,
            redraw: true,
            frame_interval: Duration::from_secs(1)
                .checked_div(options.max_fps)
                .unwrap_or_default(),
            next_frame: now,
            fps: Fps {
                show: options.show_fps,
                frames: 0,
                since: now,
                value: 0.0,
            },
        })
    }

    /// Waits for the next event, or returns `None` once ctrl+c has closed the
    /// window.
    ///
    /// Input comes first. [`Event::Redraw`] follows when no input is waiting,
    /// a frame was asked for (see [`request_redraw`](Self::request_redraw)),
    /// the frame rate limit allows it and the terminal has caught up with
    /// earlier frames. So frames are drawn from the freshest input, and over
    /// a slow link the frame rate drops instead of latency building up.
    ///
    /// Signals do not end the wait. To respond to one, let its handler call
    /// [`Waker::wake`].
    ///
    /// # Errors
    ///
    /// Fails if the terminal fails, which closes the window: later calls
    /// return `None`.
    pub fn next_event(&mut self) -> io::Result<Option<Event>> {
        retry(|| self.try_next_event())
    }

    /// Like [`next_event`](Self::next_event), but a signal ends the wait
    /// with [`io::ErrorKind::Interrupted`], after which a call resumes it.
    /// For bindings, such as Python's, that run signal handlers of their
    /// own between waits.
    ///
    /// # Errors
    ///
    /// Fails with `Interrupted` after a signal, and with the terminal's
    /// error when it fails, which closes the window.
    #[doc(hidden)]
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

    /// Asks for an [`Event::Redraw`]. Call it on each redraw to animate, or
    /// after input that changes the picture. Without it, the window does no
    /// work while it waits for input.
    pub const fn request_redraw(&mut self) {
        self.redraw = true;
    }

    /// A [`Waker`], with which other threads and signal handlers make
    /// [`next_event`](Self::next_event) return [`Event::Wake`].
    #[must_use]
    pub fn waker(&self) -> Waker {
        Waker(Arc::clone(&self.wake))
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
        let (width, height) = self.size();
        self.scale = scale.max(1);
        self.update_canvas();
        // The pointer stays where it is on screen.
        if let Some((x, y)) = &mut self.mouse {
            *x *= self.width as f32 / width as f32;
            *y *= self.height as f32 / height as f32;
        }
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
        self.keys.iter().any(|&(held, _)| held == key)
    }

    /// The last known mouse position on the canvas, in canvas pixels.
    #[must_use]
    pub const fn mouse_position(&self) -> Option<(f32, f32)> {
        self.mouse
    }

    /// Draws text over the canvas in the next frame, starting at a zero based
    /// cell. Text is clipped to the screen, and each char takes up one cell.
    ///
    /// Like the pixels, text is drawn per frame: call this before every
    /// [`present`](Self::present) that should show it.
    pub fn text<'a>(&mut self, col: i32, row: i32, text: impl Into<Text<'a>>) {
        self.overlay.put(col, row, text.into());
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
    /// requested. Signals do not end the wait.
    ///
    /// # Errors
    ///
    /// Fails if the terminal can no longer be written to.
    pub fn present(&mut self) -> io::Result<()> {
        retry(|| self.try_present(true))
    }

    /// Like [`present`](Self::present), but a signal ends the wait with
    /// [`io::ErrorKind::Interrupted`]. The frame is kept: call it again to
    /// resume waiting and then show it. For bindings, like
    /// [`try_next_event`](Self::try_next_event).
    ///
    /// Without `keep`, a frame shown leaves older pixels on the canvas. This
    /// saves a copy for bindings that replace them all before each frame.
    ///
    /// # Errors
    ///
    /// Fails with `Interrupted` after a signal, and if the terminal can no
    /// longer be written to.
    #[doc(hidden)]
    pub fn try_present(&mut self, keep: bool) -> io::Result<()> {
        if !self.open {
            return Ok(());
        }
        loop {
            let now = Instant::now();
            let timeout = if self.term.has_room() {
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
                self.overlay.discard();
                self.redraw = true;
                return Ok(());
            }
        }
        self.fps.tick();
        if self.fps.show {
            let label = format!("{} fps", self.fps.value.round() as u32);
            let col = i32::from(self.size.cols) - label.len() as i32;
            let row = i32::from(self.size.rows) - 1;
            self.overlay.put(col, row, Text::new(&label).dim());
        }
        if let Some(dialog) = &self.dialog {
            dialog.draw(&mut self.overlay);
        }
        let mut layout = Layout {
            width: self.width,
            height: self.height,
            cols: self.size.cols,
            rows: self.size.rows,
            place: false,
            copies: false,
        };
        if self.layout.replace(layout) != Some(layout) {
            // A new image clears the screen, text included.
            layout.place = true;
            self.overlay.forget_screen();
        }
        layout.copies = self.term.copies;
        let text = self.overlay.flush();
        let mut pixels = std::mem::take(&mut lock_queue(&self.term.queue).spare);
        if keep {
            self.pixels.clone_into(&mut pixels);
        } else {
            // Swap the canvas for a buffer that the writer is done with.
            if pixels.len() != self.pixels.len() {
                pixels = vec![0; self.pixels.len()];
            }
            std::mem::swap(&mut self.pixels, &mut pixels);
        }
        self.term
            .present(pixels, layout, text)
            .inspect_err(|_| self.open = false)?;
        self.next_frame = (self.next_frame + self.frame_interval).max(Instant::now());
        Ok(())
    }

    /// When the next frame is due, if one is wanted and the terminal has room for it.
    fn redraw_due(&self) -> Option<Instant> {
        let ready = self.redraw && self.term.has_room() && self.term.pending.is_empty();
        ready.then_some(self.next_frame)
    }

    /// Reads and handles input, waiting up to `timeout` for some to arrive
    /// or for a wake.
    fn wait_input(&mut self, timeout: Duration) -> io::Result<()> {
        let woken = self.term.pending.is_empty()
            && self.term.wait_input(timeout, &self.wake).inspect_err(|e| {
                if e.kind() != io::ErrorKind::Interrupted {
                    self.open = false;
                }
            })?;
        // Dispatch one wake or input at a time so the application can respond
        // to it (for example, open a dialog) before the input read with it.
        if woken {
            self.events.push_back(Event::Wake);
        } else if let Some(input) = self.term.pending.pop_front() {
            self.handle(input);
        }
        Ok(())
    }

    fn handle(&mut self, input: Input) {
        let event = match input {
            Input::Key(..) | Input::Text(_) if !self.kitty_keys => return,
            Input::Key(mut key, number) => {
                let pressed = (key.key, number);
                if key.state == KeyState::Release {
                    self.keys.retain(|&k| k != pressed);
                } else if key.mods.ctrl && key.key == Key::Char('c') {
                    // Ctrl+c closes the window.
                    self.open = false;
                    return;
                } else if self.keys.contains(&pressed) {
                    // Ghostty on Linux reports repeats as presses.
                    key.state = KeyState::Repeat;
                } else {
                    self.keys.push(pressed);
                }
                Event::Key(key)
            }
            Input::Text(c) => {
                // As if typed with a key, but never held, as no release follows.
                let lower = c.to_lowercase().next().unwrap_or(c);
                Event::Key(KeyEvent {
                    key: Key::Char(lower),
                    mods: Mods {
                        shift: lower != c,
                        ..Mods::default()
                    },
                    state: KeyState::Press,
                    text: Some(c.into()),
                })
            }
            Input::Mouse(raw) => {
                let event = self.map_mouse(raw);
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
            Input::KeyboardFlags => {
                self.kitty_keys = true;
                return;
            }
            _ => return,
        };
        let focus = |dialog: &Option<Dialog>| dialog.as_ref().map(|dialog| dialog.ok_focused);
        let before = focus(&self.dialog);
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
        if let Some(ok) = choice {
            self.dialog = None;
            self.events.push_back(Event::Dialog { ok });
        }
        // Most input, such as mouse moves, leaves the dialog as it is.
        self.redraw |= focus(&self.dialog) != before;
    }

    fn map_mouse(&self, raw: RawMouse) -> MouseEvent {
        let axis = |raw: i32, cells: u16, cell_size: u16, canvas: usize| {
            let cell = f32::from(cell_size);
            let px = if self.term.pixel_mouse {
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
        if (size.cols, size.rows) != (self.size.cols, self.size.rows) {
            self.overlay.reset(size.cols, size.rows);
        }
        self.size = size;
        self.update_canvas();
        // Resizing can move what is on the screen, and resizing back leaves it so.
        self.layout = None;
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

impl Drop for Window {
    fn drop(&mut self) {
        self.term.close();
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
            parser: Parser::default(),
            pending: VecDeque::new(),
            pixel_mouse: false,
            next_size_poll: None,
            copies: false,
            in_flight: 0,
            frame_id: 0,
            placed: 0,
            probe_at: Instant::now(),
            queue: Arc::default(),
            writer: None,
        };
        let file = term.tty.file().try_clone()?;
        let (probe, size) = term.probe().inspect_err(|_| term.leave_screen())?;
        term.pixel_mouse = probe.pixel_mouse.unwrap_or(false);
        if !probe.resize_reports.unwrap_or(false) {
            term.next_size_poll = Some(Instant::now() + SIZE_POLL);
        }

        let [_, r, g, b] = background.to_be_bytes();
        let pixel_mouse = if term.pixel_mouse { "\x1b[?1016h" } else { "" };
        // Clears after a style reset, as a background color left by the shell
        // would otherwise fill the screen, and hide the canvas. Mode 2004 marks
        // pasted text, to tell it from text typed without a key. Ends by
        // pushing keyboard flags 1 + 2 + 4 + 8 + 16 (disambiguate, releases, US
        // layout keys for ctrl+c, all keys as escapes, and text) and asking for
        // them, as the reply marks where keys start to use them.
        let setup = format!(
            "\x1b[?25l\x1b[?7l\x1b]11;rgb:{r:02x}/{g:02x}/{b:02x}\x1b\\\x1b[0m\x1b[2J\
             \x1b[?1003h\x1b[?1006h{pixel_mouse}\x1b[?1004h\x1b[?2004h\x1b[?2048h\x1b[>31u\x1b[?u"
        );
        let queue = Arc::clone(&term.queue);
        let pace_uploads = probe.pixel_mouse.is_some() && probe.resize_reports.is_some();
        let writer = thread::Builder::new()
            .name("kitbuf-writer".into())
            .spawn(move || writer(&file, &queue, pace_uploads))
            .inspect_err(|_| term.leave_screen())?;
        term.writer = Some(writer);
        term.tty
            .write_until(setup.as_bytes(), Instant::now() + QUERY_TIMEOUT)
            .inspect_err(|_| term.close())?;
        Ok((term, size))
    }

    /// Leaves the alternate screen that the probe entered, when opening fails
    /// before the setup.
    fn leave_screen(&self) {
        let deadline = Instant::now() + CLOSE_TIMEOUT;
        self.tty.write_until(b"\x1b[?1049l", deadline).ok();
    }

    /// Enters the alternate screen, which hides what a terminal prints for
    /// queries it does not understand, and checks the terminal's capabilities.
    fn probe(&mut self) -> io::Result<(Probe, TermSize)> {
        let mut out = b"\x1b[?1049h".to_vec();
        kitty::probe(&mut out);
        out.extend_from_slice(b"\x1b[?u\x1b[?1016$p\x1b[?2048$p\x1b[16t\x1b[>0q");
        let mut probe = Probe::default();
        let mut graphics = probe.graphics.iter_mut();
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
            // Keys typed now are in the legacy encoding: see `Window::kitty_keys`.
            _ => {}
        })?;

        let unsupported = |message: &str| io::Error::new(io::ErrorKind::Unsupported, message);
        let [graphics, animation] = probe.graphics;
        if !graphics {
            return Err(unsupported(
                "terminal does not support the kitty graphics protocol",
            ));
        }
        if !animation {
            return Err(unsupported(
                "terminal does not support kitty graphics animation",
            ));
        }
        if let Some(version) = probe.version.as_deref().and_then(kitty_before_0_49) {
            let message = format!("kitty 0.49 or later required (found {version})");
            return Err(unsupported(&message));
        }
        if !probe.keyboard {
            return Err(unsupported(
                "terminal does not support the kitty keyboard protocol",
            ));
        }
        let size = self.tty.size()?.grid(probe.cell);
        let size = size.ok_or_else(|| unsupported("terminal did not report its pixel size"))?;
        Ok((probe, size))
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
            retry(|| self.read(deadline.saturating_duration_since(Instant::now()), None))?;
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
        self.pending.retain(|input| {
            match input {
                Input::StatusOk => self.in_flight = self.in_flight.saturating_sub(1),
                Input::Mode { mode, .. } => {
                    let mut queue = lock_queue(&self.queue);
                    if let Some(i) = queue.unanswered.iter().position(|m| m == mode) {
                        queue.unanswered.drain(..=i);
                        drop(queue);
                        if let Some(writer) = &self.writer {
                            writer.thread().unpark();
                        }
                    }
                }
                Input::Graphics { id, .. } if *id == self.frame_id => self.in_flight = 0,
                Input::Graphics { id, ok } if *id == kitty::CANVAS_ID => {
                    // Before the canvas is acknowledged, this is for an older one.
                    let acknowledged = self.frame_id - self.in_flight as u32;
                    self.copies = *ok && acknowledged >= self.placed;
                }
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

    /// Hands a frame and its text to the writer.
    fn present(&mut self, pixels: Vec<u32>, layout: Layout, text: Vec<u8>) -> io::Result<()> {
        self.send(Job::Frame {
            pixels,
            layout,
            text,
        })?;
        self.in_flight += 1;
        self.frame_id = self.frame_id.wrapping_add(1).max(kitty::CANVAS_ID + 1);
        if layout.place {
            // The new canvas has no second frame yet.
            (self.placed, self.copies) = (self.frame_id, false);
        }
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
        out.extend_from_slice(TEARDOWN);
        self.query(out, CLOSE_TIMEOUT, |_| {}).ok();
    }
}

/// The writer thread: encodes frames and writes everything to the terminal.
fn writer(file: &File, queue: &Mutex<Queue>, pace_uploads: bool) -> io::Result<()> {
    sys::block_signals();
    // Modes to ask for after each burst, in turn. With four of them, the reply
    // to a retry arrives before the same mode is asked for again.
    let mut modes = [1003, 1004, 1016, 2048];
    let ask = |mode: u32| write_bytes(file, queue, format!("\x1b[?{mode}$p").as_bytes());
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
                let (old, several) = renderer.frame(pixels, layout, &mut out);
                lock_queue(queue).spare = old;
                if several || !text.is_empty() {
                    out.extend_from_slice(&text);
                    out.extend_from_slice(SYNC_END);
                } else {
                    // A single edit shows all at once anyway.
                    out.drain(..SYNC_BEGIN.len());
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
            let [mode, next, later, previous] = modes;
            modes = [next, later, previous, mode];
            lock_queue(queue).unanswered.push(mode);
            ask(mode)?;

            // Two bursts can travel at a time: wait until the terminal has
            // reached the end of the one before.
            while lock_queue(queue).unanswered.len() > 1 {
                thread::park_timeout(ACK_TIMEOUT);
                if lock_queue(queue).unanswered.len() > 1 {
                    ask(previous)?;
                }
            }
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
        sys::wait_writable(file, Duration::from_millis(250))?;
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
