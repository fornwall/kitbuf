# kitbuf

[![Crates.io](https://img.shields.io/crates/v/kitbuf.svg)](https://crates.io/crates/kitbuf)
[![PyPI](https://img.shields.io/pypi/v/kitbuf.svg)](https://pypi.org/project/kitbuf/)
[![Documentation](https://docs.rs/kitbuf/badge.svg)](https://docs.rs/kitbuf)

A full-screen pixel canvas in the terminal, drawn with the [kitty graphics protocol].

The canvas has a pixel size, a framebuffer, keyboard and mouse input with pixel
positions, text drawn on top and an OK / Cancel dialog. It uses only the
terminal's input and output streams, so it works over ssh.

Requires Ghostty 1.4+ or kitty 0.49+; opening a window in another terminal
returns an error saying what is missing. Unix only: on other platforms the
crate is empty.

The [Python bindings](https://github.com/fornwall/kitbuf/tree/main/python)
accept pixel buffers from the standard library, `NumPy`, Cairo, and Skia.
Install with `python -m pip install kitbuf`. Wheels support standard `CPython`
3.11+ and free-threaded `CPython` 3.14+ on Linux (x86-64 and ARM64) and macOS
(Apple Silicon).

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
cargo run --release --example plasma
cargo run --release --example fireworks   # click to launch
cargo run --release --example mandelbrot  # scroll to zoom, drag to pan
```

With `KITBUF_SNAPSHOT=out.png` a program runs headless and saves the canvas as a
PNG after `KITBUF_SNAPSHOT_FRAMES` frames (default 60) at `KITBUF_SNAPSHOT_SIZE`
(default `1600x900`).

## How it works

- **Startup:** probes for kitty graphics with animation frames, the kitty
  keyboard protocol, SGR-pixel mouse (mode 1016), in-band resize (mode 2048),
  the cell size and the terminal version.
- **Frames:** the canvas is one image. Changed regions are PNG-encoded in
  parallel per horizontal band and sent as in-place frame edits (`a=f`) inside
  synchronized output (mode 2026). Unchanged frames send no image data.
  Regions with at most 256 colors are sent as indices into a sorted palette,
  packed into 1, 2, 4 or 8 bits per pixel, which can halve their size. zlib
  level 6 favors size over speed, since bandwidth limits frame rates over ssh.
  The protocol sends images as base64, which `ssh -C` mostly compresses away:
  it cuts the bytes sent by 25-30%.
- **Flow control:** input takes priority over redraws. At most two frames await
  a terminal reply. If replies go missing, a small query checks which frames
  reached the terminal. On terminals that answer both mode queries at startup,
  large uploads also check progress at graphics chunk or text command boundaries
  about every 64 KiB. One more burst can travel while the reply comes back.
- **Text:** terminal cells, diffed against the previous frame.
- **Exit:** discards queued frames, cancels an active upload and restores local
  tty settings. Deleting the image, leaving the alternate screen and draining
  replies share a 500 ms deadline. A stalled connection can delay or prevent
  visible cleanup. With `panic = "abort"`, run `reset` after a panic.

Dependencies: `libc` and `miniz_oxide`.

## Development

Rust 1.100.1+. Warnings are errors, and clippy's pedantic, nursery and cargo lints
are enabled.

```sh
cargo clippy --all-targets && cargo test
```

To release both packages, update the version in `[workspace.package]`, refresh
`Cargo.lock`, and tag that commit with `v` followed by the version. Pushing
the tag triggers trusted publishing to crates.io from `release.yml` and to
the Python Package Index from `ci.yml`. Both use the GitHub `release` environment.

## License

[Apache-2.0] or [MIT], at your option.

[kitty graphics protocol]: https://sw.kovidgoyal.net/kitty/graphics-protocol/
[Apache-2.0]: https://github.com/fornwall/kitbuf/blob/main/LICENSE-APACHE
[MIT]: https://github.com/fornwall/kitbuf/blob/main/LICENSE-MIT
