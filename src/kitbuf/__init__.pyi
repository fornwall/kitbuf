from collections.abc import Buffer
from types import TracebackType
from typing import ClassVar, Final, Literal, Never, Self, final

from typing_extensions import disjoint_base

__all__ = [
    "Button",
    "Event",
    "Keys",
    "Mods",
    "MouseKind",
    "PixelOrder",
    "UnsupportedTerminalError",
    "Waker",
    "Window",
    "WindowEvent",
    "rgb",
]

type MouseKind = Literal["press", "release", "move", "scroll"]
"""The values of `Event.Mouse.kind`."""

type Button = Literal["left", "middle", "right", "back", "forward"]
"""The values of `Event.Mouse.button`, apart from None."""

type PixelOrder = Literal["bgra", "rgba"]
"""The byte orders of the pixels that `Window.present` accepts."""

class UnsupportedTerminalError(OSError):
    """The terminal lacks a capability required to open a kitbuf window."""

def rgb(r: int, g: int, b: int) -> int:
    """Pack red, green and blue components (each 0–255) into a 0x00RRGGBB pixel.

    A component outside that range raises `ValueError`.
    """

@final
class Mods:
    """Modifier keys held during a key or mouse event.

    Construct one to build events for tests, such as
    `Event.KeyDown("c", mods=Mods(ctrl=True))`. In a `case`, a pattern such as
    `Mods(ctrl=True)` matches whatever other modifiers are also held.
    """

    def __new__(
        cls,
        *,
        shift: bool = False,
        ctrl: bool = False,
        alt: bool = False,
        super_key: bool = False,
    ) -> Self: ...
    @property
    def shift(self) -> bool:
        """Whether Shift is held."""
    @property
    def ctrl(self) -> bool:
        """Whether Control is held."""
    @property
    def alt(self) -> bool:
        """Whether Alt (Option) is held."""
    @property
    def super_key(self) -> bool:
        """Whether Super (Command or Windows) is held."""

@final
class Keys:
    """Names of keys, as key events report them and `Window.is_key_down` accepts them.

    Match `case Event.KeyDown(key=Keys.ESCAPE)` rather than `key="escape"`, so that
    type checkers report a misspelled name. Character keys are named by their
    unshifted, lowercase character, such as `"a"`, and function keys by `"f1"`
    through `"f35"`.
    """

    ENTER: Final = "enter"
    TAB: Final = "tab"
    BACKSPACE: Final = "backspace"
    ESCAPE: Final = "escape"
    UP: Final = "up"
    DOWN: Final = "down"
    LEFT: Final = "left"
    RIGHT: Final = "right"
    HOME: Final = "home"
    END: Final = "end"
    PAGE_UP: Final = "page_up"
    PAGE_DOWN: Final = "page_down"
    INSERT: Final = "insert"
    DELETE: Final = "delete"
    SHIFT: Final = "shift"
    CTRL: Final = "ctrl"
    ALT: Final = "alt"
    SUPER: Final = "super"
    CAPS_LOCK: Final = "caps_lock"
    SPACE: Final = " "

@disjoint_base
class Event:
    """Match the event returned by a window against one of its variants.

    Events compare equal when their variants and fields are equal.
    """

    __hash__: ClassVar[None]  # type: ignore[assignment]

    @final
    class Redraw(Event):
        """On `case Event.Redraw()`, draw and present a frame at the current canvas size."""

        __match_args__ = ()
        def __new__(cls) -> Self: ...

    @final
    class Resize(Event):
        """The canvas changed size. Resize your pixel buffer before the next presentation."""

        __match_args__ = ("width", "height")
        def __new__(cls, width: int, height: int) -> Self: ...
        @property
        def width(self) -> int:
            """New canvas width in pixels."""
        @property
        def height(self) -> int:
            """New canvas height in pixels."""

    @final
    class Focus(Event):
        """The terminal gained or lost focus. Losing focus clears the held keys."""

        __match_args__ = ("focused",)
        def __new__(cls, focused: bool) -> Self: ...
        @property
        def focused(self) -> bool:
            """True when the terminal gained focus."""

    @final
    class Dialog(Event):
        """The user answered the active dialog. Match `case Event.Dialog(ok=True)` for OK."""

        __match_args__ = ("ok",)
        def __new__(cls, ok: bool) -> Self: ...
        @property
        def ok(self) -> bool:
            """True for OK, False for Cancel."""

    @final
    class Wake(Event):
        """Another thread or a signal handler called `Waker.wake`. Several wakes may arrive as one."""

        __match_args__ = ()
        def __new__(cls) -> Self: ...

    @final
    class KeyDown(Event):
        """A key went down or auto-repeats. For example, `case Event.KeyDown(key="q")`.

        Match `repeat=False` to ignore auto-repeat. When constructing one,
        `mods` defaults to `Mods()`.
        """

        __match_args__ = ("key", "repeat", "text", "mods")
        def __new__(
            cls,
            key: str,
            repeat: bool = False,
            text: str | None = None,
            mods: Mods = ...,
        ) -> Self: ...
        @property
        def key(self) -> str:
            """The unshifted key name.

            Character keys use the lowercase character itself, such as `"a"` or
            `" "`. Named keys are listed in `Keys`, such as `Keys.ESCAPE`
            (`"escape"`), and function keys are `"f1"` through `"f35"`. Other
            codes use `"other:<code>"`.
            """
        @property
        def repeat(self) -> bool:
            """True when the key auto-repeats while held, False when it went down."""
        @property
        def text(self) -> str | None:
            """Text produced by this key, when available. Shift+A can produce `"A"`.

            Text typed without a key, as with an input method or an on-screen
            keyboard, comes as one `KeyDown` for each character, without a
            `KeyUp`. Pasted text is ignored.
            """
        @property
        def mods(self) -> Mods:
            """Modifiers held during the event."""

    @final
    class KeyUp(Event):
        """A key went up. For example, `case Event.KeyUp(key=Keys.SHIFT)`.

        When constructing one, `mods` defaults to `Mods()`.
        """

        __match_args__ = ("key", "mods")
        def __new__(cls, key: str, mods: Mods = ...) -> Self: ...
        @property
        def key(self) -> str:
            """The unshifted key name, as for `Event.KeyDown.key`."""
        @property
        def mods(self) -> Mods:
            """Modifiers held during the event."""

    @final
    class Mouse(Event):
        """The pointer moved, a button changed state, or the wheel scrolled.

        When constructing one, `mods` defaults to `Mods()`.
        """

        __match_args__ = ("kind", "x", "y", "col", "row", "button", "dx", "dy", "mods")
        def __new__(
            cls,
            kind: MouseKind,
            x: float,
            y: float,
            col: int = 0,
            row: int = 0,
            button: Button | None = None,
            dx: float = 0.0,
            dy: float = 0.0,
            mods: Mods = ...,
        ) -> Self: ...
        @property
        def kind(self) -> MouseKind:
            """One of `"press"`, `"release"`, `"move"` or `"scroll"`."""
        @property
        def x(self) -> float:
            """Horizontal canvas position in pixels, measured from the left."""
        @property
        def y(self) -> float:
            """Vertical canvas position in pixels, measured from the top."""
        @property
        def col(self) -> int:
            """Zero-based terminal column under the pointer."""
        @property
        def row(self) -> int:
            """Zero-based terminal row under the pointer."""
        @property
        def button(self) -> Button | None:
            """Button pressed or released, or None for motion and scrolling.

            Possible names are `"left"`, `"middle"`, `"right"`, `"back"` and `"forward"`.
            """
        @property
        def dx(self) -> float:
            """Horizontal wheel steps. Negative scrolls left."""
        @property
        def dy(self) -> float:
            """Vertical wheel steps. Negative scrolls up."""
        @property
        def mods(self) -> Mods:
            """Modifiers held during the event."""

type WindowEvent = (
    Event.Redraw
    | Event.Resize
    | Event.KeyDown
    | Event.KeyUp
    | Event.Mouse
    | Event.Focus
    | Event.Dialog
    | Event.Wake
)
"""Any event a window returns.

Annotate event handlers with it rather than `Event`, so that type checkers
know the variants and can confirm a `match` handles them all.
"""

@final
class Window:
    """A full-screen pixel canvas in the terminal.

    Use `with Window(...) as window` to restore the terminal on exit. Iterate over
    the window for input and redraw events. Ctrl+C ends iteration, and a
    terminal failure raises `OSError`. Both close the window. Signal handlers
    run while the window waits. They can use the window, and exceptions they
    raise propagate.
    Opening a window raises `SystemExit` with a diagnostic if the terminal
    lacks usable kitty graphics animation or the kitty keyboard protocol, or
    cannot report its pixel size. Pass `exit_on_unsupported=False` to handle
    those failures as `UnsupportedTerminalError`. A probe that times out
    raises `TimeoutError`.

    `scale` is the canvas pixel size in terminal pixels, at least 1. Larger
    values reduce the number of pixels to draw. `max_fps` limits the frame rate
    (at least 1, or None for no limit). Set `show_fps=True` to display the
    frame rate. Properties of the same names change these two while the window
    is open. `background` is the 0x00RRGGBB color around the canvas, from
    0x000000 to 0xFFFFFF. Values out of range raise `ValueError`.

    Once the window is closed, iteration ends and the other methods and
    properties raise `ValueError`. Call `next(window, None)` for a single event.
    """

    def __new__(
        cls,
        *,
        scale: int = 2,
        max_fps: int | None = 60,
        show_fps: bool = False,
        background: int = 0,
        exit_on_unsupported: bool = True,
    ) -> Self: ...
    def __enter__(self) -> Self: ...
    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc: BaseException | None,
        traceback: TracebackType | None,
        /,
    ) -> None: ...
    def close(self) -> None:
        """Restore the terminal. Calling this again is harmless."""
    def __iter__(self) -> Self: ...
    def __next__(self) -> WindowEvent: ...
    def waker(self) -> Waker:
        """Return a `Waker` with which other threads can end the window's wait for events.

        Call it before the event loop. While the window waits, a call from
        another thread to its methods raises `RuntimeError`.
        """
    @property
    def size(self) -> tuple[int, int]:
        """The canvas width and height in pixels."""
    @property
    def cells(self) -> tuple[int, int]:
        """The terminal width and height in text cells."""
    def present(self, pixels: Buffer, *, order: PixelOrder = "bgra") -> None:
        """Show a full frame from a C-contiguous buffer, in row order from the top left.

        Call it on `Event.Redraw`. At other times, it first waits for the frame
        rate limit and for the terminal to catch up with earlier frames. If input
        or a wake ends that wait, the frame is skipped and a redraw requested.

        Pass native-endian uint32 pixels shaped `(height, width)` or
        `(width * height,)`. Byte buffers can be flat or shaped
        `(height, width * 4)` or `(height, width, 4)`. Wait for this call to
        return before another thread writes to the buffer.

        `order` tells how each pixel's four bytes hold its color:

        - `"bgra"` (the default): native-endian 0x00RRGGBB words, as `rgb`
          makes them. On supported platforms these are the bytes blue, green,
          red and unused, as in Pycairo's RGB24 and Skia's BGRA8888 surfaces.
        - `"rgba"`: the bytes red, green, blue and alpha, as in Matplotlib's
          `buffer_rgba()` and NumPy arrays of RGBA images from Pillow or
          imageio. Convert images with three channels first. Alpha is ignored.

        Raises `TypeError` for other element types or byte orders, `BufferError`
        for a buffer that is not C-contiguous, and `ValueError` when the shape
        or size does not match the canvas or `order` is unknown.
        """
    def text(
        self,
        col: int,
        row: int,
        text: str,
        *,
        fg: int | None = None,
        bg: int | None = None,
        bold: bool = False,
        dim: bool = False,
        italic: bool = False,
        underline: bool = False,
        reverse: bool = False,
    ) -> None:
        """Overlay styled text for the next frame, starting at a zero-based cell.

        Draw the text before each `present` that should show it. Each character
        takes one cell, and the text is clipped at the grid edges. Colors are
        0x00RRGGBB values from 0x000000 to 0xFFFFFF.
        """
    def dialog(self, message: str) -> None:
        """Show an OK / Cancel dialog. It consumes key and mouse input until answered with `Event.Dialog`."""
    def request_redraw(self) -> None:
        """Request an `Event.Redraw`, to show a change or the next frame of an animation.

        Call it on each redraw to animate. The window requests one itself when
        it opens and after a resize.
        """
    @property
    def scale(self) -> int:
        """The canvas pixel size in terminal pixels.

        Setting it resizes the canvas. A change in canvas dimensions produces an
        `Event.Resize`.
        """
    @scale.setter
    def scale(self, scale: int) -> None: ...
    @property
    def show_fps(self) -> bool:
        """Whether the frame rate counter shows in the lower right corner."""
    @show_fps.setter
    def show_fps(self, show_fps: bool) -> None: ...
    @property
    def mouse_pos(self) -> tuple[float, float] | None:
        """The latest pointer position in canvas pixels, or None before the first mouse event."""
    def is_key_down(self, key: str) -> bool:
        """Return whether a key is held. Pass a name from `Event.KeyDown.key`.

        Pass a character such as `"a"` or a name such as `Keys.SHIFT`. An
        unknown name, including an uppercase character, raises `ValueError`.
        """

@final
class Waker:
    """Wakes a window from another thread, so that its event loop gets `Event.Wake`.

    `Window.waker` makes one, and any number of threads can share it. To pass
    data to the window's thread, put it on a `queue.Queue` before calling
    `wake`, and drain the queue on `Event.Wake`.
    """

    def __new__(cls, _unconstructible: Never) -> Never: ...
    def wake(self) -> None:
        """Make the window return `Event.Wake` next, as soon as it would return input.

        Neither the frame rate limit nor a slow terminal holds the event back.
        It requests no frame: on `Event.Wake`, call `Window.request_redraw` to
        draw one. Several wakes before the window sees them arrive as one.
        After the window has closed, this does nothing. It never blocks.
        """
