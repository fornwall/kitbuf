# kitbuf

[![Crates.io](https://img.shields.io/crates/v/kitbuf.svg)](https://crates.io/crates/kitbuf)
[![PyPI](https://img.shields.io/pypi/v/kitbuf.svg)](https://pypi.org/project/kitbuf/)
[![Documentation](https://docs.rs/kitbuf/badge.svg)](https://docs.rs/kitbuf)

A full-screen pixel canvas in the terminal, drawn with the [kitty graphics protocol].

The canvas has a pixel size, a framebuffer, keyboard and mouse input with pixel
positions, text drawn on top and an OK / Cancel dialog. It uses only the
terminal's input and output streams, so it works over ssh.

Requires terminals with kitty graphics animation support, such as recent Ghostty,
Rex and kitty versions. Opening a window in another terminal returns an error.

Unix only: on other platforms the crate is empty.

The [Python bindings](https://github.com/fornwall/kitbuf/tree/main/python)
accept pixel buffers from e.g. NumPy, Cairo and Skia.

```rust,no_run
use kitbuf::{Event, Key, Window, rgb};

fn main() -> std::io::Result<()> {
    let mut window = Window::builder().scale(3).show_fps(true).open()?;
    let mut t = 0u32;
    while let Some(event) = window.next_event() {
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
                t += 1;
            }
            _ => {}
        }
    }
    Ok(())
}
```

## API

- `Window::open()`, `Window::builder()`: Enter the alternate screen, until the window is dropped. Builder options: `scale` (default 2), `max_fps` (default 60), `continuous` (default true), `show_fps`, `background`.
- `next_event()`: Waits for `Event::Redraw` (time to draw a frame), `Key` (press, repeat, release), `Mouse` (canvas pixel position), `Resize`, `Focus` or `Dialog`. `None` after ctrl+c.
- `set_continuous(false)`, `request_redraw()`: Redraw only when asked, and use no CPU while waiting for input.
- `size()`, `pixels()`: Canvas size and `0x00RRGGBB` pixels, kept between frames.
- `is_key_down(key)`, `mouse_pos()`: Polled input state.
- `text(col, row, text)`, `cells()`: Text over the canvas for the next frame, styled with `Text`, and the terminal size in cells.
- `dialog(message)`: OK / Cancel dialog, answered with `Event::Dialog { ok }`.
- `present()`: Show the frame drawn on `Event::Redraw`.
- `set_scale(scale)`, `set_show_fps(show)`: Change the pixel size or toggle the frame rate counter.

## Examples

```sh
cargo run --release --example plasma|fireworks|mandelbrot
```

## License

[Apache-2.0] or [MIT], at your option.

[kitty graphics protocol]: https://sw.kovidgoyal.net/kitty/graphics-protocol/
[Apache-2.0]: https://github.com/fornwall/kitbuf/blob/main/LICENSE-APACHE
[MIT]: https://github.com/fornwall/kitbuf/blob/main/LICENSE-MIT
