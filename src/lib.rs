//! Python bindings for the kitbuf terminal canvas.
mod events;
mod pixels;

use std::io;

use events::{Event, Mods};
use kitbuf_core::{Text, Window as NativeWindow};
use pyo3::{
    exceptions::{PyOSError, PyOverflowError, PyValueError},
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
/// terminal failure raises `OSError`. Signal handlers run while the window
/// waits, and exceptions they raise propagate.
/// Opening a window raises `UnsupportedTerminalError` if the terminal lacks
/// usable kitty graphics animation or cannot report its pixel size. A probe
/// that times out raises `TimeoutError`.
///
/// `scale` is the canvas pixel size in terminal pixels, at least 1. Larger
/// values reduce the number of pixels to draw. `max_fps` limits the frame rate
/// (at least 1, or None for no limit). Set `continuous=False` for on-demand
/// drawing or `show_fps=True` to display the frame rate. Properties of the same
/// names change these three while the window is open. `background` is the
/// 0x00RRGGBB color around the canvas, from 0x000000 to 0xFFFFFF. Values out of
/// range raise `ValueError`.
///
/// Once the window is closed, `next_event` returns None and the other methods
/// and properties raise `ValueError`.
#[pyclass(module = "kitbuf")]
struct Window {
    inner: Option<NativeWindow>,
    /// The core window has a setter for this but no getter.
    continuous: bool,
}

const SCALE_ERROR: &str = "scale must be at least 1";

/// Converts an int argument that must be at least 1. Taking i64 rather than
/// u32 lets 0 and negative values raise a ValueError naming the argument.
fn positive(value: i64, message: &'static str) -> PyResult<u32> {
    if value < 1 {
        return Err(PyValueError::new_err(message));
    }
    u32::try_from(value).map_err(|error| PyOverflowError::new_err(error.to_string()))
}

/// Converts a 0x00RRGGBB color argument.
fn color(value: i64, message: &'static str) -> PyResult<u32> {
    u32::try_from(value)
        .ok()
        .filter(|&color| color <= 0xFF_FFFF)
        .ok_or_else(|| PyValueError::new_err(message))
}

impl Window {
    fn inner(&self) -> PyResult<&NativeWindow> {
        self.inner
            .as_ref()
            .ok_or_else(|| PyValueError::new_err("window is closed"))
    }

    fn inner_mut(&mut self) -> PyResult<&mut NativeWindow> {
        self.inner
            .as_mut()
            .ok_or_else(|| PyValueError::new_err("window is closed"))
    }
}

#[pymethods]
impl Window {
    #[new]
    #[pyo3(signature = (*, scale=2, max_fps=60, continuous=true, show_fps=false, background=0))]
    fn new(
        py: Python<'_>,
        scale: i64,
        max_fps: Option<i64>,
        continuous: bool,
        show_fps: bool,
        background: i64,
    ) -> PyResult<Self> {
        let scale = positive(scale, SCALE_ERROR)?;
        // The core takes 0 for no limit.
        let max_fps = max_fps.map_or(Ok(0), |fps| {
            positive(fps, "max_fps must be at least 1, or None for no limit")
        })?;
        let background = color(background, "background must be in range(0, 0x1000000)")?;
        let builder = NativeWindow::builder()
            .scale(scale)
            .max_fps(max_fps)
            .continuous(continuous)
            .show_fps(show_fps)
            .background(background);
        let window = py.detach(|| builder.open()).map_err(|error| {
            if error.kind() == std::io::ErrorKind::Unsupported {
                UnsupportedTerminalError::new_err(error.to_string())
            } else {
                PyErr::from(error)
            }
        })?;
        Ok(Self {
            inner: Some(window),
            continuous,
        })
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyResult<PyRef<'_, Self>> {
        slf.inner()?;
        Ok(slf)
    }

    fn __exit__(
        &mut self,
        py: Python<'_>,
        _exc_type: &Bound<'_, PyAny>,
        _exc: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) {
        self.close(py);
    }

    /// Restore the terminal. Calling this again is harmless.
    fn close(&mut self, py: Python<'_>) {
        let window = self.inner.take();
        py.detach(move || drop(window));
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Option<Event>> {
        self.next_event(py)
    }

    /// Wait for an `Event` variant, or return None once the window has closed.
    ///
    /// Raises `OSError` if the terminal fails, which also closes the window.
    fn next_event(&mut self, py: Python<'_>) -> PyResult<Option<Event>> {
        let Some(window) = self.inner.as_mut() else {
            return Ok(None);
        };
        Ok(wait(py, || window.try_next_event())??.map(Into::into))
    }

    /// Return a `Waker` with which other threads can end the window's wait for events.
    ///
    /// Call it before the event loop. While the window waits, a call from
    /// another thread to its methods raises `RuntimeError`.
    fn waker(&self) -> PyResult<Waker> {
        Ok(Waker(self.inner()?.waker()))
    }

    /// The canvas width and height in pixels.
    #[getter]
    fn size(&self) -> PyResult<(usize, usize)> {
        Ok(self.inner()?.size())
    }

    /// The terminal width and height in text cells.
    #[getter]
    fn cells(&self) -> PyResult<(i32, i32)> {
        Ok(self.inner()?.cells())
    }

    /// The canvas pixel size in terminal pixels.
    ///
    /// Setting it resizes the canvas. A change in canvas dimensions produces an
    /// `Event.Resize`.
    #[getter]
    fn scale(&self) -> PyResult<u32> {
        Ok(self.inner()?.scale())
    }

    #[setter]
    fn set_scale(&mut self, scale: i64) -> PyResult<()> {
        let scale = positive(scale, SCALE_ERROR)?;
        self.inner_mut()?.set_scale(scale);
        Ok(())
    }

    /// Whether the frame rate counter shows in the lower right corner.
    #[getter]
    fn show_fps(&self) -> PyResult<bool> {
        Ok(self.inner()?.show_fps())
    }

    #[setter]
    fn set_show_fps(&mut self, show_fps: bool) -> PyResult<()> {
        self.inner_mut()?.set_show_fps(show_fps);
        Ok(())
    }

    /// Whether redraw events arrive continuously for animation.
    ///
    /// Set it to False to redraw only after `request_redraw` or a resize.
    #[getter]
    fn continuous(&self) -> PyResult<bool> {
        self.inner()?;
        Ok(self.continuous)
    }

    #[setter]
    fn set_continuous(&mut self, continuous: bool) -> PyResult<()> {
        self.inner_mut()?.set_continuous(continuous);
        self.continuous = continuous;
        Ok(())
    }

    /// Request a redraw when drawing on demand. A resize also requests a redraw.
    fn request_redraw(&mut self) -> PyResult<()> {
        self.inner_mut()?.request_redraw();
        Ok(())
    }

    /// The latest pointer position in canvas pixels, or None before the first mouse event.
    #[getter]
    fn mouse_pos(&self) -> PyResult<Option<(f32, f32)>> {
        Ok(self.inner()?.mouse_pos())
    }

    /// Return whether a key is held. Pass a name from `Event.Key.key`.
    ///
    /// Pass a character such as `"a"` or a name such as `Keys.SHIFT`. An
    /// unknown name, including an uppercase character, raises `ValueError`.
    /// Held keys are tracked on terminals with key release reporting.
    fn is_key_down(&self, key: &str) -> PyResult<bool> {
        Ok(self.inner()?.is_key_down(events::parse_key(key)?))
    }

    /// Overlay styled text for the next frame, starting at a zero-based cell.
    ///
    /// Draw the text before each `present` that should show it. The terminal
    /// clips the text at the grid edges. Colors are 0x00RRGGBB values from
    /// 0x000000 to 0xFFFFFF.
    #[pyo3(signature = (col, row, text, *, fg=None, bg=None, bold=false, dim=false, italic=false, underline=false, reverse=false))]
    #[expect(
        clippy::too_many_arguments,
        reason = "styles are independent keyword options"
    )]
    fn text(
        &mut self,
        col: i32,
        row: i32,
        text: String,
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
        self.inner_mut()?.text(col, row, style);
        Ok(())
    }

    /// Show an OK / Cancel dialog. It consumes key and mouse input until answered with `Event.Dialog`.
    fn dialog(&mut self, message: &str) -> PyResult<()> {
        self.inner_mut()?.dialog(message);
        Ok(())
    }

    /// Show a full frame from a C-contiguous buffer, in row order from the top left.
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
    ///   `buffer_rgba()` and NumPy arrays of Pillow or imageio images. Alpha
    ///   is ignored. Converting the pixels costs a pass over the frame.
    ///
    /// Raises `TypeError` for other element types or byte orders, `BufferError`
    /// for a buffer that is not C-contiguous, and `ValueError` when the shape
    /// or size does not match the canvas or `order` is unknown.
    #[pyo3(signature = (pixels, *, order="bgra"))]
    fn present(&mut self, pixels: &Bound<'_, PyAny>, order: &str) -> PyResult<()> {
        let rgba = match order {
            "bgra" => false,
            "rgba" => true,
            _ => {
                return Err(PyValueError::new_err(
                    "order must be either 'bgra' or 'rgba'",
                ));
            }
        };
        let window = self.inner_mut()?;
        pixels::copy(pixels, window)?;
        let py = pixels.py();
        if rgba {
            // Once, before a wait that signals may interrupt and resume.
            py.detach(|| pixels::rgba_to_native(window.pixels()));
        }
        wait(py, || window.try_present())??;
        Ok(())
    }
}

/// Wakes a window from another thread, so that its `next_event` returns `Event.Wake`.
///
/// `Window.waker` makes one, and any number of threads can share it. To pass
/// data to the window's thread, put it on a `queue.Queue` before calling
/// `wake`, and drain the queue on `Event.Wake`.
#[pyclass(module = "kitbuf", frozen)]
struct Waker(kitbuf_core::Waker);

#[pymethods]
impl Waker {
    /// Make the window's `next_event` return `Event.Wake` as soon as it would return input.
    ///
    /// Neither the frame rate limit nor a slow terminal holds the event back.
    /// It requests no frame: on `Event.Wake`, call `Window.request_redraw` to
    /// draw one. Several wakes before the window sees them arrive as one.
    /// After the window has closed, this does nothing. It never blocks.
    fn wake(&self) {
        self.0.wake();
    }
}

/// Waits without the GIL. As PEP 475 asks, a signal runs the Python signal
/// handlers, and the wait resumes unless one of them raises.
fn wait<T: Send>(
    py: Python<'_>,
    mut f: impl FnMut() -> io::Result<T> + Send,
) -> PyResult<io::Result<T>> {
    loop {
        match py.detach(&mut f) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => py.check_signals()?,
            result => return Ok(result),
        }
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
