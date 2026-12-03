# kitbuf for Python

Draw pixels in a full-screen terminal window, including over SSH. kitbuf handles
keyboard and mouse input, resize events, text overlays, and sending changed
regions to the terminal. It requires Ghostty 1.4+ or kitty 0.49+.

Wheels are available for standard CPython 3.11+ and free-threaded CPython
3.14+ on Linux (x86-64 and AArch64) and macOS (Apple Silicon).

```sh
python -m pip install kitbuf
```

```python
from array import array
from kitbuf import Event, Window

with Window(continuous=False) as window:
    for event in window:
        match event:
            case Event.Redraw():
                width, height = window.size()
                pixels = array("I", [0x204060]) * (width * height)
                window.text(1, 0, "Press Escape to quit")
                window.present(pixels)
            case Event.Key(key="escape"):
                break
```

## Drawing

`window.present(pixels)` takes a C-contiguous buffer of native-endian
32-bit pixels. Red occupies bits 16–23, green bits 8–15, and blue bits 0–7.
Rows run from top to bottom. On the supported little-endian platforms a
pixel occupies four bytes in blue, green, red, unused order.

Use an `array("I")`, a `bytearray`, a `memoryview`, or a contiguous NumPy
`uint32` array shaped `(height, width)`. The buffer belongs to the caller.
If another thread draws into it, wait until `present` returns before writing
to it again. Allocate it once per canvas size and recreate it on `Event.Resize`.

To draw with Pycairo, create a surface over the same buffer, then flush the
surface before presenting each frame.

```python
from math import tau
import cairo

width, height = window.size()
pixels = bytearray(width * height * 4)
surface = cairo.ImageSurface.create_for_data(
    pixels, cairo.Format.RGB24, width, height, width * 4
)
ctx = cairo.Context(surface)
ctx.set_source_rgb(1, 0.3, 0)
ctx.arc(width / 2, height / 2, 20, 0, tau)
ctx.fill()
surface.flush()
window.present(pixels)
```

For Skia, wrap the same buffer in a raster surface using BGRA8888 and opaque
alpha. Both drawing libraries are optional. [Skia raster surfaces](https://skia-python.github.io/skia-python/reference/skia.Surfaces.html#skia.Surfaces.MakeRasterDirect)

## Development

The extension uses PyO3 and maturin. With a virtual environment active and
Rust installed, run these commands from the repository root.

```sh
python -m pip install ./python
python -I -m unittest discover -s python/tests
```

For a headless run, set `KITBUF_SNAPSHOT=frame.png` and
`KITBUF_SNAPSHOT_FRAMES=1` to write the first frame to disk.
