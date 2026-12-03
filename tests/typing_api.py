"""Static checks for consumers of the installed wheel."""

from array import array
from typing import Literal, assert_never, assert_type

from kitbuf import (
    Button,
    Event,
    KeyState,
    MouseKind,
    PixelOrder,
    Window,
    WindowEvent,
    rgb,
)


def draw() -> None:
    with Window(scale=2, max_fps=None, continuous=False) as window:
        width, height = window.size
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
                case Event.Wake():
                    pass
                case _:
                    assert_never(event)


def handle(event: WindowEvent) -> None:
    match event:
        case Event.Key():
            assert_type(event.state, KeyState)
        case Event.Mouse():
            assert_type(event.kind, MouseKind)
            assert_type(event.button, Button | None)
        case Event.Redraw() | Event.Resize() | Event.Focus() | Event.Dialog() | Event.Wake():
            pass
        case _:
            assert_never(event)


def handle_window(window: Window) -> None:
    for event in window:
        handle(event)
    if event := window.next_event():
        handle(event)


def properties(window: Window) -> None:
    assert_type(window.cells, tuple[int, int])
    assert_type(window.mouse_pos, tuple[float, float] | None)
    window.scale += 1
    window.continuous = not window.continuous
    window.show_fps = not window.show_fps


def present_image(window: Window, image: bytes, order: PixelOrder = "rgba") -> None:
    window.present(image, order=order)


def invalid_calls(window: Window, key: Event.Key) -> None:
    # Each ignore must suppress an error in both checkers.
    # pyrefly: ignore[bad-argument-type]
    window.present([1, 2, 3])  # ty: ignore[invalid-argument-type]
    # pyrefly: ignore[bad-argument-type]
    window.present(b"", order="argb")  # ty: ignore[invalid-argument-type]
    # pyrefly: ignore[bad-argument-type]
    window.scale = "two"  # ty: ignore[invalid-assignment]
    # pyrefly: ignore[read-only]
    window.size = (1, 1)  # ty: ignore[invalid-assignment]
    # pyrefly: ignore[missing-attribute]
    key.button  # ty: ignore[missing-attribute]
    # pyrefly: ignore[bad-assignment]
    _button: Button = "wheel"  # ty: ignore[invalid-assignment]
