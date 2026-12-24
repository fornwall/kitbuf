//! Terminal text drawn over the canvas, and the OK / Cancel dialog.

use std::io::Write as _;

use crate::input::{Button, Key, KeyEvent, KeyState, MouseEvent, MouseKind};

const BOLD: u8 = 1;
const DIM: u8 = 2;
const ITALIC: u8 = 4;
const UNDERLINE: u8 = 8;
const REVERSE: u8 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Style {
    fg: Option<u32>,
    bg: Option<u32>,
    attrs: u8,
}

impl Style {
    const PLAIN: Self = Self {
        fg: None,
        bg: None,
        attrs: 0,
    };

    const fn colors(fg: u32, bg: u32, attrs: u8) -> Self {
        Self {
            fg: Some(fg),
            bg: Some(bg),
            attrs,
        }
    }

    fn sgr(self, out: &mut Vec<u8>) {
        out.extend_from_slice(b"\x1b[0");
        for (bit, sgr) in [
            (BOLD, b";1"),
            (DIM, b";2"),
            (ITALIC, b";3"),
            (UNDERLINE, b";4"),
            (REVERSE, b";7"),
        ] {
            if self.attrs & bit != 0 {
                out.extend_from_slice(sgr);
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
/// Plain strings convert into unstyled text, while the builder methods add
/// style. It borrows the string, which the window copies:
///
/// ```no_run
/// # let mut window = kitbuf::Window::open(Default::default()).unwrap();
/// window.text(2, 1, "plain");
/// window.text(2, 2, kitbuf::Text::new("warning").fg(0xffcc00).bold());
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use]
pub struct Text<'a> {
    text: &'a str,
    style: Style,
}

impl<'a> Text<'a> {
    /// Unstyled text.
    pub const fn new(text: &'a str) -> Self {
        Self {
            text,
            style: Style::PLAIN,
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

impl<'a> From<&'a str> for Text<'a> {
    fn from(text: &'a str) -> Self {
        Self::new(text)
    }
}

impl<'a> From<&'a String> for Text<'a> {
    fn from(text: &'a String) -> Self {
        Self::new(text)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Cell {
    ch: char,
    style: Style,
}

const EMPTY: Cell = Cell {
    ch: ' ',
    style: Style::PLAIN,
};

/// Text cells drawn this frame and last frame, so that only changes are sent.
#[derive(Debug, Default)]
pub(crate) struct Overlay {
    cols: u16,
    rows: u16,
    // Allocate cells only for rows that receive text.
    lines: Vec<Line>,
    /// The style last sent, which the terminal keeps between frames.
    style: Option<Style>,
}

#[derive(Debug, Default)]
struct Line {
    cur: Vec<Cell>,
    prev: Vec<Cell>,
}

impl Overlay {
    /// Resizes the grid, forgetting what is on screen.
    pub(crate) fn reset(&mut self, cols: u16, rows: u16) {
        self.cols = cols;
        self.rows = rows;
        self.lines.clear();
    }

    /// Discards text for a skipped frame, preserving the on-screen reference.
    pub(crate) fn discard(&mut self) {
        for line in &mut self.lines {
            line.cur.clear();
        }
    }

    /// Forgets what is on screen, for after it was cleared and its style reset.
    pub(crate) fn forget_screen(&mut self) {
        self.style = None;
        for line in &mut self.lines {
            line.prev.clear();
        }
    }

    /// Draws text starting at a cell, clipped to the screen. Each char takes one cell.
    pub(crate) fn put(&mut self, col: i32, row: i32, Text { text, style }: Text<'_>) {
        // The byte length bounds the number of cells even for non-ASCII text.
        let cells = self.cells(row, col, text.len());
        let skip = col.min(0).unsigned_abs() as usize;
        for (cell, ch) in cells.iter_mut().zip(text.chars().skip(skip)) {
            *cell = Cell {
                ch: if ch.is_control() { ' ' } else { ch },
                style,
            };
        }
    }

    /// The visible part of a run of cells in this frame.
    fn cells(&mut self, row: i32, col: i32, len: usize) -> &mut [Cell] {
        let start = col.max(0) as usize;
        let end = len
            .saturating_add_signed(col as isize)
            .min(usize::from(self.cols));
        if start >= end || !(0..i32::from(self.rows)).contains(&row) {
            return &mut [];
        }
        let row = row as usize;
        if self.lines.len() <= row {
            self.lines.resize_with(row + 1, Line::default);
        }
        let cells = &mut self.lines[row].cur;
        if cells.len() < end {
            cells.resize(end, EMPTY);
        }
        &mut cells[start..end]
    }

    /// Appends the escape sequences turning last frame's text into this frame's, then clears.
    pub(crate) fn flush(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        for (row, Line { cur, prev }) in self.lines.iter_mut().enumerate() {
            if cur == prev {
                cur.clear();
                continue;
            }
            // The column of the cursor, once it is in this row.
            let mut cursor = None;
            for col in 0..cur.len().max(prev.len()) {
                let cell = cur.get(col).unwrap_or(&EMPTY);
                if cell == prev.get(col).unwrap_or(&EMPTY) {
                    continue;
                }
                if cursor.is_none() {
                    write!(out, "\x1b[{};{}H", row + 1, col + 1).ok();
                } else if cursor != Some(col) {
                    write!(out, "\x1b[{}G", col + 1).ok();
                }
                if self.style != Some(cell.style) {
                    cell.style.sgr(&mut out);
                    self.style = Some(cell.style);
                }
                out.extend_from_slice(cell.ch.encode_utf8(&mut [0; 4]).as_bytes());
                cursor = Some(col + 1);
            }
            std::mem::swap(cur, prev);
            cur.clear();
        }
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
    pub(crate) ok_focused: bool,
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

    /// Centers the box. If it is larger than the screen, the start of the
    /// message and the buttons stay visible.
    fn layout(&self, cols: u16, rows: u16) -> DialogLayout {
        let (cols, rows) = (i32::from(cols), i32::from(rows));
        let col = ((cols - self.width) / 2).max(-3);
        let row = ((rows - self.height) / 2).max(-2);
        let cancel = (col + self.width - 3).min(cols) - CANCEL.len() as i32;
        let ok = cancel - 2 - OK.len() as i32;
        DialogLayout {
            col,
            row,
            button_row: (row + self.height - 3).min(rows - 1),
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
            let visible = overlay.cells(y, l.col, self.width as usize);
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
        let style = Style::colors(DIALOG_FG, DIALOG_BG, 0);
        for (i, line) in self.message.lines().enumerate() {
            overlay.put(l.col + 3, l.row + 2 + i as i32, Text { text: line, style });
        }
        let focused = Style::colors(DIALOG_BG, DIALOG_BORDER, BOLD);
        let normal = Style::colors(DIALOG_FG, BUTTON_BG, 0);
        for (col, label, ok) in l.buttons {
            let style = if ok == self.ok_focused {
                focused
            } else {
                normal
            };
            overlay.put(col, l.button_row, Text { text: label, style });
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
        overlay.put(-2, 1, red("abcdefgh"));
        overlay.put(0, 2, red("off screen"));
        assert_eq!(overlay.flush(), b"\x1b[2;1H\x1b[0;38;2;255;0;0mcdef");

        overlay.put(0, 1, red("cdef"));
        assert!(overlay.flush().is_empty(), "same visible cells");
        overlay.put(0, 1, red("cxef"));
        assert_eq!(overlay.flush(), b"\x1b[2;2Hx", "the style is still set");
        overlay.put(0, 1, red("cxe"));
        assert_eq!(
            overlay.flush(),
            b"\x1b[2;4H\x1b[0m ",
            "erase the removed cell"
        );
        overlay.put(0, 1, red("axb"));
        assert_eq!(
            overlay.flush(),
            b"\x1b[2;1H\x1b[0;38;2;255;0;0ma\x1b[3Gb",
            "stay in the row"
        );
    }

    #[test]
    fn skipped_frames_and_screen_clears_preserve_the_right_text() {
        let mut overlay = Overlay::default();
        overlay.reset(4, 3);
        let put = |overlay: &mut Overlay| {
            overlay.put(3, 0, Text::new("x"));
            overlay.put(0, 1, Text::new("y"));
        };
        put(&mut overlay);
        let draw = b"\x1b[1;4H\x1b[0mx\x1b[2;1Hy";
        assert_eq!(
            overlay.flush(),
            draw,
            "position the cursor across a row boundary"
        );
        overlay.put(0, 2, Text::new("skip"));
        overlay.discard();
        put(&mut overlay);
        assert!(
            overlay.flush().is_empty(),
            "the screen still shows the last presented frame"
        );
        put(&mut overlay);
        overlay.forget_screen();
        assert_eq!(
            overlay.flush(),
            draw,
            "redraw pending text after a screen clear"
        );
        assert_eq!(overlay.flush(), b"\x1b[1;4H \x1b[2;1H ");
        assert!(overlay.flush().is_empty(), "both rows have been erased");
    }

    #[test]
    fn dialog_fits_the_screen() {
        let draw = |message, cols, rows| {
            let mut overlay = Overlay::default();
            overlay.reset(cols, rows);
            Dialog::new(message).draw(&mut overlay);
            overlay
        };
        let line = |overlay: &Overlay, row: usize| {
            let cells = overlay.lines[row].cur.iter();
            cells.map(|cell| cell.ch).collect::<String>()
        };
        let overlay = draw("One\r\nTwo", 24, 8);
        assert_eq!(line(&overlay, 0), "╭──────────────────────╮");
        assert_eq!(line(&overlay, 3), "│  Two                 │");
        assert_eq!(line(&overlay, 7), "╰──────────────────────╯");
        assert_eq!(overlay.lines[5].cur[3].style.attrs, BOLD, "OK has focus");

        // The start of a large message and the buttons stay visible.
        let overlay = draw("Wider than the screen\n2\n3\nTaller", 20, 4);
        assert_eq!(line(&overlay, 0), "Wider than the scree");
        assert_eq!(line(&overlay, 3), "Ta   OK      Cancel ");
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
