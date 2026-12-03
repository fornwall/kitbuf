#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.11"
# dependencies = ["kitbuf==0.5.0", "matplotlib", "numpy"]
# ///

from time import monotonic

import numpy as np
from matplotlib.backends.backend_agg import FigureCanvasAgg
from matplotlib.figure import Figure

from kitbuf import Event, Window

figure = Figure(dpi=64, layout="constrained")
canvas = FigureCanvasAgg(figure)
axes = figure.subplots()
axes.set(xlim=(0, 2), ylim=(-2.1, 2.1), xlabel="Time (s)", ylabel="Amplitude")
seconds = np.linspace(0, 2, 800)
wave, = axes.plot(seconds, np.zeros_like(seconds), color="teal")
frequency = 5.0
start = monotonic()

with Window(scale=1, max_fps=24) as window:
    for event in window:
        match event:
            case Event.Key(key="up", state="press" | "repeat"):
                frequency = min(12, frequency + 0.25)
            case Event.Key(key="down", state="press" | "repeat"):
                frequency = max(1, frequency - 0.25)
            case Event.Key(key="escape", state="press"):
                window.dialog("Quit?")
            case Event.Dialog(ok=True):
                break
            case Event.Redraw():
                width, height = window.size()
                figure.set_size_inches(width / figure.dpi, height / figure.dpi)
                phase = 2 * np.pi * (seconds + (monotonic() - start))
                wave.set_ydata(np.sin(4 * phase) + np.sin(frequency * phase))
                axes.set_title(f"Beats: 4 Hz + {frequency:g} Hz   (↑/↓ tune, Esc quit)")
                canvas.draw()
                # Agg gives RGBA bytes. kitbuf expects blue, green, red, unused.
                rgba = np.asarray(canvas.buffer_rgba())
                window.present(np.ascontiguousarray(rgba[:, :, [2, 1, 0, 3]]))
