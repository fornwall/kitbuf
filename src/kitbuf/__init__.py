"""A full-screen pixel canvas in the terminal."""

from ._kitbuf import Event, Mods, UnsupportedTerminalError, Waker, Window, rgb

__all__ = [
    "Button",
    "Event",
    "KeyState",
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

# Type checkers read the aliases from __init__.pyi. These definitions let
# programs import them too. Python evaluates an alias only when asked for its
# value, so typing, which takes several times as long to import as kitbuf,
# loads only then. They are made in a function so that documentation tools,
# which see plain names here, show the aliases from __init__.pyi. Keep the two
# in step. Linters that read the strings as forward references report them
# as undefined names.
# ruff: noqa: F821
def _type_aliases():
    type KeyState = __import__("typing").Literal["press", "repeat", "release"]
    type MouseKind = __import__("typing").Literal["press", "release", "move", "scroll"]
    type Button = __import__("typing").Literal["left", "middle", "right", "back", "forward"]
    type PixelOrder = __import__("typing").Literal["bgra", "rgba"]
    type WindowEvent = (
        Event.Redraw
        | Event.Resize
        | Event.Key
        | Event.Mouse
        | Event.Focus
        | Event.Dialog
        | Event.Wake
    )
    return KeyState, MouseKind, Button, PixelOrder, WindowEvent


KeyState, MouseKind, Button, PixelOrder, WindowEvent = _type_aliases()


# A plain class, as importing enum would take longer than importing kitbuf.
# Keep the names in step with __init__.pyi and NAMED_KEYS in src/events.rs.
class Keys:
    """Names of keys, as `Event.Key.key` reports them and `Window.is_key_down` accepts them.

    Match `case Event.Key(key=Keys.ESCAPE)` rather than `key="escape"`, so that
    type checkers report a misspelled name. Character keys are named by their
    unshifted, lowercase character, such as `"a"`, and function keys by `"f1"`
    through `"f35"`.
    """

    ENTER = "enter"
    TAB = "tab"
    BACKSPACE = "backspace"
    ESCAPE = "escape"
    UP = "up"
    DOWN = "down"
    LEFT = "left"
    RIGHT = "right"
    HOME = "home"
    END = "end"
    PAGE_UP = "page_up"
    PAGE_DOWN = "page_down"
    INSERT = "insert"
    DELETE = "delete"
    SHIFT = "shift"
    CTRL = "ctrl"
    ALT = "alt"
    SUPER = "super"
    CAPS_LOCK = "caps_lock"
    SPACE = " "
