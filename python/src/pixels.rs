use kitbuf_core::Window;
use pyo3::{
    buffer::{ElementType, PyBuffer, PyUntypedBuffer},
    exceptions::{PyBufferError, PyValueError},
    prelude::*,
    types::PyMemoryView,
};

/// Copy while attached to Python. The exporter can release or reuse its storage
/// as soon as this returns, including while kitbuf waits for the terminal.
pub fn copy(pixels: &Bound<'_, PyAny>, window: &mut Window) -> PyResult<()> {
    // Take one export from the caller. All subsequent views refer to this export.
    let view = PyMemoryView::from(pixels)?;
    let buffer = PyUntypedBuffer::get(&view)?;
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
            return Err(PyBufferError::new_err(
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

    // Casting a memoryview to bytes keeps the same storage and also handles
    // unaligned uint32 exporters. CPython performs the copy into our own canvas.
    let byte_view = view.call_method1("cast", ("B",))?;
    let bytes = PyBuffer::<u8>::get(&byte_view)?;
    // SAFETY: u32 has no padding and all bit patterns are valid. This byte
    // slice covers the same allocation as the exclusively borrowed canvas.
    let destination =
        unsafe { std::slice::from_raw_parts_mut(canvas.as_mut_ptr().cast::<u8>(), size) };
    bytes.copy_to_slice(pixels.py(), destination)
}

fn native_endian(format: &[u8]) -> bool {
    match format.first() {
        Some(b'>' | b'!') => cfg!(target_endian = "big"),
        Some(b'<') => cfg!(target_endian = "little"),
        _ => true,
    }
}
