use kitbuf_core::Window;
use pyo3::{
    buffer::{ElementType, PyUntypedBuffer},
    exceptions::{PyBufferError, PyTypeError, PyValueError},
    prelude::*,
    types::PyMemoryView,
};

/// Copy while attached to Python. The exporter can release or reuse its storage
/// as soon as this returns, including while kitbuf waits for the terminal.
///
/// With `rgba`, the bytes of a pixel are red, green, blue and alpha. Otherwise
/// they are a native-endian 0x00RRGGBB word.
pub fn copy(pixels: &Bound<'_, PyAny>, window: &mut Window, rgba: bool) -> PyResult<()> {
    let buffer = match PyUntypedBuffer::get(pixels) {
        Ok(buffer) => buffer,
        // PyO3 refuses exports without strides, which ctypes arrays leave out.
        // A memoryview fills them in.
        Err(error) if error.is_instance_of::<PyBufferError>(pixels.py()) => {
            PyUntypedBuffer::get(PyMemoryView::from(pixels)?.as_any())?
        }
        Err(error) => return Err(error),
    };
    if !buffer.is_c_contiguous() {
        return Err(PyBufferError::new_err("pixels must be C-contiguous"));
    }
    let (width, height) = window.size();
    let format = buffer.format();
    let shape = buffer.shape();
    let shape_ok = match (ElementType::from_format(format), buffer.item_size()) {
        (
            ElementType::UnsignedInteger { bytes: 1 } | ElementType::SignedInteger { bytes: 1 },
            1,
        ) => {
            shape == [width * height * 4]
                || shape == [height, width * 4]
                || shape == [height, width, 4]
        }
        (ElementType::UnsignedInteger { bytes: 4 }, 4) if native_endian(format.to_bytes()) => {
            shape == [width * height] || shape == [height, width]
        }
        _ => {
            return Err(PyTypeError::new_err(
                "pixels must contain bytes or native-endian uint32 values",
            ));
        }
    };
    let canvas = window.pixels();
    let size = size_of_val(canvas);
    if !shape_ok || buffer.len_bytes() != size {
        return Err(PyValueError::new_err(format!(
            "expected {width} by {height} pixels ({size} bytes), got shape {shape:?} ({} bytes)",
            buffer.len_bytes()
        )));
    }

    // SAFETY: A C-contiguous buffer holds its `size` bytes, as many as the
    // canvas, from `buf_ptr` on. Byte arrays need no alignment, so unaligned
    // uint32 exporters work.
    let pixels =
        unsafe { std::slice::from_raw_parts(buffer.buf_ptr().cast::<[u8; 4]>(), canvas.len()) };
    for (dst, &src) in canvas.iter_mut().zip(pixels) {
        *dst = if rgba {
            // The bytes red, green, blue and alpha as 0xAABBGGRR on any platform.
            let rgba = u32::from_le_bytes(src);
            // Swap red and blue and clear alpha. u32::from_be_bytes([0, r, g, b])
            // takes 4 times as long at 960x540, as x86-64 without SSSE3 has no
            // byte shuffle.
            (rgba.rotate_left(16) & 0x00FF_00FF) | (rgba & 0x0000_FF00)
        } else {
            u32::from_ne_bytes(src)
        };
    }
    Ok(())
}

fn native_endian(format: &[u8]) -> bool {
    match format.first() {
        Some(b'>' | b'!') => cfg!(target_endian = "big"),
        Some(b'<') => cfg!(target_endian = "little"),
        _ => true,
    }
}
