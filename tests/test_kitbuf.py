import ast
import ctypes
import os
import struct
import subprocess
import sys
import unittest
from array import array
from importlib.resources import files
from pathlib import Path
from tempfile import TemporaryDirectory
from textwrap import dedent
from typing import get_args
from unittest.mock import patch

import kitbuf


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
                for node in tree.body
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
        # Importing them does not import typing, which is slow to import.
        probe = "import sys; from kitbuf import *; assert 'typing' not in sys.modules"
        subprocess.run([sys.executable, "-Ic", probe], check=True)

    def test_unsupported_terminal(self):
        self.assertTrue(issubclass(kitbuf.UnsupportedTerminalError, OSError))
        # Give the child its own tty. Answer device attributes but ignore graphics.
        probe = dedent(r"""
            import fcntl, os, pty, termios, tty
            import kitbuf

            os.environ.pop("KITBUF_SNAPSHOT", None)
            master, slave = pty.openpty()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
            tty.setraw(slave)
            os.write(master, b"\x1b[?1;2c")
            try:
                kitbuf.Window()
            except kitbuf.UnsupportedTerminalError as error:
                print(error)
        """)
        result = subprocess.run(
            [sys.executable, "-Ic", probe],
            start_new_session=True,
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "terminal does not support the kitty graphics protocol\n")


class WindowTests(unittest.TestCase):
    def setUp(self):
        directory = self.enterContext(TemporaryDirectory())
        self.snapshot = Path(directory, "frame.png")
        self.enterContext(
            patch.dict(
                os.environ,
                {
                    "KITBUF_SNAPSHOT": str(self.snapshot),
                    "KITBUF_SNAPSHOT_SIZE": "4x2",
                    "KITBUF_SNAPSHOT_FRAMES": "1",
                },
            )
        )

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

        exporter = Exporter()
        samples = {
            "read-only bytes": raw,
            "writable bytearray": bytearray(raw),
            "unaligned view": memoryview(b"_" + raw)[1:],
            "unaligned uint32": memoryview(b"_" + raw)[1:].cast("I"),
            "native uint32": words,
            "2D byte rows": memoryview(raw).cast("B", (2, 16)),
            "2D uint32": memoryview(raw).cast("I", (2, 4)),
            "3D native bytes": memoryview(raw).cast("B", (2, 4, 4)),
            "Python buffer exporter": exporter,
        }
        for label, pixels in samples.items():
            with self.subTest(label=label), kitbuf.Window(scale=1, max_fps=0) as window:
                self.assertIsInstance(window.next_event(), kitbuf.Event.Redraw)
                self.assertEqual(window.size(), (4, 2))
                window.present(pixels)
                if pixels is exporter:
                    self.assertEqual(calls, ["acquire", "release"])
                self.assertIsNone(window.next_event())
                data = self.snapshot.read_bytes()
                self.assertEqual(data[:8], b"\x89PNG\r\n\x1a\n")
                self.assertEqual(struct.unpack_from(">II", data, 16), (4, 2))
                # kitbuf encodes a solid-color frame as a one-entry PNG palette.
                self.assertIn(b"\x00\x00\x00\x03PLTE\x12\x34\x56", data)
                self.snapshot.unlink()

    def test_rejects_invalid_buffers_then_presents(self):
        with kitbuf.Window(scale=1, max_fps=0) as window:
            window.next_event()
            with self.assertRaises(TypeError):
                window.present([0] * 8)
            with self.assertRaises(ValueError):
                window.present(bytes(31))
            with self.assertRaises(BufferError):
                window.present(memoryview(bytes(64))[::2])
            with self.assertRaises(BufferError):
                window.present(array("f", [0.0] * 8))
            with self.assertRaises(BufferError):
                window.present((ctypes.c_uint32.__ctype_be__ * 8)())
            with self.assertRaises(ValueError):
                window.present(memoryview(bytes(32)).cast("I", (4, 2)))
            window.present(bytes(32))
        self.assertTrue(self.snapshot.is_file())

    def test_resize_and_event_iteration(self):
        with kitbuf.Window(scale=1, max_fps=0, continuous=False) as window:
            self.assertIsInstance(next(window), kitbuf.Event.Redraw)
            window.set_scale(2)
            event = next(window)
            self.assertIsInstance(event, kitbuf.Event.Resize)
            self.assertEqual((event.width, event.height), (2, 1))
            self.assertEqual(window.size(), (2, 1))
            self.assertIsInstance(next(window), kitbuf.Event.Redraw)
            window.present(bytes(8))
            self.assertEqual(list(window), [])

    def test_close_after_exception(self):
        with self.assertRaisesRegex(RuntimeError, "test"), kitbuf.Window() as window:
            raise RuntimeError("test")
        self.assertIsNone(window.next_event())
        window.close()
        with self.assertRaises(ValueError):
            window.size()
