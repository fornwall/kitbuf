import ast
import ctypes
import inspect
import re
import signal
import subprocess
import sys
import unittest
from array import array
from importlib.resources import files
from textwrap import dedent
from typing import get_args

import fake_terminal
import kitbuf

# A child's preamble: its own pty as the controlling terminal, with the
# startup queries answered in advance as a terminal with kitty graphics would.
PTY_TERMINAL = dedent(r"""
    import fcntl, os, pty, struct, termios, tty
    import kitbuf

    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("4H", 24, 80, 160, 96))
    tty.setraw(slave)
    device_attributes = b"\x1b[?62;22c"
    graphics_ok = b"\x1b_Gi=1801650174;OK\x1b\\"  # For the probe image.
    modes = b"\x1b[?1016;2$y\x1b[?2048;2$y"
    keyboard = b"\x1b[?0u"
    os.write(master, graphics_ok * 2 + modes + keyboard + device_attributes)
""")


def run_child(test, probe, *, exit_message=None):
    result = subprocess.run(
        [sys.executable, "-Ic", probe],
        start_new_session=True,
        capture_output=True,
        text=True,
        timeout=10,
    )
    test.assertEqual(result.returncode, 0 if exit_message is None else 1, result.stderr)
    if exit_message is not None:
        test.assertEqual(result.stderr, exit_message + "\n")
    return result.stdout


class PackageTests(unittest.TestCase):
    def test_installs_type_information(self):
        package = files(kitbuf)
        self.assertTrue(package.joinpath("py.typed").is_file())
        self.assertTrue(package.joinpath("__init__.pyi").is_file())

    def test_type_aliases(self):
        def aliases(name):
            tree = ast.parse(files(kitbuf).joinpath(name).read_text())
            # The runtime aliases import typing only when evaluated.
            return {
                node.name.id: ast.unparse(node.value).replace("__import__('typing').", "")
                for node in ast.walk(tree)
                if isinstance(node, ast.TypeAlias)
            }

        # The aliases are written twice: for runtime use and in the stub.
        runtime = aliases("__init__.py")
        self.assertEqual(runtime, aliases("__init__.pyi"))
        for name in runtime:
            self.assertIn(name, kitbuf.__all__)
            alias = getattr(kitbuf, name)
            self.assertEqual((alias.__name__, alias.__module__), (name, "kitbuf"))
            self.assertTrue(get_args(alias.__value__))
        variants = {value for value in vars(kitbuf.Event).values() if isinstance(value, type)}
        self.assertEqual(set(get_args(kitbuf.WindowEvent.__value__)), variants)
        # Importing them does not import typing or enum, which are slow to import.
        probe = "import sys; from kitbuf import *; assert not {'enum', 'typing'} & set(sys.modules)"
        subprocess.run([sys.executable, "-Ic", probe], check=True)

    def test_keys(self):
        tree = ast.parse(files(kitbuf).joinpath("__init__.pyi").read_text())
        classes = {node.name: node for node in tree.body if isinstance(node, ast.ClassDef)}
        stub = {
            node.target.id: ast.literal_eval(node.value)
            for node in classes["Keys"].body
            if isinstance(node, ast.AnnAssign)
        }
        # The names are written twice: for runtime use and in the stub.
        runtime = {name: value for name, value in vars(kitbuf.Keys).items() if name.isupper()}
        self.assertEqual(runtime, stub)
        self.assertEqual((len(runtime), runtime["ESCAPE"], runtime["SPACE"]), (20, "escape", " "))
        self.assertIn("Keys", kitbuf.__all__)

    def test_docstrings(self):
        # The API reference shows the stub's docstrings and help() the runtime
        # ones, written as doc comments in src/*.rs. Keep them the same.
        def compare(nodes, owner, prefix=""):
            count = 0
            for node in nodes:
                if not isinstance(node, (ast.ClassDef, ast.FunctionDef)) or any(
                    isinstance(decorator, ast.Attribute) and decorator.attr == "setter"
                    for decorator in node.decorator_list
                ):
                    continue
                name = prefix + node.name
                expected = ast.get_docstring(node)
                if expected is None and not isinstance(node, ast.ClassDef):
                    continue
                value = vars(owner)[node.name] if isinstance(owner, type) else getattr(owner, node.name)
                if expected is not None:
                    with self.subTest(name):
                        self.assertEqual(value.__doc__ and inspect.cleandoc(value.__doc__), expected)
                    count += 1
                if isinstance(node, ast.ClassDef):
                    count += compare(node.body, value, name + ".")
            return count

        tree = ast.parse(files(kitbuf).joinpath("__init__.pyi").read_text())
        self.assertGreater(compare(tree.body, kitbuf), 40)

    def test_unsupported_terminal(self):
        self.assertTrue(issubclass(kitbuf.UnsupportedTerminalError, OSError))
        # Give the child its own tty. Answer device attributes, and either
        # ignore graphics or support them without the kitty keyboard protocol.
        # Escapes in the child's bytes literal.
        graphics_ok = r"\x1b_Gi=1801650174;OK\x1b\\"
        cases = {
            "": "terminal does not support the kitty graphics protocol",
            graphics_ok * 2: "terminal does not support the kitty keyboard protocol",
        }
        for replies, message in cases.items():
            probe = dedent(rf"""
                import fcntl, os, pty, termios, tty
                import kitbuf

                master, slave = pty.openpty()
                fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
                tty.setraw(slave)
                os.write(master, b"{replies}\x1b[?1;2c")
            """)
            with self.subTest(message):
                # Only the exit diagnostic gets a prefix, not the exception.
                exit_message = "Error: " + message
                self.assertEqual(run_child(self, probe + "kitbuf.Window()", exit_message=exit_message), "")
                # The probe runs in the alternate screen, so that a terminal
                # printing the queries it does not understand shows nothing.
                recover = dedent(r"""
                    try:
                        kitbuf.Window(exit_on_unsupported=False)
                    except kitbuf.UnsupportedTerminalError as error:
                        print(error)
                    output = b""
                    while not output.endswith(b"\x1b[?1049l"):
                        output += os.read(master, 4096)
                    assert output.startswith(b"\x1b[?1049h"), output
                """)
                self.assertEqual(run_child(self, probe + recover), message + "\n")

    def test_signal_handlers_run_while_waiting(self):
        # An alarm every 10 ms runs a handler while present waits for the
        # frame rate limit, and then one that raises while the window waits
        # for input.
        probe = PTY_TERMINAL + dedent(r"""
            import signal

            class Stop(Exception):
                pass

            def stop(signum, frame):
                signal.setitimer(signal.ITIMER_REAL, 0)
                # Answer the query sent on close.
                os.write(master, device_attributes)
                raise Stop

            calls = 0

            def count(signum, frame):
                global calls
                calls += 1

            signal.signal(signal.SIGALRM, count)
            signal.setitimer(signal.ITIMER_REAL, 0.01, 0.01)
            try:
                with kitbuf.Window(max_fps=5) as window:
                    next(window)
                    width, height = window.size
                    pixels = bytes(4 * width * height)
                    window.present(pixels)
                    before = calls
                    window.present(pixels)
                    assert calls - before > 1, f"{calls - before} calls while presenting"
                    signal.signal(signal.SIGALRM, stop)
                    for event in window:
                        print(event)
            except Stop:
                print("stopped")
            output = b""
            while b"\x1b[?1049l" not in output:
                output += os.read(master, 4096)
            print("restored")
        """)
        self.assertEqual(run_child(self, probe), "stopped\nrestored\n")

    def test_terminal_failure_raises(self):
        # Closing the terminal side of the pty makes reads fail. It also sends
        # SIGHUP, which a program that keeps running after a hangup ignores.
        probe = PTY_TERMINAL + dedent(r"""
            import signal

            signal.signal(signal.SIGHUP, signal.SIG_IGN)
            with kitbuf.Window() as window:
                assert isinstance(next(window), kitbuf.Event.Redraw)
                os.close(master)
                try:
                    next(window)
                except OSError as error:
                    print(error)
                print(next(window, None))
                try:
                    window.request_redraw()
                except ValueError as error:
                    print(error)
        """)
        self.assertEqual(run_child(self, probe), "unexpected end of file\nNone\nwindow is closed\n")

    def test_waker(self):
        # Another thread or a signal handler ends an idle window's wait for
        # input. Threads may wake it at once, and the wakes may arrive as one.
        # A wake requests no frame, but request_redraw does.
        probe = PTY_TERMINAL + dedent(r"""
            import signal, threading

            with kitbuf.Window() as window:
                assert isinstance(next(window), kitbuf.Event.Redraw)
                waker = window.waker()
                threading.Timer(0.05, waker.wake).start()
                print(next(window))
                window.request_redraw()
                print(next(window))

                signal.signal(signal.SIGALRM, lambda signum, frame: waker.wake())
                signal.setitimer(signal.ITIMER_REAL, 0.05)
                print(next(window))

                def wake_often():
                    for _ in range(1000):
                        waker.wake()

                threads = [threading.Thread(target=wake_often) for _ in range(4)]
                for thread in threads:
                    thread.start()
                print(next(window))
                for thread in threads:
                    thread.join()
                # Answer the query sent on close.
                os.write(master, device_attributes)
            waker.wake()
            print("woken after close")
        """)
        expected = "Event.Wake()\nEvent.Redraw()\n" + "Event.Wake()\n" * 2 + "woken after close\n"
        self.assertEqual(run_child(self, probe), expected)

    def test_calls_from_another_thread(self):
        # While the window waits, a call from another thread tells what to do instead.
        probe = PTY_TERMINAL + dedent(r"""
            import select, threading, time

            def call():
                # Once the window has read this byte, which makes no event, it waits.
                os.write(master, b"\0")
                while select.select([slave], [], [], 0)[0]:
                    time.sleep(0.001)
                for method in (lambda: window.size, window.request_redraw, window.close):
                    try:
                        print(method())
                    except RuntimeError as error:
                        print(error)
                waker.wake()

            with kitbuf.Window() as window:
                assert isinstance(next(window), kitbuf.Event.Redraw)
                waker = window.waker()
                threading.Thread(target=call).start()
                print(next(window))
                # Answer the query sent on close.
                os.write(master, device_attributes)
        """)
        message = "window is in use by another thread: see Window.waker for how to wake it\n"
        self.assertEqual(run_child(self, probe), message * 3 + "Event.Wake()\n")


class EventTests(unittest.TestCase):
    def test_construct_events(self):
        # Programs build events to test their handlers.
        key = kitbuf.Event.KeyDown("c", mods=kitbuf.Mods(ctrl=True))
        self.assertEqual((key.key, key.repeat, key.text), ("c", False, None))
        mods = key.mods
        self.assertEqual((mods.shift, mods.ctrl, mods.alt, mods.super_key), (False, True, False, False))
        match key:
            case kitbuf.Event.KeyDown("c", False, None, kitbuf.Mods(ctrl=True)):
                pass
            case _:
                self.fail(f"{key} does not match")
        # A Mods pattern ignores the modifiers it leaves out.
        match kitbuf.Mods(ctrl=True, shift=True):
            case kitbuf.Mods(ctrl=True):
                pass
            case mods:
                self.fail(f"{mods} does not match")
        mouse = kitbuf.Event.Mouse("move", 1.5, 2)
        self.assertEqual((mouse.x, mouse.y, mouse.col, mouse.row), (1.5, 2.0, 0, 0))
        self.assertEqual((mouse.button, mouse.dx, mouse.dy, mouse.mods.shift), (None, 0, 0, False))
        self.assertTrue(kitbuf.Mods(super_key=True).super_key)
        with self.assertRaises(TypeError):
            kitbuf.Mods(True)
        with self.assertRaisesRegex(TypeError, "'supr'"):
            kitbuf.Mods(supr=True)

    def test_repr_and_equality(self):
        Event, Mods = kitbuf.Event, kitbuf.Mods
        reprs = [
            (Event.Redraw(), "Event.Redraw()"),
            (Event.Wake(), "Event.Wake()"),
            (Event.Resize(80, 24), "Event.Resize(width=80, height=24)"),
            (Event.Focus(True), "Event.Focus(focused=True)"),
            (Event.Dialog(False), "Event.Dialog(ok=False)"),
            (
                Event.KeyDown("q", text="q", mods=Mods(ctrl=True)),
                "Event.KeyDown(key='q', repeat=False, text='q', mods=Mods(ctrl=True))",
            ),
            (
                Event.KeyDown("'", True, "\"\\\n\x00é"),
                "Event.KeyDown(key=\"'\", repeat=True, text='\"\\\\\\n\\x00é', mods=Mods())",
            ),
            (Event.KeyUp("q", Mods(shift=True)), "Event.KeyUp(key='q', mods=Mods(shift=True))"),
            # Floats show the shortest digits that round-trip the stored f32.
            (
                Event.Mouse("scroll", 10 / 3, 1e-5, 1, 2, dy=-1, mods=Mods(shift=True, super_key=True)),
                (
                    "Event.Mouse(kind='scroll', x=3.3333333, y=1e-05, col=1, row=2, button=None,"
                    " dx=0.0, dy=-1.0, mods=Mods(shift=True, super_key=True))"
                ),
            ),
            (
                Event.Mouse("press", 12.5, 0, button="left", mods=Mods(alt=True)),
                (
                    "Event.Mouse(kind='press', x=12.5, y=0.0, col=0, row=0, button='left',"
                    " dx=0.0, dy=0.0, mods=Mods(alt=True))"
                ),
            ),
            (Mods(), "Mods()"),
            (
                Mods(shift=True, ctrl=True, alt=True, super_key=True),
                "Mods(shift=True, ctrl=True, alt=True, super_key=True)",
            ),
        ]
        values = [value for value, _ in reprs]
        for value, expected in reprs:
            with self.subTest(expected):
                self.assertEqual(repr(value), expected)
                self.assertEqual(eval(expected, {"Event": Event, "Mods": Mods}), value)
                # Each value equals only itself among the others.
                equal = [value == other for other in values]
                self.assertEqual(equal, [value is other for other in values])
        self.assertNotEqual(Event.KeyDown("a"), Event.KeyUp("a"))
        self.assertNotEqual(Event.Mouse("move", 1, 2), Event.Mouse("move", 1, 2.5))
        self.assertNotEqual(Event.Redraw(), None)
        self.assertEqual(len({Mods(ctrl=True), Mods(ctrl=True), Mods()}), 2)
        # Events define equality, but no hash since they hold floats.
        with self.assertRaises(TypeError):
            hash(Event.Redraw())


def edits(written):
    """The canvas edits in each frame: position, size and RGB data. Edits of
    the tiny canvases here are smaller as RGB than as PNG."""
    return [
        [
            ((int(keys["x"]), int(keys["y"]), int(keys["s"]), int(keys["v"])), data)
            for keys, data in frame
            if keys["a"] == "f"
        ]
        for frame in fake_terminal.frames(written)
    ]


# One frame that paints the 4 by 2 canvas 0x123456.
SOLID = [[((0, 0, 4, 2), bytes.fromhex("123456") * 8)]]


class WindowTests(unittest.TestCase):
    """The windows run in child processes, with a fake terminal of one cell
    of 4 by 2 pixels."""

    def presented(self, pixels, order="bgra", check=lambda: None):
        """Shows pixels in a 4 by 2 window, calls check, and returns the edits."""

        def show():
            with kitbuf.Window(scale=1, max_fps=None) as window:
                self.assertIsInstance(next(window), kitbuf.Event.Redraw)
                self.assertEqual(window.size, (4, 2))
                window.present(pixels, order=order)
                check()
                # The terminal presses ctrl+c after the frame.
                self.assertIsNone(next(window, None))

        return edits(fake_terminal.run(show, frames=1))

    def test_present_buffers(self):
        color = kitbuf.rgb(0x12, 0x34, 0x56)
        self.assertEqual(color, 0x123456)
        # Cairo RGB24 and opaque BGRA can set the unused high byte.
        words = array("I", [color | 0xFF000000] * 8)
        raw = words.tobytes()
        calls = []

        class Exporter:
            def __buffer__(self, flags):
                calls.append("acquire")
                return memoryview(raw)

            def __release_buffer__(self, view):
                calls.append("release")
                view.release()

        samples = {
            "read-only bytes": raw,
            "writable bytearray": bytearray(raw),
            "unaligned view": memoryview(b"_" + raw)[1:],
            "unaligned uint32": memoryview(b"_" + raw)[1:].cast("I"),
            "native uint32": words,
            "2D byte rows": memoryview(raw).cast("B", (2, 16)),
            "2D uint32": memoryview(raw).cast("I", (2, 4)),
            "3D native bytes": memoryview(raw).cast("B", (2, 4, 4)),
            "ctypes array without strides": (ctypes.c_uint32 * 8)(*words),
        }
        for label, pixels in samples.items():
            with self.subTest(label=label):
                self.assertEqual(self.presented(pixels), SOLID)

        def released():
            self.assertEqual(calls, ["acquire", "release"])

        with self.subTest(label="Python buffer exporter"):
            self.assertEqual(self.presented(Exporter(), check=released), SOLID)

    def test_callbacks_use_the_window(self):
        # Signal handlers run while the window waits, and buffer exporters
        # while it presents.
        def alarm(callback):
            signal.signal(signal.SIGALRM, lambda signum, frame: callback())
            signal.setitimer(signal.ITIMER_REAL, 0.05)

        def check():
            with kitbuf.Window(scale=1, max_fps=5) as window:

                class Exporter:
                    def __buffer__(self, flags):
                        width, height = window.size
                        return memoryview(b"\x01" * 4 * width * height)

                next(window)
                window.present(Exporter())
                # Present a frame while another waits 200 ms for the frame
                # rate limit. Both are shown.
                alarm(lambda: window.present(b"\x02" * 32))
                window.present(b"\x03" * 32)
                # The terminal presses ctrl+c after three frames.
                self.assertIsNone(next(window, None))
            with kitbuf.Window() as window:
                next(window)
                alarm(window.close)
                self.assertIsNone(next(window, None))

        frames = edits(fake_terminal.run(check, frames=3))
        self.assertEqual({data[0] for frame in frames for _, data in frame}, {1, 2, 3})

    def test_present_rgba(self):
        raw = bytes([0x12, 0x34, 0x56, 0xFF]) * 8
        samples = {
            "bytes": raw,
            "3D bytes": memoryview(raw).cast("B", (2, 4, 4)),
            "uint32": memoryview(raw).cast("I", (2, 4)),
        }
        for label, pixels in samples.items():
            with self.subTest(label=label):
                self.assertEqual(self.presented(pixels, order="rgba"), SOLID)

    def test_rejects_invalid_buffers_then_presents(self):
        def check():
            with kitbuf.Window(scale=1, max_fps=None) as window:
                next(window)
                with self.assertRaises(TypeError):
                    window.present([0] * 8)
                with self.assertRaises(ValueError):
                    window.present(bytes(31))
                with self.assertRaises(BufferError):
                    window.present(memoryview(bytes(64))[::2])
                with self.assertRaises(TypeError):
                    window.present(array("f", [0.0] * 8))
                with self.assertRaises(TypeError):
                    window.present((ctypes.c_uint32.__ctype_be__ * 8)())
                # Shaped (width, height) rather than (height, width).
                message = "expected 2 rows of 4 pixels (32 bytes), got shape [4, 2] (32 bytes)"
                with self.assertRaisesRegex(ValueError, f"^{re.escape(message)}$"):
                    window.present(memoryview(bytes(32)).cast("I", (4, 2)))
                with self.assertRaisesRegex(ValueError, "^order must be either 'bgra' or 'rgba'$"):
                    window.present(bytes(32), order="argb")
                window.present(bytes(32))
                self.assertIsNone(next(window, None))

        # A black frame on the black canvas needs no edits.
        self.assertEqual(edits(fake_terminal.run(check, frames=1)), [[]])

    def test_rejects_out_of_range_arguments(self):
        def check():
            with kitbuf.Window(scale=1, max_fps=None, background=0xFFFFFF) as window:

                def set_scale(scale):
                    window.scale = scale

                cases = [
                    (lambda: kitbuf.Window(scale=0), "scale must be at least 1"),
                    (lambda: set_scale(-1), "scale must be at least 1"),
                    (
                        lambda: kitbuf.Window(max_fps=0),
                        "max_fps must be at least 1, or None for no limit",
                    ),
                    (
                        lambda: kitbuf.Window(background=-1),
                        "background must be in range(0, 0x1000000)",
                    ),
                    (
                        lambda: window.text(0, 0, "x", fg=0x1000000),
                        "fg must be in range(0, 0x1000000)",
                    ),
                    (lambda: window.text(0, 0, "x", bg=-1), "bg must be in range(0, 0x1000000)"),
                    (lambda: kitbuf.rgb(256, 0, 0), "r must be in range(0, 256)"),
                    (lambda: kitbuf.rgb(0, -1, 0), "g must be in range(0, 256)"),
                    (lambda: kitbuf.rgb(0, 0, 1000), "b must be in range(0, 256)"),
                ]
                for call, message in cases:
                    with self.assertRaisesRegex(ValueError, f"^{re.escape(message)}$", msg=message):
                        call()
                self.assertEqual(window.scale, 1)
                set_scale(2**32)  # In range, though it does not fit a u32.
                self.assertEqual(window.size, (1, 1))
                self.assertEqual(kitbuf.rgb(255, 255, 255), 0xFFFFFF)
                window.text(0, 0, "x", fg=0xFFFFFF, bg=0)

        fake_terminal.run(check)

    def test_resize_and_event_iteration(self):
        def check():
            with kitbuf.Window(scale=1, max_fps=None) as window:
                self.assertIsInstance(next(window), kitbuf.Event.Redraw)
                window.scale = 2
                event = next(window)
                self.assertIsInstance(event, kitbuf.Event.Resize)
                self.assertEqual((event.width, event.height), (2, 1))
                self.assertEqual((window.size, window.scale), ((2, 1), 2))
                self.assertIsInstance(next(window), kitbuf.Event.Redraw)
                window.present(bytes(8))
                # The terminal presses ctrl+c after the frame, which closes the window.
                self.assertEqual(list(window), [])
                with self.assertRaisesRegex(ValueError, "window is closed"):
                    window.present(bytes(8))

        fake_terminal.run(check, frames=1)

    def test_properties(self):
        def check():
            with kitbuf.Window(scale=1, max_fps=None) as window:
                self.assertEqual((window.size, window.cells, window.scale), ((4, 2), (1, 1), 1))
                self.assertFalse(window.show_fps)
                self.assertIsNone(window.mouse_pos)
                window.show_fps = True
                self.assertTrue(window.show_fps)
                for name in ("size", "cells", "mouse_pos"):
                    with self.assertRaises(AttributeError, msg=name):
                        setattr(window, name, None)

        fake_terminal.run(check)

    def test_key_names(self):
        def check():
            with kitbuf.Window() as window:
                # Each name in Keys is one that key events can report.
                for name, value in vars(kitbuf.Keys).items():
                    if name.isupper():
                        self.assertFalse(window.is_key_down(value), name)
                self.assertFalse(window.is_key_down("a"))
                # Input reports character keys in lowercase, so "A" is never held.
                with self.assertRaisesRegex(ValueError, 'lowercase, as in "a"'):
                    window.is_key_down("A")
                with self.assertRaisesRegex(ValueError, 'lowercase, as in "ä"'):
                    window.is_key_down("Ä")
                # Tab is Keys.TAB, so "\t" is never held either.
                for name in "esc", "\t":
                    with self.assertRaisesRegex(ValueError, "unknown key"):
                        window.is_key_down(name)

        fake_terminal.run(check)

    def test_close_after_exception(self):
        def check():
            with self.assertRaisesRegex(RuntimeError, "test"), kitbuf.Window() as window:
                raise RuntimeError("test")
            self.assertIsNone(next(window, None))
            window.close()
            for name in ("size", "cells", "scale", "show_fps", "mouse_pos"):
                with self.assertRaisesRegex(ValueError, "window is closed", msg=name):
                    getattr(window, name)
            with self.assertRaisesRegex(ValueError, "window is closed"):
                window.scale = 1

        fake_terminal.run(check)
