//! Python bindings for the kitbuf terminal canvas.
mod events;
mod pixels;

use std::io;

use events::{Event, Mods};
use kitbuf_core::{Text, Window as NativeWindow};
use pyo3::{
    exceptions::{PyOSError, PyValueError},
    prelude::*,
};

pyo3::create_exception!(
    kitbuf,
    UnsupportedTerminalError,
    PyOSError,
    "The terminal lacks a capability required to open a kitbuf window."
);

/// A full-screen terminal canvas. Use as a context manager to close it on exit.
#[pyclass(module = "kitbuf")]
struct Window {
    inner: Option<NativeWindow>,
    /// The core window has a setter for this but no getter.
    continuous: bool,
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
        scale: u32,
        max_fps: u32,
        continuous: bool,
        show_fps: bool,
        background: u32,
    ) -> PyResult<Self> {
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

    /// Restore the terminal. Calling close again is harmless.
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

    /// Wait for the next event, or return None once the window has closed.
    /// A terminal failure raises OSError.
    fn next_event(&mut self, py: Python<'_>) -> PyResult<Option<Event>> {
        let Some(window) = self.inner.as_mut() else {
            return Ok(None);
        };
        Ok(wait(py, || window.try_next_event())??.map(Into::into))
    }

    /// Canvas size (width, height) in pixels.
    #[getter]
    fn size(&self) -> PyResult<(usize, usize)> {
        Ok(self.inner()?.size())
    }

    /// Terminal size (columns, rows) in text cells.
    #[getter]
    fn cells(&self) -> PyResult<(i32, i32)> {
        Ok(self.inner()?.cells())
    }

    /// Size of a canvas pixel in terminal pixels.
    #[getter]
    fn scale(&self) -> PyResult<u32> {
        Ok(self.inner()?.scale())
    }

    #[setter]
    fn set_scale(&mut self, scale: u32) -> PyResult<()> {
        self.inner_mut()?.set_scale(scale);
        Ok(())
    }

    /// Whether the frame rate counter is visible.
    #[getter]
    fn show_fps(&self) -> PyResult<bool> {
        Ok(self.inner()?.show_fps())
    }

    #[setter]
    fn set_show_fps(&mut self, show_fps: bool) -> PyResult<()> {
        self.inner_mut()?.set_show_fps(show_fps);
        Ok(())
    }

    /// Whether redraw events arrive continuously rather than on demand.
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

    /// Request a redraw when drawing on demand.
    fn request_redraw(&mut self) -> PyResult<()> {
        self.inner_mut()?.request_redraw();
        Ok(())
    }

    /// Most recent mouse position (x, y) in canvas pixels, or None.
    #[getter]
    fn mouse_pos(&self) -> PyResult<Option<(f32, f32)>> {
        Ok(self.inner()?.mouse_pos())
    }

    /// Whether a key is held. Names match the key attribute of Event.Key.
    fn is_key_down(&self, key: &str) -> PyResult<bool> {
        Ok(self.inner()?.is_key_down(events::parse_key(key)?))
    }

    /// Draw styled terminal text at a zero-based column and row for the next frame.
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
        fg: Option<u32>,
        bg: Option<u32>,
        bold: bool,
        dim: bool,
        italic: bool,
        underline: bool,
        reverse: bool,
    ) -> PyResult<()> {
        let mut style = Text::new(text);
        if let Some(color) = fg {
            style = style.fg(color);
        }
        if let Some(color) = bg {
            style = style.bg(color);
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

    /// Open an OK / Cancel dialog. Its result arrives as Event.Dialog.
    fn dialog(&mut self, message: &str) -> PyResult<()> {
        self.inner_mut()?.dialog(message);
        Ok(())
    }

    /// Present C-contiguous native-endian RGB pixels (four bytes per pixel).
    fn present(&mut self, pixels: &Bound<'_, PyAny>) -> PyResult<()> {
        let window = self.inner_mut()?;
        pixels::copy(pixels, window)?;
        wait(pixels.py(), || window.try_present())??;
        Ok(())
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

/// Pack three color components into 0x00RRGGBB.
#[pyfunction]
fn rgb(r: u8, g: u8, b: u8) -> u32 {
    kitbuf_core::rgb(r, g, b)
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
    m.add_function(wrap_pyfunction!(rgb, m)?)?;
    Ok(())
}
