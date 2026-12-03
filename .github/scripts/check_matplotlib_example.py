import os
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

from PIL import Image, ImageChops

root = Path(__file__).resolve().parents[2]
script = root / "matplotlib-example.py"
readme = (root / "README.md").read_bytes()
assert b"\n```python\n" + script.read_bytes() + b"```\n" in readme, (
    "The Python example in README.md must match matplotlib-example.py exactly"
)


def render(directory, frames):
    snapshot = directory / f"frame-{frames}.png"
    subprocess.run(
        [script],
        cwd=directory,
        env={
            **os.environ,
            "KITBUF_SNAPSHOT": str(snapshot),
            "KITBUF_SNAPSHOT_SIZE": "640x360",
            "KITBUF_SNAPSHOT_FRAMES": str(frames),
        },
        check=True,
        timeout=120,
    )
    with Image.open(snapshot) as image:
        assert image.format == "PNG" and image.size == (640, 360)
        frame = image.convert("RGB")
        assert any(low < high for low, high in frame.getextrema()), "Blank plot"
        return frame


with TemporaryDirectory() as tmp:
    directory = Path(tmp)
    first = render(directory, 1)
    third = render(directory, 3)
    assert ImageChops.difference(first, third).getbbox(), "The plot did not animate"
