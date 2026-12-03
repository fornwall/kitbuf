"""A full-screen pixel canvas in the terminal."""

from ._kitbuf import Event, Mods, UnsupportedTerminalError, Window, rgb

__all__ = [
    "Button",
    "Event",
    "KeyState",
    "Mods",
    "MouseKind",
    "PixelOrder",
    "UnsupportedTerminalError",
    "Window",
    "WindowEvent",
    "rgb",
]

# Type checkers read the aliases from __init__.pyi. These definitions let
# programs import them too. Python evaluates an alias only when asked for its
# value, so typing, which takes several times as long to import as kitbuf,
# loads only then. Keep them in step with __init__.pyi. Linters that read the
# strings as forward references report them as undefined names.
# ruff: noqa: F821
type KeyState = __import__("typing").Literal["press", "repeat", "release"]
type MouseKind = __import__("typing").Literal["press", "release", "move", "scroll"]
type Button = __import__("typing").Literal["left", "middle", "right", "back", "forward"]
type PixelOrder = __import__("typing").Literal["bgra", "rgba"]
type WindowEvent = (
    Event.Redraw | Event.Resize | Event.Key | Event.Mouse | Event.Focus | Event.Dialog
)
