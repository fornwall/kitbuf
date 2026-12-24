import io
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

from PIL import Image, ImageChops

root = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(root / "tests"))
import fake_terminal  # noqa: E402

script = root / "matplotlib-example.py"
readme = (root / "README.md").read_bytes()
assert b"\n```python\n" + script.read_bytes() + b"```\n" in readme, (
    "The Python example in README.md must match matplotlib-example.py exactly"
)


def canvases(written):
    """The canvas after each frame, rebuilt from the kitty graphics commands."""
    canvas = None
    for frame in fake_terminal.frames(written):
        for keys, data in frame:
            if keys["a"] == "T":
                canvas = Image.open(io.BytesIO(data)).convert("RGB")
            elif keys["a"] == "f" and keys["r"] == "1":  # The other frame is for copies.
                if keys["f"] == "24":
                    edit = Image.frombytes("RGB", (int(keys["s"]), int(keys["v"])), data)
                else:
                    edit = Image.open(io.BytesIO(data)).convert("RGB")
                canvas.paste(edit, (int(keys["x"]), int(keys["y"])))
        yield canvas.copy()


with TemporaryDirectory() as directory:
    # 64 by 18 cells of 10 by 20 pixels: a 640 by 360 canvas at scale 1.
    # The terminal presses ctrl+c after three frames, which ends the example.
    size = (64, 18, 640, 360)
    written = fake_terminal.run_command([str(script)], size, 3, cwd=directory, timeout=120)
first, _, third = list(canvases(written))[:3]
for frame in first, third:
    assert frame.size == (640, 360)
    assert any(low < high for low, high in frame.getextrema()), "Blank plot"
assert ImageChops.difference(first, third).getbbox(), "The plot did not animate"
