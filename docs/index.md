# Draw your first frame

kitbuf gives Python programs a full-screen pixel canvas in the terminal.
Run it on Unix in a terminal that supports kitty graphics animation and the
kitty keyboard protocol, such as Ghostty, kitty or Rex.

Save this as `canvas.py` and run `chmod +x canvas.py && ./canvas.py` with
[uv](https://docs.astral.sh/uv/) installed. uv reads the block at the top of
the script and fetches kitbuf, and Python 3.13 or later if needed. Press Space
to switch colors and Q to quit.

```python
#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.13"
# dependencies = ["kitbuf==0.10.0"]
# ///

from array import array

from kitbuf import Event, Window, rgb

color = rgb(30, 65, 110)
alternate = rgb(35, 105, 75)

with Window() as window:
    for event in window:
        match event:
            case Event.KeyDown(key="q"):
                break
            case Event.KeyDown(key=" "):
                color, alternate = alternate, color
                window.request_redraw()
            case Event.Redraw():
                width, height = window.size
                pixels = array("I", [color]) * (width * height)
                window.text(1, 1, "Space changes color. Q quits.", bold=True)
                window.present(pixels)
```

The window requests a redraw on startup and after a resize. Read `size` at
redraw time so the buffer always fits. Each pixel is a native-endian
`0x00RRGGBB` word, with rows ordered from the top left. Text coordinates are
terminal cells. Submit the text again for each frame that should display it.

For animation, update your drawing and call `window.request_redraw()` on each
redraw. The complete Matplotlib demo connects mouse events to sliders and
buttons. [Matplotlib example](https://github.com/fornwall/kitbuf/blob/main/matplotlib-example.py)

For buffer shapes, window options, event fields and dialogs, see the
[Python API reference](api.md).
