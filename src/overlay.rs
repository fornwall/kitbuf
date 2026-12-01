//! Terminal text drawn over the canvas, and the OK / Cancel dialog.

use std::io::Write as _;

use crate::input::{Button, Key, KeyEvent, KeyState, MouseEvent, MouseKind};

const BOLD: u8 = 1;
const DIM: u8 = 2;
const ITALIC: u8 = 4;
const UNDERLINE: u8 = 8;
const REVERSE: u8 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Style {
    fg: Option<u32>,
    bg: Option<u32>,
    attrs: u8,
}

impl Style {
    fn sgr(self, out: &mut Vec<u8>) {
        out.extend_from_slice(b"\x1b[0");
        for (bit, code) in [
            (BOLD, 1),
            (DIM, 2),
            (ITALIC, 3),
            (UNDERLINE, 4),
            (REVERSE, 7),
        ] {
            if self.attrs & bit != 0 {
                write!(out, ";{code}").ok();
            }
        }
        for (color, base) in [(self.fg, 38), (self.bg, 48)] {
            if let Some(c) = color {
                write!(
                    out,
                    ";{base};2;{};{};{}",
                    c >> 16 & 0xff,
                    c >> 8 & 0xff,
                    c & 0xff
                )
                .ok();
            }
        }
        out.push(b'm');
    }
}

/// Styled text for [`Window::text`](crate::Window::text).
///
/// Plain strings convert into unstyled text, while the builder methods add style:
///
/// ```no_run
/// # let mut window = kitbuf::Window::open().unwrap();
/// window.text(2, 1, "plain");
/// window.text(2, 2, kitbuf::Text::new("warning").fg(0xffcc00).bold());
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    text: String,
    style: Style,
}

impl Text {
    /// Unstyled text.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            style: Style::default(),
        }
    }

    /// Sets the text color, as `0x00RRGGBB`.
    #[must_use]
    pub const fn fg(mut self, color: u32) -> Self {
        self.style.fg = Some(color);
        self
    }

    /// Sets the cell background color, as `0x00RRGGBB`. Without it the canvas shows through.
    #[must_use]
    pub const fn bg(mut self, color: u32) -> Self {
        self.style.bg = Some(color);
        self
    }

    /// Bold text.
    #[must_use]
    pub const fn bold(mut self) -> Self {
        self.style.attrs |= BOLD;
        self
    }

    /// Faint text.
    #[must_use]
    pub const fn dim(mut self) -> Self {
        self.style.attrs |= DIM;
        self
    }

    /// Italic text.
    #[must_use]
    pub const fn italic(mut self) -> Self {
        self.style.attrs |= ITALIC;
        self
    }

    /// Underlined text.
    #[must_use]
    pub const fn underline(mut self) -> Self {
        self.style.attrs |= UNDERLINE;
        self
    }

    /// Swapped foreground and background colors.
    #[must_use]
    pub const fn reverse(mut self) -> Self {
        self.style.attrs |= REVERSE;
        self
    }
}

impl From<&str> for Text {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

impl From<String> for Text {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl From<&String> for Text {
    fn from(text: &String) -> Self {
        Self::new(text.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cell {
    ch: char,
    style: Style,
}

const EMPTY: Cell = Cell {
    ch: ' ',
    style: Style {
        fg: None,
        bg: None,
        attrs: 0,
    },
};

/// Text cells drawn this frame and last frame, so that only changes are sent.
#[derive(Debug, Default)]
pub(crate) struct Overlay {
    cols: u16,
    rows: u16,
    cur: Vec<Cell>,
    prev: Vec<Cell>,
}

impl Overlay {
    /// Resizes the grid, forgetting what is on screen.
    pub(crate) fn reset(&mut self, cols: u16, rows: u16) {
        let len = usize::from(cols) * usize::from(rows);
        self.cols = cols;
        self.rows = rows;
        self.cur = vec![EMPTY; len];
        self.prev = vec![EMPTY; len];
    }

    /// Forgets what is on screen, for after it was cleared.
    pub(crate) fn forget_screen(&mut self) {
        self.prev.fill(EMPTY);
    }

    /// Draws text starting at a cell, clipped to the screen. Each char takes one cell.
    pub(crate) fn put(&mut self, col: i32, row: i32, text: &Text) {
        let row = match u16::try_from(row) {
            Ok(row) if row < self.rows => usize::from(row),
            _ => return,
        };
        let start = row * usize::from(self.cols);
        for (i, ch) in (col..i32::from(self.cols)).zip(text.text.chars()) {
            if let Ok(i) = usize::try_from(i) {
                self.cur[start + i] = Cell {
                    ch: if ch.is_control() { ' ' } else { ch },
                    style: text.style,
                };
            }
        }
    }

    /// Appends the escape sequences turning last frame's text into this frame's, then clears.
    pub(crate) fn flush(&mut self, out: &mut Vec<u8>) {
        let mut style = None;
        let width = usize::from(self.cols);
        let mut cursor = None;
        for (i, (cur, prev)) in self.cur.iter().zip(&self.prev).enumerate() {
            if cur == prev {
                continue;
            }
            if cursor != Some(i) {
                write!(out, "\x1b[{};{}H", i / width + 1, i % width + 1).ok();
            }
            if style != Some(cur.style) {
                cur.style.sgr(out);
                style = Some(cur.style);
            }
            out.extend_from_slice(cur.ch.encode_utf8(&mut [0; 4]).as_bytes());
            cursor = Some(i + 1).filter(|next| next % width != 0);
        }
        if style.is_some() {
            out.extend_from_slice(b"\x1b[0m");
        }
        std::mem::swap(&mut self.cur, &mut self.prev);
        self.cur.fill(EMPTY);
    }
}

const DIALOG_BG: u32 = 0x1a_1b26;
const DIALOG_BORDER: u32 = 0x7a_a2f7;
const DIALOG_FG: u32 = 0xc0_caf5;
const BUTTON_BG: u32 = 0x2f_334d;
const BUTTON_FOCUS_FG: u32 = 0x1a_1b26;

/// A modal OK / Cancel dialog drawn with text.
#[derive(Debug)]
pub(crate) struct Dialog {
    lines: Vec<String>,
    ok_focused: bool,
}

struct DialogLayout {
    col: i32,
    row: i32,
    width: i32,
    height: i32,
    /// Row of the buttons, with `ok` and `cancel` their columns.
    buttons: i32,
    ok: i32,
    cancel: i32,
}

const OK: &str = "   OK   ";
const CANCEL: &str = " Cancel ";

impl Dialog {
    pub(crate) fn new(message: &str) -> Self {
        Self {
            lines: message.lines().map(str::to_owned).collect(),
            ok_focused: true,
        }
    }

    fn layout(&self, cols: u16, rows: u16) -> DialogLayout {
        let text_width = self
            .lines
            .iter()
            .map(|l| l.chars().count())
            .max()
            .unwrap_or(0) as i32;
        let buttons = (OK.len() + CANCEL.len() + 2) as i32;
        let width = text_width.max(buttons) + 6;
        let height = self.lines.len() as i32 + 6;
        let col = (i32::from(cols) - width) / 2;
        let row = (i32::from(rows) - height) / 2;
        let cancel = col + width - 3 - CANCEL.len() as i32;
        DialogLayout {
            col,
            row,
            width,
            height,
            buttons: row + height - 3,
            ok: cancel - 2 - OK.len() as i32,
            cancel,
        }
    }

    pub(crate) fn draw(&self, overlay: &mut Overlay) {
        let l = self.layout(overlay.cols, overlay.rows);
        let inner = (l.width - 2) as usize;
        let border = |s: String| Text::new(s).fg(DIALOG_BORDER).bg(DIALOG_BG);
        overlay.put(l.col, l.row, &border(format!("╭{}╮", "─".repeat(inner))));
        for r in 1..l.height - 1 {
            overlay.put(
                l.col,
                l.row + r,
                &border(format!("│{}│", " ".repeat(inner))),
            );
        }
        overlay.put(
            l.col,
            l.row + l.height - 1,
            &border(format!("╰{}╯", "─".repeat(inner))),
        );
        for (i, line) in self.lines.iter().enumerate() {
            overlay.put(
                l.col + 3,
                l.row + 2 + i as i32,
                &Text::new(line).fg(DIALOG_FG).bg(DIALOG_BG),
            );
        }
        let button = |label: &str, focused: bool| {
            if focused {
                Text::new(label)
                    .fg(BUTTON_FOCUS_FG)
                    .bg(DIALOG_BORDER)
                    .bold()
            } else {
                Text::new(label).fg(DIALOG_FG).bg(BUTTON_BG)
            }
        };
        overlay.put(l.ok, l.buttons, &button(OK, self.ok_focused));
        overlay.put(l.cancel, l.buttons, &button(CANCEL, !self.ok_focused));
    }

    /// Handles a key, returning the choice if the dialog is done.
    ///
    /// Only presses count, so that holding the key that opened the dialog
    /// does not answer it once the key repeats.
    pub(crate) fn key(&mut self, event: &KeyEvent) -> Option<bool> {
        if event.state != KeyState::Press {
            return None;
        }
        match event.key {
            Key::Enter | Key::Char(' ') => return Some(self.ok_focused),
            Key::Escape | Key::Char('n') => return Some(false),
            Key::Char('y') => return Some(true),
            Key::Tab | Key::Left | Key::Right | Key::Char('h' | 'l') => {
                self.ok_focused = !self.ok_focused;
            }
            _ => {}
        }
        None
    }

    /// Handles a mouse event, returning the choice if the dialog is done.
    pub(crate) fn mouse(&mut self, event: &MouseEvent, cols: u16, rows: u16) -> Option<bool> {
        let l = self.layout(cols, rows);
        let (col, row) = (event.col, event.row);
        let hit = |start: i32, label: &str| {
            row == l.buttons && (start..start + label.len() as i32).contains(&col)
        };
        let on = if hit(l.ok, OK) {
            Some(true)
        } else if hit(l.cancel, CANCEL) {
            Some(false)
        } else {
            None
        };
        if let Some(ok) = on {
            self.ok_focused = ok;
        }
        on.filter(|_| event.kind == MouseKind::Press(Button::Left))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flush(overlay: &mut Overlay) -> String {
        let mut out = Vec::new();
        overlay.flush(&mut out);
        String::from_utf8(out).expect("utf-8")
    }

    #[test]
    fn only_changes_are_sent() {
        let mut overlay = Overlay::default();
        overlay.reset(10, 2);
        overlay.put(2, 1, &Text::new("fps").dim());
        assert_eq!(flush(&mut overlay), "\x1b[2;3H\x1b[0;2mfps\x1b[0m");
        overlay.put(2, 1, &Text::new("fps").dim());
        assert_eq!(flush(&mut overlay), "", "unchanged");
        overlay.put(2, 1, &Text::new("fp").dim());
        assert_eq!(
            flush(&mut overlay),
            "\x1b[2;5H\x1b[0m \x1b[0m",
            "erases the removed char"
        );
    }

    #[test]
    fn text_is_clipped() {
        let mut overlay = Overlay::default();
        overlay.reset(4, 1);
        overlay.put(-2, 0, &Text::new("abcdefgh").fg(0xff_0000));
        overlay.put(0, 5, &Text::new("nope"));
        assert_eq!(
            flush(&mut overlay),
            "\x1b[1;1H\x1b[0;38;2;255;0;0mcdef\x1b[0m"
        );
    }

    #[test]
    fn dialog_keys() {
        let mut dialog = Dialog::new("Quit?");
        let event = |key, state| KeyEvent {
            key,
            mods: crate::Mods::default(),
            state,
            text: None,
        };
        let press = |key| event(key, KeyState::Press);
        assert_eq!(dialog.key(&event(Key::Escape, KeyState::Repeat)), None);
        assert_eq!(dialog.key(&press(Key::Tab)), None);
        assert_eq!(
            dialog.key(&press(Key::Enter)),
            Some(false),
            "tab moved focus to cancel"
        );
        assert_eq!(dialog.key(&press(Key::Char('y'))), Some(true));
    }
}
