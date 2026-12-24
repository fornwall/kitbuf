//! Python bindings for the kitbuf terminal canvas.
mod events;
mod pixels;

use std::io;

use events::{Event, Mods};
use kitbuf_core::{Text, Window as NativeWindow, WindowOptions};
use pyo3::{
    exceptions::{PyOSError, PyRuntimeError, PySystemExit, PyValueError},
    prelude::*,
};

pyo3::create_exception!(
    kitbuf,
    UnsupportedTerminalError,
    PyOSError,
    "The terminal lacks a capability required to open a kitbuf window."
);

/// A full-screen pixel canvas in the terminal.
///
/// Use `with Window(...) as window` to restore the terminal on exit. Iterate over
/// the window for input and redraw events. Ctrl+C ends iteration, and a
/// terminal failure raises `OSError`. Both close the window. Signal handlers
/// run while the window waits. They can use the window, and exceptions they
/// raise propagate.
/// Opening a window raises `SystemExit` with a diagnostic if the terminal
/// lacks usable kitty graphics animation or the kitty keyboard protocol, or
/// cannot report its pixel size. Pass `exit_on_unsupported=False` to handle
/// those failures as `UnsupportedTerminalError`. A probe that times out
/// raises `TimeoutError`.
///
/// `scale` is the canvas pixel size in terminal pixels, at least 1. Larger
/// values reduce the number of pixels to draw. `max_fps` limits the frame rate
/// (at least 1, or None for no limit). Set `show_fps=True` to display the
/// frame rate. Properties of the same names change these two while the window
/// is open. `background` is the 0x00RRGGBB color around the canvas, from
/// 0x000000 to 0xFFFFFF. Values out of range raise `ValueError`.
///
/// Once the window is closed, iteration ends and the other methods and
/// properties raise `ValueError`. Call `next(window, None)` for a single event.
#[pyclass(module = "kitbuf")]
struct Window {
    inner: Option<NativeWindow>,
}

const SCALE_ERROR: &str = "scale must be at least 1";

/// Converts an int argument that must be at least 1. Taking i64 rather than
/// u32 lets 0 and negative values raise a ValueError naming the argument.
fn positive(value: i64, message: &'static str) -> PyResult<u32> {
    if value < 1 {
        return Err(PyValueError::new_err(message));
    }
    // Scales and frame rates beyond u32::MAX have the same effect as u32::MAX.
    Ok(u32::try_from(value).unwrap_or(u32::MAX))
}

/// Converts a 0x00RRGGBB color argument.
fn color(value: i64, message: &'static str) -> PyResult<u32> {
    u32::try_from(value)
        .ok()
        .filter(|&color| color <= 0xFF_FFFF)
        .ok_or_else(|| PyValueError::new_err(message))
}

fn closed() -> PyErr {
    PyValueError::new_err("window is closed")
}

/// The error for a call while another thread is in one, most likely waiting
/// for events. PyO3's own message is just "Already borrowed".
fn in_use<E>(_: E) -> PyErr {
    PyRuntimeError::new_err(
        "window is in use by another thread: see Window.waker for how to wake it",
    )
}

/// Returns what `f` reads from an open window.
fn read<T>(slf: &Bound<'_, Window>, f: impl FnOnce(&NativeWindow) -> T) -> PyResult<T> {
    let window = slf.try_borrow().map_err(in_use)?;
    window.inner.as_ref().map(f).ok_or_else(closed)
}

/// Changes an open window with `f`.
fn write(slf: &Bound<'_, Window>, f: impl FnOnce(&mut NativeWindow)) -> PyResult<()> {
    let mut window = slf.try_borrow_mut().map_err(in_use)?;
    window.inner.as_mut().map(f).ok_or_else(closed)
}

#[pymethods]
impl Window {
    #[new]
    #[pyo3(signature = (*, scale=2, max_fps=60, show_fps=false, background=0, exit_on_unsupported=true))]
    fn new(
        py: Python<'_>,
        scale: i64,
        max_fps: Option<i64>,
        show_fps: bool,
        background: i64,
        exit_on_unsupported: bool,
    ) -> PyResult<Self> {
        let scale = positive(scale, SCALE_ERROR)?;
        // The core takes 0 for no limit.
        let max_fps = max_fps.map_or(Ok(0), |fps| {
            positive(fps, "max_fps must be at least 1, or None for no limit")
        })?;
        let background = color(background, "background must be in range(0, 0x1000000)")?;
        let options = WindowOptions {
            scale,
            max_fps,
            show_fps,
            background,
        };
        let window = py.detach(|| NativeWindow::open(options)).map_err(|error| {
            if error.kind() != io::ErrorKind::Unsupported {
                return PyErr::from(error);
            }
            if exit_on_unsupported {
                PySystemExit::new_err(format!("Error: {error}"))
            } else {
                UnsupportedTerminalError::new_err(error.to_string())
            }
        })?;
        Ok(Self {
            inner: Some(window),
        })
    }

    fn __enter__(slf: Bound<'_, Self>) -> PyResult<Bound<'_, Self>> {
        read(&slf, |_| ())?;
        Ok(slf)
    }

    fn __exit__(
        slf: &Bound<'_, Self>,
        _exc_type: &Bound<'_, PyAny>,
        _exc: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        Self::close(slf)
    }

    /// Restore the terminal. Calling this again is harmless.
    fn close(slf: &Bound<'_, Self>) -> PyResult<()> {
        let window = slf.try_borrow_mut().map_err(in_use)?.inner.take();
        slf.py().detach(|| drop(window));
        Ok(())
    }

    fn __iter__(slf: Bound<'_, Self>) -> Bound<'_, Self> {
        slf
    }

    fn __next__(slf: &Bound<'_, Self>) -> PyResult<Option<Event>> {
        let event = wait(slf, |window| {
            Ok(slf.py().detach(|| window.try_next_event()))
        })?;
        Ok(event.map(Into::into))
    }

    /// Return a `Waker` with which other threads can end the window's wait for events.
    ///
    /// Call it before the event loop. While the window waits, a call from
    /// another thread to its methods raises `RuntimeError`.
    fn waker(slf: &Bound<'_, Self>) -> PyResult<Waker> {
        read(slf, |window| Waker(window.waker()))
    }

    /// The canvas width and height in pixels.
    #[getter]
    fn size(slf: &Bound<'_, Self>) -> PyResult<(usize, usize)> {
        read(slf, NativeWindow::size)
    }

    /// The terminal width and height in text cells.
    #[getter]
    fn cells(slf: &Bound<'_, Self>) -> PyResult<(i32, i32)> {
        read(slf, NativeWindow::cells)
    }

    /// The canvas pixel size in terminal pixels.
    ///
    /// Setting it resizes the canvas. A change in canvas dimensions produces an
    /// `Event.Resize`.
    #[getter]
    fn scale(slf: &Bound<'_, Self>) -> PyResult<u32> {
        read(slf, NativeWindow::scale)
    }

    #[setter]
    fn set_scale(slf: &Bound<'_, Self>, scale: i64) -> PyResult<()> {
        let scale = positive(scale, SCALE_ERROR)?;
        write(slf, |window| window.set_scale(scale))
    }

    /// Whether the frame rate counter shows in the lower right corner.
    #[getter]
    fn show_fps(slf: &Bound<'_, Self>) -> PyResult<bool> {
        read(slf, NativeWindow::show_fps)
    }

    #[setter]
    fn set_show_fps(slf: &Bound<'_, Self>, show_fps: bool) -> PyResult<()> {
        write(slf, |window| window.set_show_fps(show_fps))
    }

    /// Request an `Event.Redraw`, to show a change or the next frame of an animation.
    ///
    /// Call it on each redraw to animate. The window requests one itself when
    /// it opens and after a resize.
    fn request_redraw(slf: &Bound<'_, Self>) -> PyResult<()> {
        write(slf, NativeWindow::request_redraw)
    }

    /// The latest pointer position in canvas pixels, or None before the first mouse event.
    #[getter]
    fn mouse_pos(slf: &Bound<'_, Self>) -> PyResult<Option<(f32, f32)>> {
        read(slf, NativeWindow::mouse_position)
    }

    /// Return whether a key is held. Pass a name from `Event.KeyDown.key`.
    ///
    /// Pass a character such as `"a"` or a name such as `Keys.SHIFT`. An
    /// unknown name, including an uppercase character, raises `ValueError`.
    fn is_key_down(slf: &Bound<'_, Self>, key: &str) -> PyResult<bool> {
        let key = events::parse_key(key)?;
        read(slf, |window| window.is_key_down(key))
    }

    /// Overlay styled text for the next frame, starting at a zero-based cell.
    ///
    /// Draw the text before each `present` that should show it. Each character
    /// takes one cell, and the text is clipped at the grid edges. Colors are
    /// 0x00RRGGBB values from 0x000000 to 0xFFFFFF.
    #[pyo3(signature = (col, row, text, *, fg=None, bg=None, bold=false, dim=false, italic=false, underline=false, reverse=false))]
    #[expect(
        clippy::too_many_arguments,
        reason = "styles are independent keyword options"
    )]
    fn text(
        slf: &Bound<'_, Self>,
        col: i32,
        row: i32,
        text: &str,
        fg: Option<i64>,
        bg: Option<i64>,
        bold: bool,
        dim: bool,
        italic: bool,
        underline: bool,
        reverse: bool,
    ) -> PyResult<()> {
        let mut style = Text::new(text);
        if let Some(fg) = fg {
            style = style.fg(color(fg, "fg must be in range(0, 0x1000000)")?);
        }
        if let Some(bg) = bg {
            style = style.bg(color(bg, "bg must be in range(0, 0x1000000)")?);
        }
        if bold {
            style = style.bold();
        }
        if dim {
            style = style.dim();
        }
        if italic {
            style = style.italic();
        }
        if underline {
            style = style.underline();
        }
        if reverse {
            style = style.reverse();
        }
        write(slf, |window| window.text(col, row, style))
    }

    /// Show an OK / Cancel dialog. It consumes key and mouse input until answered with `Event.Dialog`.
    fn dialog(slf: &Bound<'_, Self>, message: &str) -> PyResult<()> {
        write(slf, |window| window.dialog(message))
    }

    /// Show a full frame from a C-contiguous buffer, in row order from the top left.
    ///
    /// Call it on `Event.Redraw`. At other times, it first waits for the frame
    /// rate limit and for the terminal to catch up with earlier frames. If input
    /// or a wake ends that wait, the frame is skipped and a redraw requested.
    ///
    /// Pass native-endian uint32 pixels shaped `(height, width)` or
    /// `(width * height,)`. Byte buffers can be flat or shaped
    /// `(height, width * 4)` or `(height, width, 4)`. Wait for this call to
    /// return before another thread writes to the buffer.
    ///
    /// `order` tells how each pixel's four bytes hold its color:
    ///
    /// - `"bgra"` (the default): native-endian 0x00RRGGBB words, as `rgb`
    ///   makes them. On supported platforms these are the bytes blue, green,
    ///   red and unused, as in Pycairo's RGB24 and Skia's BGRA8888 surfaces.
    /// - `"rgba"`: the bytes red, green, blue and alpha, as in Matplotlib's
    ///   `buffer_rgba()` and NumPy arrays of RGBA images from Pillow or
    ///   imageio. Convert images with three channels first. Alpha is ignored.
    ///
    /// Raises `TypeError` for other element types or byte orders, `BufferError`
    /// for a buffer that is not C-contiguous, and `ValueError` when the shape
    /// or size does not match the canvas or `order` is unknown.
    #[pyo3(signature = (pixels, *, order="bgra"))]
    fn present(slf: &Bound<'_, Self>, pixels: &Bound<'_, PyAny>, order: &str) -> PyResult<()> {
        let rgba = match order {
            "bgra" => false,
            "rgba" => true,
            _ => {
                return Err(PyValueError::new_err(
                    "order must be either 'bgra' or 'rgba'",
                ));
            }
        };
        let buffer = pixels::export(pixels)?;
        wait(slf, |window| {
            // Copy again after a signal, as its handler may have presented a frame.
            pixels::copy(&buffer, window, rgba)?;
            Ok(slf.py().detach(|| window.try_present(false).map(Some)))
        })?
        .ok_or_else(closed)
    }
}

/// Wakes a window from another thread, so that its event loop gets `Event.Wake`.
///
/// `Window.waker` makes one, and any number of threads can share it. To pass
/// data to the window's thread, put it on a `queue.Queue` before calling
/// `wake`, and drain the queue on `Event.Wake`.
#[pyclass(module = "kitbuf", frozen)]
struct Waker(kitbuf_core::Waker);

#[pymethods]
impl Waker {
    /// Make the window return `Event.Wake` next, as soon as it would return input.
    ///
    /// Neither the frame rate limit nor a slow terminal holds the event back.
    /// It requests no frame: on `Event.Wake`, call `Window.request_redraw` to
    /// draw one. Several wakes before the window sees them arrive as one.
    /// After the window has closed, this does nothing. It never blocks.
    fn wake(&self) {
        self.0.wake();
    }
}

/// Returns what `f` waits for, or None once the window is closed. As PEP 475
/// asks, a signal runs the Python signal handlers, and `f` is called again
/// unless one of them raises. The window is not borrowed while they run, so
/// that they can use it.
fn wait<T>(
    slf: &Bound<'_, Window>,
    mut f: impl FnMut(&mut NativeWindow) -> PyResult<io::Result<Option<T>>>,
) -> PyResult<Option<T>> {
    let py = slf.py();
    loop {
        let mut this = slf.try_borrow_mut().map_err(in_use)?;
        let Some(window) = this.inner.as_mut() else {
            return Ok(None);
        };
        match f(window)? {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Ok(Some(value)) => return Ok(Some(value)),
            // Ctrl+c and terminal failures close the native window: restore the
            // terminal now, and let later calls raise as on a closed window.
            result => {
                let window = this.inner.take();
                py.detach(|| drop(window));
                return Ok(result?);
            }
        }
        drop(this);
        py.check_signals()?;
    }
}

/// Pack red, green and blue components (each 0–255) into a 0x00RRGGBB pixel.
///
/// A component outside that range raises `ValueError`.
#[pyfunction]
fn rgb(r: i64, g: i64, b: i64) -> PyResult<u32> {
    let component =
        |value: i64, message| u8::try_from(value).map_err(|_| PyValueError::new_err(message));
    Ok(kitbuf_core::rgb(
        component(r, "r must be in range(0, 256)")?,
        component(g, "g must be in range(0, 256)")?,
        component(b, "b must be in range(0, 256)")?,
    ))
}

#[pymodule]
fn _kitbuf(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add(
        "UnsupportedTerminalError",
        m.py().get_type::<UnsupportedTerminalError>(),
    )?;
    m.add_class::<Window>()?;
    m.add_class::<Event>()?;
    m.add_class::<Mods>()?;
    m.add_class::<Waker>()?;
    m.add_function(wrap_pyfunction!(rgb, m)?)?;
    Ok(())
}
