//! Classic demoscene plasma that ripples away from the mouse pointer.
//!
//! Keys: `f` toggles the frame rate counter, `+` / `-` change the pixel size,
//! and escape or `q` asks whether to quit.

use std::f32::consts::TAU;
use std::time::Instant;

use kitbuf::{Event, Key, KeyState, Text, Window, rgb};

fn main() -> std::io::Result<()> {
    let mut window = Window::builder().scale(3).show_fps(true).open()?;
    // A cosine palette: deep blue through teal to warm orange and back.
    let palette: Vec<u32> = (0..256)
        .map(|i| {
            let t = i as f32 / 256.0;
            let channel = |phase: f32| ((0.5 + 0.5 * (TAU * (t + phase)).cos()) * 255.0) as u8;
            rgb(channel(0.0), channel(0.1), channel(0.2))
        })
        .collect();
    let start = Instant::now();

    while window.is_open() {
        for event in window.events() {
            match event {
                Event::Key(k) if k.state == KeyState::Press => match k.key {
                    Key::Escape | Key::Char('q') => window.dialog("Leave the plasma?"),
                    Key::Char('f') => window.set_show_fps(!window.show_fps()),
                    Key::Char('+' | '=') => window.set_scale(window.scale() + 1),
                    Key::Char('-') => window.set_scale(window.scale().saturating_sub(1)),
                    _ => {}
                },
                Event::Dialog { ok: true } => window.close(),
                _ => {}
            }
        }

        let t = start.elapsed().as_secs_f32();
        let (width, height) = window.size();
        let (mx, my) = window
            .mouse_pos()
            .unwrap_or((width as f32 * 0.5, height as f32 * 0.5));
        let k = 9.0 / width.min(height) as f32;
        for (y, row) in window.pixels().chunks_exact_mut(width).enumerate() {
            let fy = y as f32 * k;
            for (x, pixel) in row.iter_mut().enumerate() {
                let fx = x as f32 * k;
                let ripple = (x as f32 - mx).hypot(y as f32 - my) * k;
                let v = (fx + t).sin()
                    + (fy * 0.8 + t * 1.3).sin()
                    + ((fx + fy) * 0.6 + t * 0.7).sin()
                    + (ripple * 1.8 - t * 3.0).sin();
                *pixel = palette[((v * 0.25 + t * 0.1).rem_euclid(1.0) * 255.0) as usize];
            }
        }

        window.text(
            1,
            0,
            Text::new(" kitbuf plasma ")
                .fg(0x10_1010)
                .bg(0xff_ffff)
                .bold(),
        );
        let (_, rows) = window.cells();
        window.text(
            1,
            rows - 1,
            Text::new("esc quit · f fps · +/- pixel size").dim(),
        );
        window.present()?;
    }
    Ok(())
}
