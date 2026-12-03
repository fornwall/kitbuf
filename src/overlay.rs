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
    const fn colors(fg: u32, bg: u32, attrs: u8) -> Self {
        Self {
            fg: Some(fg),
            bg: Some(bg),
            attrs,
        }
    }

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
            if let Some(color) = color {
                let [_, r, g, b] = color.to_be_bytes();
                write!(out, ";{base};2;{r};{g};{b}").ok();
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
#[must_use]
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
    pub const fn fg(mut self, color: u32) -> Self {
        self.style.fg = Some(color);
        self
    }

    /// Sets the cell background color, as `0x00RRGGBB`. Without it the canvas shows through.
    pub const fn bg(mut self, color: u32) -> Self {
        self.style.bg = Some(color);
        self
    }

    /// Bold text.
    pub const fn bold(mut self) -> Self {
        self.style.attrs |= BOLD;
        self
    }

    /// Faint text.
    pub const fn dim(mut self) -> Self {
        self.style.attrs |= DIM;
        self
    }

    /// Italic text.
    pub const fn italic(mut self) -> Self {
        self.style.attrs |= ITALIC;
        self
    }

    /// Underlined text.
    pub const fn underline(mut self) -> Self {
        self.style.attrs |= UNDERLINE;
        self
    }

    /// Swapped foreground and background colors.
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

    /// Discards text for a skipped frame, preserving the on-screen reference.
    pub(crate) fn discard(&mut self) {
        self.cur.fill(EMPTY);
    }

    /// Forgets what is on screen, for after it was cleared.
    pub(crate) fn forget_screen(&mut self) {
        self.prev.fill(EMPTY);
    }

    /// Draws text starting at a cell, clipped to the screen. Each char takes one cell.
    pub(crate) fn put(&mut self, col: i32, row: i32, text: &Text) {
        self.put_str(col, row, &text.text, text.style);
    }

    fn put_str(&mut self, col: i32, row: i32, text: &str, style: Style) {
        let Some(cells) = self.row(row).get_mut(col.max(0) as usize..) else {
            return;
        };
        let skip = col.min(0).unsigned_abs() as usize;
        for (cell, ch) in cells.iter_mut().zip(text.chars().skip(skip)) {
            *cell = Cell {
                ch: if ch.is_control() { ' ' } else { ch },
                style,
            };
        }
    }

    fn row(&mut self, row: i32) -> &mut [Cell] {
        if !(0..i32::from(self.rows)).contains(&row) {
            return &mut [];
        }
        let cols = usize::from(self.cols);
        let start = row as usize * cols;
        &mut self.cur[start..start + cols]
    }

    /// Appends the escape sequences turning last frame's text into this frame's, then clears.
    pub(crate) fn flush(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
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
                cur.style.sgr(&mut out);
                style = Some(cur.style);
            }
            out.extend_from_slice(cur.ch.encode_utf8(&mut [0; 4]).as_bytes());
            cursor = Some(i + 1).filter(|next| next % width != 0);
        }
        if style.is_some() {
            out.extend_from_slice(b"\x1b[0m");
        }
        std::mem::swap(&mut self.cur, &mut self.prev);
        self.discard();
        out
    }
}

const DIALOG_BG: u32 = 0x1a_1b26;
const DIALOG_BORDER: u32 = 0x7a_a2f7;
const DIALOG_FG: u32 = 0xc0_caf5;
const BUTTON_BG: u32 = 0x2f_334d;

/// A modal OK / Cancel dialog drawn with text.
#[derive(Debug)]
pub(crate) struct Dialog {
    message: Box<str>,
    width: i32,
    height: i32,
    ok_focused: bool,
}

struct DialogLayout {
    col: i32,
    row: i32,
    button_row: i32,
    /// Each button's column, label and answer.
    buttons: [(i32, &'static str, bool); 2],
}

const OK: &str = "   OK   ";
const CANCEL: &str = " Cancel ";

impl Dialog {
    pub(crate) fn new(message: &str) -> Self {
        let mut width = OK.len() + CANCEL.len() + 2;
        let mut height = 6;
        for line in message.lines() {
            width = width.max(line.chars().count());
            height += 1;
        }
        Self {
            message: message.into(),
            width: width as i32 + 6,
            height,
            ok_focused: true,
        }
    }

    fn layout(&self, cols: u16, rows: u16) -> DialogLayout {
        let col = (i32::from(cols) - self.width) / 2;
        let row = (i32::from(rows) - self.height) / 2;
        let cancel = col + self.width - 3 - CANCEL.len() as i32;
        let ok = cancel - 2 - OK.len() as i32;
        DialogLayout {
            col,
            row,
            button_row: row + self.height - 3,
            buttons: [(ok, OK, true), (cancel, CANCEL, false)],
        }
    }

    pub(crate) fn draw(&self, overlay: &mut Overlay) {
        let l = self.layout(overlay.cols, overlay.rows);
        let cols = i32::from(overlay.cols);
        let right = l.col + self.width - 1;
        let bottom = l.row + self.height - 1;
        let border = Style::colors(DIALOG_BORDER, DIALOG_BG, 0);
        for y in l.row.max(0)..=bottom.min(i32::from(overlay.rows) - 1) {
            let (left_ch, fill, right_ch) = if y == l.row {
                ('╭', '─', '╮')
            } else if y == bottom {
                ('╰', '─', '╯')
            } else {
                ('│', ' ', '│')
            };
            let visible =
                &mut overlay.row(y)[l.col.max(0) as usize..(right + 1).min(cols) as usize];
            visible.fill(Cell {
                ch: fill,
                style: border,
            });
            if l.col >= 0 {
                visible[0].ch = left_ch;
            }
            if right < cols {
                visible[visible.len() - 1].ch = right_ch;
            }
        }
        let text = Style::colors(DIALOG_FG, DIALOG_BG, 0);
        for (i, line) in self.message.lines().enumerate() {
            overlay.put_str(l.col + 3, l.row + 2 + i as i32, line, text);
        }
        let focused = Style::colors(DIALOG_BG, DIALOG_BORDER, BOLD);
        let normal = Style::colors(DIALOG_FG, BUTTON_BG, 0);
        for (col, label, ok) in l.buttons {
            let style = if ok == self.ok_focused {
                focused
            } else {
                normal
            };
            overlay.put_str(col, l.button_row, label, style);
        }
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
                self.ok_focused.toggle();
            }
            _ => {}
        }
        None
    }

    /// Handles a mouse event, returning the choice if the dialog is done.
    pub(crate) fn mouse(&mut self, event: &MouseEvent, cols: u16, rows: u16) -> Option<bool> {
        let l = self.layout(cols, rows);
        if event.row != l.button_row {
            return None;
        }
        let (_, _, ok) = l
            .buttons
            .into_iter()
            .find(|&(col, label, _)| (col..col + label.len() as i32).contains(&event.col))?;
        self.ok_focused = ok;
        (event.kind == MouseKind::Press(Button::Left)).then_some(ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diffs_visible_cells() {
        let mut overlay = Overlay::default();
        overlay.reset(4, 2);
        let red = |text| Text::new(text).fg(0xff_0000);
        overlay.put(-2, 1, &red("abcdefgh"));
        overlay.put(0, 2, &red("off screen"));
        assert_eq!(overlay.flush(), b"\x1b[2;1H\x1b[0;38;2;255;0;0mcdef\x1b[0m");

        overlay.put(0, 1, &red("cdef"));
        assert!(overlay.flush().is_empty(), "same visible cells");
        overlay.put(0, 1, &red("cde"));
        assert_eq!(
            overlay.flush(),
            b"\x1b[2;4H\x1b[0m \x1b[0m",
            "erase the removed cell"
        );
    }

    #[test]
    fn dialog_cells_clip_to_the_screen() {
        let mut overlay = Overlay::default();
        let dialog = Dialog::new("One\r\nTwo");
        overlay.reset(24, 8);
        dialog.draw(&mut overlay);
        let line = |cells: &[Cell]| cells.iter().map(|cell| cell.ch).collect::<String>();
        assert_eq!(line(overlay.row(0)), "╭──────────────────────╮");
        assert_eq!(line(overlay.row(3)), "│  Two                 │");
        assert_eq!(line(overlay.row(7)), "╰──────────────────────╯");
        assert_eq!(overlay.row(5)[3].style.attrs, BOLD, "OK has focus");

        overlay.reset(4, 2);
        dialog.draw(&mut overlay);
        assert!(
            overlay
                .cur
                .iter()
                .all(|cell| cell.ch == ' ' && cell.style.bg == Some(DIALOG_BG)),
            "only the interior is visible"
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

    #[test]
    fn dialog_mouse_hits_only_button_cells() {
        let mut dialog = Dialog::new("Quit?");
        let click = MouseKind::Press(Button::Left);
        let mut mouse = |col, row, kind| {
            let event = MouseEvent {
                x: 0.0,
                y: 0.0,
                col,
                row,
                kind,
                mods: crate::Mods::default(),
            };
            dialog.mouse(&event, 24, 7)
        };
        assert_eq!(mouse(3, 4, click), Some(true), "first cell of OK");
        assert_eq!(mouse(11, 4, click), None, "gap between buttons");
        assert_eq!(mouse(20, 3, click), None, "above Cancel");
        assert_eq!(mouse(13, 4, click), Some(false), "first cell of Cancel");
        assert_eq!(mouse(10, 4, click), Some(true), "last cell of OK");
        assert_eq!(
            mouse(20, 4, MouseKind::Move),
            None,
            "hover only moves focus"
        );
        assert!(!dialog.ok_focused, "last cell of Cancel has focus");
    }
}
