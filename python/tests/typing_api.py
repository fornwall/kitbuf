"""Static checks for consumers of the installed wheel."""

from array import array
from typing import Literal, assert_never, assert_type

from kitbuf import Event, Window, rgb


def draw() -> None:
    with Window(scale=2, continuous=False) as window:
        width, height = window.size()
        pixels = array("I", [rgb(12, 34, 56)]) * (width * height)
        for event in window:
            match event:
                case Event.Redraw():
                    window.present(pixels)
                case Event.Resize():
                    assert_type(event.width, int)
                    assert_type(event.height, int)
                case Event.Key():
                    assert_type(event.state, Literal["press", "repeat", "release"])
                    assert_type(event.text, str | None)
                    assert_type(event.mods.shift, bool)
                case Event.Mouse():
                    assert_type(event.kind, Literal["press", "release", "move", "scroll"])
                    assert_type(
                        event.button, Literal["left", "middle", "right", "back", "forward"] | None
                    )
                    assert_type(event.x, float)
                case Event.Focus():
                    assert_type(event.focused, bool)
                case Event.Dialog():
                    assert_type(event.ok, bool)
                case _:
                    assert_never(event)


def invalid_calls(window: Window, key: Event.Key) -> None:
    # Each ignore must suppress an error in both checkers.
    # pyrefly: ignore[bad-argument-type]
    window.present([1, 2, 3])  # ty: ignore[invalid-argument-type]
    # pyrefly: ignore[bad-argument-type]
    window.set_scale("two")  # ty: ignore[invalid-argument-type]
    # pyrefly: ignore[missing-attribute]
    key.button  # ty: ignore[missing-attribute]
