"""Static checks for consumers of the installed wheel."""

import threading
from array import array
from typing import Literal, assert_never, assert_type

from kitbuf import (
    Button,
    Event,
    Keys,
    Mods,
    MouseKind,
    PixelOrder,
    Waker,
    Window,
    WindowEvent,
    rgb,
)


def draw() -> None:
    with Window(scale=2, max_fps=None) as window:
        width, height = window.size
        pixels = array("I", [rgb(12, 34, 56)]) * (width * height)
        for event in window:
            match event:
                case Event.Redraw():
                    window.present(pixels)
                case Event.Resize():
                    assert_type(event.width, int)
                    assert_type(event.height, int)
                case Event.KeyDown():
                    assert_type(event.repeat, bool)
                    assert_type(event.text, str | None)
                    assert_type(event.mods.shift, bool)
                case Event.KeyUp():
                    assert_type(event.key, str)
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
        case Event.KeyDown(repeat=False):
            pass
        case Event.Mouse():
            assert_type(event.kind, MouseKind)
            assert_type(event.button, Button | None)
        case Event.KeyDown() | Event.KeyUp():
            pass
        case Event.Redraw() | Event.Resize() | Event.Focus() | Event.Dialog() | Event.Wake():
            pass
        case _:
            assert_never(event)


def handle_window(window: Window) -> None:
    for event in window:
        handle(event)
    if event := next(window, None):
        handle(event)


def properties(window: Window) -> None:
    assert_type(window.cells, tuple[int, int])
    assert_type(window.mouse_pos, tuple[float, float] | None)
    window.scale += 1
    window.show_fps = not window.show_fps


def present_image(window: Window, image: bytes, order: PixelOrder = "rgba") -> None:
    window.present(image, order=order)


def handle_keys(window: Window, event: WindowEvent) -> None:
    assert_type(Keys.ESCAPE, Literal["escape"])
    assert_type(Keys.SPACE, Literal[" "])
    match event:
        case Event.KeyDown(key=Keys.ESCAPE | Keys.SPACE):
            window.close()
        case _:
            pass
    window.is_key_down(Keys.SHIFT)


def handle_constructed_events() -> None:
    key = Event.KeyDown("c", mods=Mods(ctrl=True))
    assert_type(key, Event.KeyDown)
    assert_type(key.mods.super_key, bool)
    handle(key)
    handle(Event.KeyDown("a", True, "a", Mods(shift=True, super_key=True)))
    handle(Event.KeyUp("a", Mods(shift=True)))
    handle(Event.Mouse("press", 12.5, 3, button="left"))
    handle(Event.Mouse("scroll", 0, 0, 0, 0, None, 0, -1, Mods(alt=True)))
    handle(Event.Resize(80, 24))


def wake_from_thread(window: Window) -> None:
    waker = window.waker()
    assert_type(waker, Waker)
    threading.Thread(target=waker.wake).start()


def invalid_calls(window: Window, key: Event.KeyDown, up: Event.KeyUp) -> None:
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
    # pyrefly: ignore[missing-attribute]
    up.text  # ty: ignore[missing-attribute]
    # pyrefly: ignore[bad-assignment]
    _button: Button = "wheel"  # ty: ignore[invalid-assignment]
    # pyrefly: ignore[bad-argument-count]
    Mods(True)  # ty: ignore[too-many-positional-arguments]
    # pyrefly: ignore[missing-attribute]
    window.is_key_down(Keys.ESC)  # ty: ignore[missing-attribute]
    # pyrefly: ignore[missing-argument]
    Waker()  # ty: ignore[missing-argument]
