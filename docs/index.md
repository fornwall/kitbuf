# Draw your first frame

kitbuf gives Python programs a full-screen pixel canvas in the terminal.
Run it on Unix with Python 3.13 or later in a terminal that supports kitty
graphics animation, such as Ghostty, kitty or Rex.

```sh
python -m pip install kitbuf
```

Save this as `canvas.py` and run `python canvas.py`. Press Space to switch
colors and Q to quit.

```python
from array import array

from kitbuf import Event, Window, rgb

color = rgb(30, 65, 110)
alternate = rgb(35, 105, 75)

with Window(continuous=False) as window:
    for event in window:
        match event:
            case Event.Key(key="q", state="press"):
                break
            case Event.Key(key=" ", state="press"):
                color, alternate = alternate, color
                window.request_redraw()
            case Event.Redraw():
                width, height = window.size()
                pixels = array("I", [color]) * (width * height)
                window.text(1, 1, "Space changes color. Q quits.", bold=True)
                window.present(pixels)
```

The window requests a redraw on startup and after a resize. Read `size()` at
redraw time so the buffer always fits. Each pixel is a native-endian
`0x00RRGGBB` word, with rows ordered from the top left. Text coordinates are
terminal cells. Submit the text again for each frame that should display it.

For animation, open the window with the default `continuous=True` and update
your drawing on each redraw. The complete Matplotlib demo connects mouse
events to sliders and buttons. [Matplotlib example](https://github.com/fornwall/kitbuf/blob/main/matplotlib-example.py)

For buffer shapes, window options, event fields and dialogs, see the
[Python API reference](api.md).
