#!/usr/bin/env -S uv run --script
# /// script
# requires-python = ">=3.13"
# dependencies = ["kitbuf==0.6.0", "matplotlib>=3.10.7,<4", "numpy>=2.3.3,<3"]
# ///

from math import tau
from time import monotonic

import numpy as np
from matplotlib.backend_bases import MouseButton, MouseEvent
from matplotlib.backends.backend_agg import FigureCanvasAgg
from matplotlib.figure import Figure
from matplotlib.widgets import Button, Slider

from kitbuf import Event, Window

try:
    from kitbuf import UnsupportedTerminalError
except ImportError:  # The published 0.6.0 wheel reports startup failures as OSError.
    UnsupportedTerminalError = OSError

BACKGROUND = 0x080F21
FOREGROUND = "#dcf4ff"
MUTED = "#aabbd0"
PANEL = "#11203a"
COLORS = ("#40e5d9", "#ff738c", "#9292ff")


class WaveDemo:
    def __init__(self):
        self.paused = False
        self.phase = 0.0
        self.x = np.linspace(0, 2 * tau, 1000)
        self.figure = Figure(dpi=96, facecolor=f"#{BACKGROUND:06x}")
        self.canvas = FigureCanvasAgg(self.figure)
        self.axes = self.figure.add_axes((0.09, 0.42, 0.86, 0.45), facecolor=PANEL)
        self.axes.set(xlim=(0, 2 * tau), ylim=(-3.2, 3.2))
        self.axes.set_title("Harmonic playground", color=FOREGROUND, weight="bold")
        self.axes.set_xlabel("Position", color=MUTED)
        self.axes.set_ylabel("Amplitude", color=MUTED)
        self.axes.tick_params(colors=MUTED, labelsize=9)
        for spine in self.axes.spines.values():
            spine.set_color("#334660")
        self.axes.grid(alpha=0.12, color=MUTED)

        self.lines = []
        for label, color, width in zip(
            ("Fundamental", "Harmonic", "Sum"), COLORS, (1.2, 1.2, 2.5)
        ):
            (line,) = self.axes.plot(
                self.x, np.zeros_like(self.x), color=color, lw=width, label=label
            )
            self.lines.append(line)
        self.axes.legend(
            loc="upper right",
            ncols=3,
            fontsize=8,
            facecolor=PANEL,
            edgecolor="none",
            labelcolor=FOREGROUND,
        )

        self.frequency = self.slider("Frequency", 0.28, 0.25, 3.0, 1.0, COLORS[0])
        self.amplitude = self.slider("Amplitude", 0.22, 0.1, 1.5, 1.0, COLORS[1])
        self.harmonic = self.slider("Harmonic", 0.16, 0.0, 1.0, 0.35, COLORS[2])
        self.pause_button = self.button("Pause", 0.58, self.toggle_pause)
        self.reset_button = self.button("Reset", 0.78, self.reset)
        self.canvas.mpl_connect("scroll_event", self.scroll)

    def slider(self, label, bottom, low, high, initial, color):
        axes = self.figure.add_axes((0.22, bottom, 0.62, 0.025))
        slider = Slider(
            axes,
            label,
            low,
            high,
            valinit=initial,
            valfmt="%.2f",
            color=color,
            track_color=PANEL,
        )
        slider.drawon = False  # The window redraws after input.
        slider.label.set_color(FOREGROUND)
        slider.valtext.set_color(FOREGROUND)
        return slider

    def button(self, label, left, callback):
        axes = self.figure.add_axes((left, 0.08, 0.16, 0.05))
        button = Button(axes, label, color=PANEL, hovercolor="#263a59")
        button.drawon = False
        button.label.set_color(FOREGROUND)
        button.on_clicked(callback)
        return button

    def toggle_pause(self, event=None):
        self.paused = not self.paused
        self.pause_button.label.set_text("Play" if self.paused else "Pause")

    def reset(self, event=None):
        self.phase = 0.0
        for slider in (self.frequency, self.amplitude, self.harmonic):
            slider.reset()

    def scroll(self, event):
        if event.inaxes is self.axes:
            slider = self.frequency
            slider.set_val(np.clip(slider.val + event.step * 0.1, slider.valmin, slider.valmax))

    def mouse(self, kind, button, x, y, dy=0):
        name = {
            "press": "button_press_event",
            "release": "button_release_event",
            "move": "motion_notify_event",
            "scroll": "scroll_event",
        }[kind]
        buttons = {
            "left": MouseButton.LEFT,
            "middle": MouseButton.MIDDLE,
            "right": MouseButton.RIGHT,
        }
        # Matplotlib measures y from the bottom of the canvas.
        _, height = self.canvas.get_width_height()
        event = MouseEvent(
            name, self.canvas, x, height - 1 - y, button=buttons.get(button), step=-dy
        )
        self.canvas.callbacks.process(name, event)

    def draw(self, width, height):
        if self.canvas.get_width_height() != (width, height):
            self.figure.set_size_inches(width / self.figure.dpi, height / self.figure.dpi)
        angle = self.frequency.val * self.x - self.phase
        fundamental = self.amplitude.val * np.sin(angle)
        harmonic = self.amplitude.val * self.harmonic.val * np.sin(2 * angle)
        for line, values in zip(self.lines, (fundamental, harmonic, fundamental + harmonic)):
            line.set_ydata(values)
        self.canvas.draw()
        # Read each RGBA pixel as 0xRRGGBBAA, then drop alpha for kitbuf.
        return np.frombuffer(self.canvas.buffer_rgba(), dtype=">u4") >> 8


def main():
    try:
        window = Window(scale=1, max_fps=30, background=BACKGROUND)
    except UnsupportedTerminalError as error:
        raise SystemExit(str(error)) from None

    with window:
        demo = WaveDemo()
        previous = monotonic()
        for event in window:
            now = monotonic()
            if not demo.paused:
                demo.phase = (demo.phase + (now - previous) * 2) % tau
            previous = now

            match event:
                case Event.Key(key="escape" | "q", state="press"):
                    break
                case Event.Key(key=" ", state="press"):
                    demo.toggle_pause()
                case Event.Key(key="r", state="press"):
                    demo.reset()
                case Event.Mouse() as mouse:
                    demo.mouse(mouse.kind, mouse.button, mouse.x, mouse.y, mouse.dy)
                case Event.Focus(focused=False):
                    demo.mouse("release", "left", 0, 0)
                case Event.Redraw():
                    _, rows = window.cells()
                    status = "Paused" if demo.paused else "Playing"
                    window.text(1, 0, "KITBUF + MATPLOTLIB", fg=0xDCF4FF, bold=True)
                    window.text(
                        1,
                        rows - 1,
                        f"{status}   Space: play/pause   R: reset   Q: quit",
                        fg=0xAABBD0,
                    )
                    window.present(demo.draw(*window.size()))
                    continue
                case _:
                    continue
            window.set_continuous(not demo.paused)
            window.request_redraw()


if __name__ == "__main__":
    main()
