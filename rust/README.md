# kitbuf rust

[![Crates.io](https://img.shields.io/crates/v/kitbuf.svg)](https://crates.io/crates/kitbuf)
[![Documentation](https://docs.rs/kitbuf/badge.svg)](https://docs.rs/kitbuf)

Rust library exposing full-screen pixel canvas in the terminal, drawn using the
[kitty graphics protocol].

The canvas has a pixel size, a framebuffer, keyboard and mouse input with pixel
positions, text drawn on top and an OK / Cancel dialog. It uses only the
terminal's input and output streams, so it works over ssh.

Unix only. Requires terminals that support kitty graphics animation and the
kitty keyboard protocol, such as recent Ghostty, Rex and kitty versions. Fails
with error message on other terminals.

A [Python package](https://pypi.org/project/kitbuf/) provides the same functionality
to Python.

```rust,no_run
use kitbuf::{Event, Key, Window, WindowOptions, rgb};

fn main() -> std::io::Result<()> {
    let mut window = Window::open(WindowOptions {
        scale: 3,
        show_fps: true,
        ..Default::default()
    })?;
    let mut t = 0u32;
    while let Some(event) = window.next_event()? {
        match event {
            Event::Key(k) if k.key == Key::Escape => window.dialog("Quit?"),
            Event::Dialog { ok: true } => break,
            Event::Redraw => {
                let (width, _) = window.size();
                for (i, pixel) in window.pixels().iter_mut().enumerate() {
                    let (x, y) = ((i % width) as u32, (i / width) as u32);
                    *pixel = rgb((x + t) as u8, (y + t) as u8, 128);
                }
                window.text(1, 0, "hello from the terminal");
                window.present()?;
                window.request_redraw(); // Animate.
                t += 1;
            }
            _ => {}
        }
    }
    Ok(())
}
```

## API

- `Window::open(options)`: Enter the alternate screen, until the window is dropped. Fails with `ErrorKind::Unsupported` if the terminal lacks a capability. `WindowOptions` fields: `scale` (default 2), `max_fps` (default 60), `show_fps`, `background`.
- `next_event()`: Waits for `Event::Redraw` (time to draw a frame), `Key` (press, repeat, release), `Mouse` (canvas pixel position), `Resize`, `Focus`, `Dialog` or `Wake`. `None` after ctrl+c, an error if the terminal fails.
- `request_redraw()`: Ask for an `Event::Redraw`, which comes when the window opens, after a resize and after this call. Call it on each redraw to animate. Without it, the window uses no CPU while waiting for input.
- `size()`, `pixels()`: Canvas size and `0x00RRGGBB` pixels, kept between frames.
- `is_key_down(key)`, `mouse_pos()`: Polled input state.
- `text(col, row, text)`, `cells()`: Text over the canvas for the next frame, styled with `Text`, and the terminal size in cells.
- `dialog(message)`: OK / Cancel dialog, answered with `Event::Dialog { ok }`.
- `present()`: Show the frame drawn on `Event::Redraw`.
- `waker()`: A `Waker`, whose `wake()` makes `next_event()` return `Event::Wake`, from any thread or a signal handler, which is how to respond to signals. Send data over your own channel and drain it on `Wake`.
- `set_scale(scale)`, `set_show_fps(show)`: Change the pixel size or toggle the frame rate counter.

## Examples

```sh
cargo run --release --example plasma
```

The other examples are `fireworks` and `mandelbrot`.

## License

[Apache-2.0] or [MIT].

[kitty graphics protocol]: https://sw.kovidgoyal.net/kitty/graphics-protocol/
[Apache-2.0]: https://github.com/fornwall/kitbuf/blob/main/LICENSE-APACHE
[MIT]: https://github.com/fornwall/kitbuf/blob/main/LICENSE-MIT
