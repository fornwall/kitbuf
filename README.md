# kitbuf

[![PyPI](https://img.shields.io/pypi/v/kitbuf.svg)](https://pypi.org/project/kitbuf/)
[![Read the Docs](https://app.readthedocs.org/projects/kitbuf/badge/?version=stable)](https://kitbuf.readthedocs.io/en/stable/)

Python package for drawing to a full-screen pixel canvas in the terminal using the
[kitty graphics protocol](https://sw.kovidgoyal.net/kitty/graphics-protocol/).

kitbuf provides keyboard and mouse input with pixel coordinates, resize events,
text overlays, and an OK / Cancel dialog. It uses the terminal's input and output
streams, so it works over SSH.

Unix only. Requires a terminal that supports kitty graphics animation and the
kitty keyboard protocol, such as Ghostty, kitty or Rex. Opening a window in an
unsupported terminal raises `kitbuf.UnsupportedTerminalError`, a subclass of
`OSError`.

Wheels are available for standard CPython 3.13+ and free-threaded CPython 3.14+ on
Linux (x86-64 and AArch64) and macOS (Apple Silicon).

```sh
python -m pip install kitbuf
```

A [Rust crate](https://github.com/fornwall/kitbuf/tree/main/rust) provides
the functionality for Rust applications.

## Example

![Launching the demo in kitty and dragging the Frequency and Harmonic sliders as the waves move.](https://raw.githubusercontent.com/fornwall/kitbuf/main/docs/harmonic-playground.gif)

Run `./matplotlib-example.py` with [uv](https://docs.astral.sh/uv/) installed for an
interactive demo.

[Download the script](https://raw.githubusercontent.com/fornwall/kitbuf/main/matplotlib-example.py)
or inspect it below:

```python
#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.13"
# dependencies = ["kitbuf==0.6.0", "matplotlib>=3.10.7,<4", "numpy>=2.3.3,<3"]
# ///

from math import tau
from time import monotonic

import numpy as np
from matplotlib.backend_bases import MouseButton, MouseEvent
from matplotlib.backends.backend_agg import FigureCanvasAgg
from matplotlib.figure import Figure
from matplotlib.widgets import Button, Slider

from kitbuf import Event, Window

try:
    from kitbuf import UnsupportedTerminalError
except ImportError:  # The published 0.6.0 wheel reports startup failures as OSError.
    UnsupportedTerminalError = OSError

BACKGROUND = 0x080F21
FOREGROUND = "#dcf4ff"
MUTED = "#aabbd0"
PANEL = "#11203a"
COLORS = ("#40e5d9", "#ff738c", "#9292ff")


class WaveDemo:
    def __init__(self):
        self.paused = False
        self.phase = 0.0
        self.x = np.linspace(0, 2 * tau, 1000)
        self.figure = Figure(dpi=96, facecolor=f"#{BACKGROUND:06x}")
        self.canvas = FigureCanvasAgg(self.figure)
        self.axes = self.figure.add_axes((0.09, 0.42, 0.86, 0.45), facecolor=PANEL)
        self.axes.set(xlim=(0, 2 * tau), ylim=(-3.2, 3.2))
        self.axes.set_title("Harmonic playground", color=FOREGROUND, weight="bold")
        self.axes.set_xlabel("Position", color=MUTED)
        self.axes.set_ylabel("Amplitude", color=MUTED)
        self.axes.tick_params(colors=MUTED, labelsize=9)
        for spine in self.axes.spines.values():
            spine.set_color("#334660")
        self.axes.grid(alpha=0.12, color=MUTED)

        self.lines = []
        for label, color, width in zip(
            ("Fundamental", "Harmonic", "Sum"), COLORS, (1.2, 1.2, 2.5)
        ):
            (line,) = self.axes.plot(
                self.x, np.zeros_like(self.x), color=color, lw=width, label=label
            )
            self.lines.append(line)
        self.axes.legend(
            loc="upper right",
            ncols=3,
            fontsize=8,
            facecolor=PANEL,
            edgecolor="none",
            labelcolor=FOREGROUND,
        )

        self.frequency = self.slider("Frequency", 0.28, 0.25, 3.0, 1.0, COLORS[0])
        self.amplitude = self.slider("Amplitude", 0.22, 0.1, 1.5, 1.0, COLORS[1])
        self.harmonic = self.slider("Harmonic", 0.16, 0.0, 1.0, 0.35, COLORS[2])
        self.pause_button = self.button("Pause", 0.58, self.toggle_pause)
        self.reset_button = self.button("Reset", 0.78, self.reset)
        self.canvas.mpl_connect("scroll_event", self.scroll)

    def slider(self, label, bottom, low, high, initial, color):
        axes = self.figure.add_axes((0.22, bottom, 0.62, 0.025))
        slider = Slider(
            axes,
            label,
            low,
            high,
            valinit=initial,
            valfmt="%.2f",
            color=color,
            track_color=PANEL,
        )
        slider.drawon = False  # The window redraws after input.
        slider.label.set_color(FOREGROUND)
        slider.valtext.set_color(FOREGROUND)
        return slider

    def button(self, label, left, callback):
        axes = self.figure.add_axes((left, 0.08, 0.16, 0.05))
        button = Button(axes, label, color=PANEL, hovercolor="#263a59")
        button.drawon = False
        button.label.set_color(FOREGROUND)
        button.on_clicked(callback)
        return button

    def toggle_pause(self, event=None):
        self.paused = not self.paused
        self.pause_button.label.set_text("Play" if self.paused else "Pause")

    def reset(self, event=None):
        self.phase = 0.0
        for slider in (self.frequency, self.amplitude, self.harmonic):
            slider.reset()

    def scroll(self, event):
        if event.inaxes is self.axes:
            slider = self.frequency
            slider.set_val(np.clip(slider.val + event.step * 0.1, slider.valmin, slider.valmax))

    def mouse(self, kind, button, x, y, dy=0):
        name = {
            "press": "button_press_event",
            "release": "button_release_event",
            "move": "motion_notify_event",
            "scroll": "scroll_event",
        }[kind]
        buttons = {
            "left": MouseButton.LEFT,
            "middle": MouseButton.MIDDLE,
            "right": MouseButton.RIGHT,
        }
        # Matplotlib measures y from the bottom of the canvas.
        _, height = self.canvas.get_width_height()
        event = MouseEvent(
            name, self.canvas, x, height - 1 - y, button=buttons.get(button), step=-dy
        )
        self.canvas.callbacks.process(name, event)

    def draw(self, width, height):
        if self.canvas.get_width_height() != (width, height):
            self.figure.set_size_inches(width / self.figure.dpi, height / self.figure.dpi)
        angle = self.frequency.val * self.x - self.phase
        fundamental = self.amplitude.val * np.sin(angle)
        harmonic = self.amplitude.val * self.harmonic.val * np.sin(2 * angle)
        for line, values in zip(self.lines, (fundamental, harmonic, fundamental + harmonic)):
            line.set_ydata(values)
        self.canvas.draw()
        return self.canvas.buffer_rgba()


def main():
    try:
        window = Window(scale=1, max_fps=30, background=BACKGROUND)
    except UnsupportedTerminalError as error:
        raise SystemExit(str(error)) from None

    with window:
        demo = WaveDemo()
        previous = monotonic()
        for event in window:
            now = monotonic()
            if not demo.paused:
                demo.phase = (demo.phase + (now - previous) * 2) % tau
            previous = now

            match event:
                case Event.KeyDown(key="escape" | "q"):
                    break
                case Event.KeyDown(key=" ", repeat=False):
                    demo.toggle_pause()
                case Event.KeyDown(key="r"):
                    demo.reset()
                case Event.Mouse() as mouse:
                    demo.mouse(mouse.kind, mouse.button, mouse.x, mouse.y, mouse.dy)
                case Event.Focus(focused=False):
                    demo.mouse("release", "left", 0, 0)
                case Event.Redraw():
                    _, rows = window.cells
                    status = "Paused" if demo.paused else "Playing"
                    window.text(1, 0, "KITBUF + MATPLOTLIB", fg=0xDCF4FF, bold=True)
                    window.text(
                        1,
                        rows - 1,
                        f"{status}   Space: play/pause   R: reset   Q: quit",
                        fg=0xAABBD0,
                    )
                    window.present(demo.draw(*window.size), order="rgba")
                    if not demo.paused:
                        window.request_redraw()  # Animate.
                    continue
                case _:
                    continue
            window.request_redraw()  # Show the input.


if __name__ == "__main__":
    main()
```

## API

- Use `with Window(...) as window` to enter the alternate screen and restore the
  terminal on exit. Options include `scale` (default 2), `max_fps` (60, or
  `None` for no limit), `show_fps` (`False`), and `background` (black). Out
  of range values raise `ValueError`.
- Iterate over `window`, or call `next(window, None)` for a single event.
  Match `Event.Redraw`, `Event.KeyDown` (a press, or an auto-repeat with
  `repeat=True`), `Event.KeyUp`, `Event.Mouse` (canvas pixel coordinates),
  `Event.Resize`, `Event.Focus`, `Event.Dialog`, or `Event.Wake` (woken by
  another thread). Ctrl+C ends the loop.
  A terminal failure raises `OSError`.
  Annotate event handlers with `WindowEvent`, the union of these variants, so
  type checkers can confirm that a `match` covers them all. `MouseKind` and
  `Button` name the string values of event fields.
- Key and mouse events carry the held modifiers as `Mods` (`shift`, `ctrl`,
  `alt` and `super_key`). A pattern such as `mods=Mods(ctrl=True)` matches
  whatever other modifiers are also held, so put a case for Ctrl+Shift before
  one for Ctrl. To test a handler, construct the events it receives, such as
  `Event.KeyDown("c", mods=Mods(ctrl=True))` or
  `Event.Mouse("press", 10, 20, button="left")`. Events and modifiers compare
  equal by value and print as such constructor calls.
- Key events name a character key by its lowercase character, such as `"a"`,
  and function keys `"f1"` to `"f35"`. `Keys` holds the other names. Match
  `case Event.KeyDown(key=Keys.ESCAPE)` so that type checkers catch a
  misspelled name.
- On `Event.Redraw`, use `window.size` for the canvas width and height in
  pixels. Draw into your buffer and call `window.present(pixels)`. Resize the
  buffer when the canvas size changes.
- Pixels are native-endian `0x00RRGGBB` words in row order, top to bottom.
  `rgb(r, g, b)` packs one color. Pass a C-contiguous buffer such as an
  `array("I")`, a `bytearray`, or a NumPy `uint32` array shaped `(height, width)`.
  On supported platforms the bytes are blue, green, red, unused. Pycairo's
  RGB24 and Skia's opaque BGRA8888 surfaces can share this buffer. Flush a
  Cairo surface before presenting it and wait for `present` to return before
  another thread writes to the buffer.
- For the bytes red, green, blue, alpha, as in Matplotlib's `buffer_rgba()`
  and NumPy arrays of Pillow or imageio images, call
  `window.present(pixels, order="rgba")`. Alpha is ignored.
- `Event.Redraw` comes when the window opens, after a resize, and after
  `window.request_redraw()`. Call it on each redraw to animate, or after
  input that changes the picture.
- To hand work from other threads to the event loop, get
  `waker = window.waker()` before the loop. A thread puts its result on a
  `queue.Queue` and calls `waker.wake()`, and the loop drains the queue on
  `Event.Wake`. While the window waits, other threads can't call its
  methods, but they can wake it.
- Use `window.is_key_down(key)` and `window.mouse_pos` to poll input state.
- Call `window.text(col, row, text, ...)` to overlay styled text for the next
  frame. `window.cells` gives the terminal size in text cells.
- Call `window.dialog(message)` for an OK / Cancel dialog and handle its result
  with `Event.Dialog(ok=...)`.
- Set `window.scale` to change the pixel size and `window.show_fps` to toggle
  the frame rate counter.

## License

[Apache-2.0](https://github.com/fornwall/kitbuf/blob/main/LICENSE-APACHE) or
[MIT](https://github.com/fornwall/kitbuf/blob/main/LICENSE-MIT).
