"""A fake terminal for tests, like the one in rust/tests/pty.rs.

It runs a function or a command in a child process whose controlling
terminal is a pseudo-terminal, answers kitbuf's queries like a terminal with
kitty graphics, and records what the child writes.
"""

import base64
import errno
import fcntl
import os
import pty
import re
import select
import signal
import struct
import tempfile
import termios
import time
import traceback
import zlib

FRAME_END = b"\x1b[5n"
# Requests the fake terminal answers, besides kitty graphics commands.
REPLIES = {
    b"\x1b[?u": b"\x1b[?0u",  # Kitty keyboard protocol flags.
    b"\x1b[?1016$p": b"\x1b[?1016;2$y",  # Pixel mouse positions.
    b"\x1b[?2048$p": b"\x1b[?2048;2$y",  # In-band resize reports.
    b"\x1b[c": b"\x1b[?62;22c",  # Device attributes.
    FRAME_END: b"\x1b[0n",  # Device status: the frame has been processed.
    # Modes that only tell how far the terminal is in a large frame.
    b"\x1b[?1003$p": b"\x1b[?1003;1$y",
    b"\x1b[?1004$p": b"\x1b[?1004;1$y",
}
LONGEST_REPLY = max(map(len, REPLIES))
# Ctrl+c in the kitty keyboard protocol, which closes the window.
CTRL_C = b"\x1b[99;5u"
CANVAS_ID = "1"
COMMAND = re.compile(rb"\x1b_G([^;\x1b]*);([^\x1b]*)\x1b\\")


def run(target, frames=None, size=(1, 1, 4, 2)):
    """Runs target() in a child with a terminal of `size` (columns, rows,
    width and height in pixels), and returns what the child wrote. After
    `frames` frames, it presses ctrl+c.

    An exception in the child fails the call with its traceback. A failure
    inside unittest's subTest would be lost in the child, so loop over cases
    in the parent.
    """
    errors, child_errors = os.pipe()
    pid, fd = fork(size)
    if pid == 0:
        os.close(errors)
        try:
            target()
        except BaseException:
            os.write(child_errors, traceback.format_exc().encode())
            os._exit(1)
        os._exit(0)
    os.close(child_errors)
    with open(errors, "rb") as errors:
        written, status = play(pid, fd, frames)
        if status != 0:
            raise AssertionError(f"the child failed ({status}):\n{errors.read().decode()}")
    return written


def run_command(argv, size, frames, cwd=None, timeout=10):
    """Runs a command with a terminal of `size` until it has shown `frames`
    frames, presses ctrl+c and returns what it wrote once it exits."""
    with tempfile.TemporaryFile() as log:
        pid, fd = fork(size)
        if pid == 0:
            try:
                # Keep the command's own output out of the terminal.
                os.dup2(log.fileno(), 1)
                os.dup2(log.fileno(), 2)
                if cwd:
                    os.chdir(cwd)
                os.execv(argv[0], argv)
            finally:
                os._exit(127)
        written, status = play(pid, fd, frames, timeout)
        if status != 0:
            log.seek(0)
            raise AssertionError(f"{argv[0]} failed ({status}):\n{log.read().decode()}")
    return written


def fork(size):
    """Forks a child with a pseudo-terminal of `size` as its controlling
    terminal and standard streams."""
    pid, fd = pty.fork()
    if pid == 0:
        fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("4H", size[1], size[0], *size[2:]))
    return pid, fd


def play(pid, fd, frames=None, timeout=10):
    """Answers the child until it exits, pressing ctrl+c after `frames`
    frames, and returns what it wrote and its exit status."""
    written = bytearray()
    escape = 0
    shown = 0
    exited = False
    status = 0
    deadline = time.monotonic() + timeout
    try:
        while True:
            data = read(fd, 0.05)
            for byte in data:
                if byte == 0x1B:
                    escape = len(written)
                written.append(byte)
                request = bytes(written[escape:]) if len(written) - escape <= LONGEST_REPLY else b""
                if reply := REPLIES.get(request):
                    os.write(fd, reply)
                    shown += request == FRAME_END
                    if request == FRAME_END and shown == frames:
                        os.write(fd, CTRL_C)
                elif byte == ord(";") and written[escape + 1 : escape + 3] == b"_G":
                    # Graphics commands with an image id and no quiet flag expect a reply.
                    # Without one for copies, kitbuf never sends moved content as a copy.
                    header = written[escape + 3 : -1].decode()
                    keys = dict(key.split("=", 1) for key in header.split(","))
                    if "i" in keys and "q" not in keys and keys["a"] != "c":
                        os.write(fd, b"\x1b_Gi=%s;OK\x1b\\" % keys["i"].encode())
            if data:
                continue
            if exited:
                return bytes(written), os.waitstatus_to_exitcode(status)
            done, status = os.waitpid(pid, os.WNOHANG)
            exited = done != 0
            if not exited and time.monotonic() > deadline:
                raise AssertionError(f"timed out after {timeout} s:\n{bytes(written[-2000:])!r}")
    finally:
        if not exited:
            os.kill(pid, signal.SIGKILL)
            # A killed macOS session leader can wait for unread output on exit.
            while read(fd, 0.1):
                pass
            os.waitpid(pid, 0)
        os.close(fd)


def read(fd, timeout):
    """What the child wrote within `timeout`, empty once it has closed the terminal."""
    if not select.select([fd], [], [], timeout)[0]:
        return b""
    try:
        return os.read(fd, 65536)
    except OSError as error:
        # Linux fails reads once the child has closed the terminal.
        if error.errno != errno.EIO:
            raise
        return b""


def frames(written):
    """The kitty graphics commands for the canvas in each frame, as pairs of
    keys and data, with chunked data joined, decoded and decompressed."""
    result = []
    for frame in written.split(FRAME_END)[:-1]:
        commands = []
        chunks = None
        for header, payload in COMMAND.findall(frame):
            keys = dict(key.split("=", 1) for key in header.decode().split(","))
            if chunks is None:
                first, chunks = keys, []
            chunks.append(payload)
            if keys.get("m") != "1":
                if first.get("i") == CANVAS_ID:
                    data = base64.b64decode(b"".join(chunks))
                    if first.get("o") == "z":
                        data = zlib.decompress(data)
                    commands.append((first, data))
                chunks = None
        result.append(commands)
    return result
