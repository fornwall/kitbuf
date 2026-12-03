"""A full-screen pixel canvas in the terminal."""

from ._kitbuf import Event, Mods, UnsupportedTerminalError, Window, rgb

__all__ = [
    "Button",
    "Event",
    "KeyState",
    "Mods",
    "MouseKind",
    "UnsupportedTerminalError",
    "Window",
    "WindowEvent",
    "rgb",
]


def __getattr__(name):
    # Importing typing takes several times as long as kitbuf, so the type
    # aliases are defined on first use. Keep them in step with __init__.pyi.
    if name not in {"Button", "KeyState", "MouseKind", "WindowEvent"}:
        raise AttributeError(f"module {__name__!r} has no attribute {name!r}")
    from typing import Literal

    type KeyState = Literal["press", "repeat", "release"]
    type MouseKind = Literal["press", "release", "move", "scroll"]
    type Button = Literal["left", "middle", "right", "back", "forward"]
    type WindowEvent = (
        Event.Redraw | Event.Resize | Event.Key | Event.Mouse | Event.Focus | Event.Dialog
    )
    aliases = {alias.__name__: alias for alias in (KeyState, MouseKind, Button, WindowEvent)}
    globals().update(aliases)
    return aliases[name]
