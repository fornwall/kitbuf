# kitbuf

[![PyPI](https://img.shields.io/pypi/v/kitbuf.svg)](https://pypi.org/project/kitbuf/)
[![Read the Docs](https://app.readthedocs.org/projects/kitbuf/badge/?version=stable)](https://kitbuf.readthedocs.io/en/stable/)

Draw to a full-screen pixel canvas in the terminal using the [kitty graphics
protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/). kitbuf provides
keyboard and mouse input with pixel coordinates, resize events, text overlays,
and an OK / Cancel dialog. It uses the terminal's input and output streams, so
it works over SSH.

On Unix, use a terminal with kitty graphics animation support, such as Ghostty
1.4+, recent Rex versions, or kitty 0.49+. Opening a window in an unsupported
terminal raises an error. Wheels are available for standard CPython 3.11+ and
free-threaded CPython 3.14+ on Linux (x86-64 and AArch64) and macOS (Apple Silicon).

```sh
python -m pip install kitbuf
```

The [Rust crate](https://github.com/fornwall/kitbuf/tree/main/rust) provides
the same terminal canvas for Rust applications.

## Matplotlib example

With [uv](https://docs.astral.sh/uv/) installed, run `uv run matplotlib-example.py`
or execute `./matplotlib-example.py` from a checkout.
The plot shows the sum of two sine waves. Press ↑ or ↓ to tune the second wave
in 0.25 Hz steps. Bring it close to 4 Hz to see slow beats, or match 4 Hz to
see a wave with constant amplitude. Press Escape to open the quit dialog.
[Download the script](https://raw.githubusercontent.com/fornwall/kitbuf/main/matplotlib-example.py)

```python
#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["kitbuf==0.5.0", "matplotlib", "numpy"]
# ///

from time import monotonic

import numpy as np
from matplotlib.backends.backend_agg import FigureCanvasAgg
from matplotlib.figure import Figure

from kitbuf import Event, Window

figure = Figure(dpi=64, layout="constrained")
canvas = FigureCanvasAgg(figure)
axes = figure.subplots()
axes.set(xlim=(0, 2), ylim=(-2.1, 2.1), xlabel="Time (s)", ylabel="Amplitude")
seconds = np.linspace(0, 2, 800)
wave, = axes.plot(seconds, np.zeros_like(seconds), color="teal")
frequency = 5.0
start = monotonic()

with Window(scale=1, max_fps=24) as window:
    for event in window:
        match event:
            case Event.Key(key="up", state="press" | "repeat"):
                frequency = min(12, frequency + 0.25)
            case Event.Key(key="down", state="press" | "repeat"):
                frequency = max(1, frequency - 0.25)
            case Event.Key(key="escape", state="press"):
                window.dialog("Quit?")
            case Event.Dialog(ok=True):
                break
            case Event.Redraw():
                width, height = window.size()
                figure.set_size_inches(width / figure.dpi, height / figure.dpi)
                phase = 2 * np.pi * (seconds + (monotonic() - start))
                wave.set_ydata(np.sin(4 * phase) + np.sin(frequency * phase))
                axes.set_title(f"Beats: 4 Hz + {frequency:g} Hz   (↑/↓ tune, Esc quit)")
                canvas.draw()
                # Agg gives RGBA bytes. kitbuf expects blue, green, red, unused.
                rgba = np.asarray(canvas.buffer_rgba())
                window.present(np.ascontiguousarray(rgba[:, :, [2, 1, 0, 3]]))
```

## API

- Use `with Window(...) as window` to enter the alternate screen and restore the
  terminal on exit. Options include `scale` (default 2), `max_fps` (60),
  `continuous` (`True`), `show_fps` (`False`), and `background` (black).
- Iterate over `window` or call `window.next_event()`. Match `Event.Redraw`,
  `Event.Key` (press, repeat, release), `Event.Mouse` (canvas pixel coordinates),
  `Event.Resize`, `Event.Focus`, or `Event.Dialog`. Ctrl+C ends the loop.
- On `Event.Redraw`, use `window.size()` for the canvas width and height in
  pixels. Draw into your buffer and call `window.present(pixels)`. Resize the
  buffer when the canvas size changes.
- Pixels are native-endian `0x00RRGGBB` words in row order, top to bottom.
  `rgb(r, g, b)` packs one color. Pass a C-contiguous buffer such as an
  `array("I")`, a `bytearray`, or a NumPy `uint32` array shaped `(height, width)`.
  On supported platforms the bytes are blue, green, red, unused. Pycairo's
  RGB24 and Skia's opaque BGRA8888 surfaces can share this buffer. Flush a
  Cairo surface before presenting it and wait for `present` to return before
  another thread writes to the buffer.
- Call `window.set_continuous(False)` to draw on demand. Call
  `window.request_redraw()` when the next frame is ready to draw.
- Use `window.is_key_down(key)` and `window.mouse_pos()` to poll input state.
- Call `window.text(col, row, text, ...)` to overlay styled text for the next
  frame. `window.cells()` gives the terminal size in text cells.
- Call `window.dialog(message)` for an OK / Cancel dialog and handle its result
  with `Event.Dialog(ok=...)`.
- Use `window.set_scale(scale)` to change the pixel size and
  `window.set_show_fps(show)` to toggle the frame rate counter.

## License

[Apache-2.0](https://github.com/fornwall/kitbuf/blob/main/LICENSE-APACHE) or
[MIT](https://github.com/fornwall/kitbuf/blob/main/LICENSE-MIT), at your option.
