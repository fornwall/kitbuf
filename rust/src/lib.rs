#![doc = include_str!("../README.md")]
#![cfg(unix)]

mod input;
mod kitty;
mod overlay;
mod sys;
mod window;

pub use input::{Button, Event, Key, KeyEvent, KeyState, Mods, MouseEvent, MouseKind};
pub use overlay::Text;
pub use window::{Waker, Window, WindowOptions};

/// Packs a color into the `0x00RRGGBB` pixel format.
#[must_use]
pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) << 16 | (g as u32) << 8 | b as u32
}
