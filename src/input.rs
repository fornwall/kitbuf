//! Input events and the parser turning terminal bytes into them.

use crate::sys::TermSize;

/// An event from [`Window::next_event`](crate::Window::next_event).
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Time to draw a frame and [`present`](crate::Window::present) it.
    ///
    /// It comes for every frame, unless
    /// [`set_continuous`](crate::Window::set_continuous) turned that off.
    Redraw,
    /// A key was pressed, repeated or released.
    Key(KeyEvent),
    /// The mouse moved, a button changed state or the wheel scrolled.
    Mouse(MouseEvent),
    /// The canvas changed size. The pixel buffer has already been resized and cleared.
    Resize {
        /// New canvas width in pixels.
        width: usize,
        /// New canvas height in pixels.
        height: usize,
    },
    /// The terminal gained (`true`) or lost (`false`) focus.
    Focus(bool),
    /// The dialog opened with [`Window::dialog`](crate::Window::dialog) was closed.
    Dialog {
        /// Whether OK (rather than Cancel) was chosen.
        ok: bool,
    },
}

/// A keyboard event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEvent {
    /// The key, without shift applied: shift+a is `Key::Char('a')` with `mods.shift` set.
    pub key: Key,
    /// Modifiers held during the event.
    pub mods: Mods,
    /// Whether this is a press, a repeat or a release.
    pub state: KeyState,
    /// The text this key press produced, if any (`"A"` for shift+a).
    pub text: Option<String>,
}

/// Whether a key went down, auto-repeated or went up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyState {
    /// The key went down.
    Press,
    /// The key is held and auto-repeating.
    Repeat,
    /// The key went up.
    Release,
}

/// A key on the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    /// A character key, lowercase for letters.
    Char(char),
    /// Enter / return.
    Enter,
    /// Tab.
    Tab,
    /// Backspace.
    Backspace,
    /// Escape.
    Escape,
    /// Arrow up.
    Up,
    /// Arrow down.
    Down,
    /// Arrow left.
    Left,
    /// Arrow right.
    Right,
    /// Home.
    Home,
    /// End.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Insert.
    Insert,
    /// Delete.
    Delete,
    /// Function key F1 to F35.
    F(u8),
    /// Either shift key.
    Shift,
    /// Either control key.
    Ctrl,
    /// Either alt / option key.
    Alt,
    /// Either super / command / windows key.
    Super,
    /// Caps lock.
    CapsLock,
    /// A key without a dedicated variant, identified by its kitty keyboard protocol code.
    Other(u32),
}

/// Modifier keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one flag per modifier key reads best"
)]
pub struct Mods {
    /// Shift is held.
    pub shift: bool,
    /// Control is held.
    pub ctrl: bool,
    /// Alt / option is held.
    pub alt: bool,
    /// Super / command / windows is held, as for [`Key::Super`]. Named with
    /// a suffix since `super` is a keyword.
    pub super_key: bool,
}

/// A mouse event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouseEvent {
    /// What happened.
    pub kind: MouseKind,
    /// Horizontal canvas position in pixels (fractional when the canvas is scaled).
    pub x: f32,
    /// Vertical canvas position in pixels (fractional when the canvas is scaled).
    pub y: f32,
    /// Terminal column under the pointer, for use with [`Window::text`](crate::Window::text).
    pub col: i32,
    /// Terminal row under the pointer.
    pub row: i32,
    /// Modifiers held during the event.
    pub mods: Mods,
}

/// The kind of a [`MouseEvent`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MouseKind {
    /// A button went down.
    Press(Button),
    /// A button went up.
    Release(Button),
    /// The pointer moved, with or without buttons held.
    Move,
    /// The wheel scrolled: `dy` is negative for up and `dx` negative for left.
    Scroll {
        /// Horizontal scroll steps.
        dx: f32,
        /// Vertical scroll steps.
        dy: f32,
    },
}

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Button {
    /// Primary button.
    Left,
    /// Middle button / wheel click.
    Middle,
    /// Secondary button.
    Right,
    /// Back side button.
    Back,
    /// Forward side button.
    Forward,
}

/// A mouse event in terminal coordinates, before mapping to the canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RawMouse {
    pub kind: MouseKind,
    /// Position in pixels with pixel mouse reporting (mode 1016), else one based cells.
    pub x: u32,
    pub y: u32,
    pub mods: Mods,
}

/// Something parsed from the terminal: user input or a reply to a query.
#[derive(Debug, PartialEq)]
pub(crate) enum Input {
    Key(KeyEvent),
    Mouse(RawMouse),
    Focus(bool),
    /// Terminal size, from an in-band resize report (mode 2048) or polling.
    Resize(TermSize),
    /// Reply to `CSI 16 t`: the size of a cell in pixels.
    CellSize {
        width: u16,
        height: u16,
    },
    /// Kitty graphics reply: image id and message (`OK` on success).
    Graphics {
        id: u32,
        message: String,
    },
    /// XTVERSION reply: terminal name and version, like `kitty(0.51.1)`.
    Version(String),
    /// Reply to the kitty keyboard flags query.
    KeyboardFlags,
    /// DECRPM reply: mode and status (0 = unknown mode).
    Mode {
        mode: u32,
        status: u32,
    },
    /// Primary device attributes, used as a sentinel after queries.
    DeviceAttributes,
    /// Device status report reply, used to acknowledge frames.
    StatusOk,
}

const ESC: u8 = 0x1b;

/// Incremental parser of terminal input.
#[derive(Debug, Default)]
pub(crate) struct Parser {
    buf: Vec<u8>,
}

impl Parser {
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Parses everything complete in the buffer. With `flush`, a trailing lone
    /// escape byte is reported as the escape key instead of waiting for more.
    pub(crate) fn parse(&mut self, flush: bool, out: &mut Vec<Input>) {
        let mut pos = 0;
        while pos < self.buf.len() {
            match parse_one(&self.buf[pos..]) {
                Step::Done(len, input) => {
                    pos += len;
                    out.extend(input);
                }
                Step::Incomplete => {
                    if flush && self.buf.len() - pos == 1 && self.buf[pos] == ESC {
                        out.push(key_press(Key::Escape, Mods::default(), None));
                        pos += 1;
                    }
                    break;
                }
            }
        }
        self.buf.drain(..pos);
    }

    pub(crate) const fn has_pending(&self) -> bool {
        !self.buf.is_empty()
    }
}

enum Step {
    Done(usize, Option<Input>),
    Incomplete,
}

const fn key_press(key: Key, mods: Mods, text: Option<String>) -> Input {
    Input::Key(KeyEvent {
        key,
        mods,
        state: KeyState::Press,
        text,
    })
}

fn parse_one(b: &[u8]) -> Step {
    match b[0] {
        ESC => parse_escape(b),
        b'\r' | b'\n' => Step::Done(1, Some(key_press(Key::Enter, Mods::default(), None))),
        b'\t' => Step::Done(1, Some(key_press(Key::Tab, Mods::default(), None))),
        0x7f | 0x08 => Step::Done(1, Some(key_press(Key::Backspace, Mods::default(), None))),
        0 => Step::Done(1, Some(key_press(Key::Char(' '), ctrl(), None))),
        c @ 1..=26 => Step::Done(
            1,
            Some(key_press(Key::Char(char::from(b'a' + c - 1)), ctrl(), None)),
        ),
        c if c < 0x20 => Step::Done(1, None),
        _ => parse_utf8(b),
    }
}

const fn ctrl() -> Mods {
    Mods {
        shift: false,
        ctrl: true,
        alt: false,
        super_key: false,
    }
}

/// A character key in legacy (non kitty protocol) input, with shift if uppercase.
fn parse_utf8(b: &[u8]) -> Step {
    let len = match b[0] {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => return Step::Done(1, None),
    };
    if b.len() < len {
        return Step::Incomplete;
    }
    let Some(c) = std::str::from_utf8(&b[..len])
        .ok()
        .and_then(|s| s.chars().next())
    else {
        return Step::Done(1, None);
    };
    let lower = c.to_lowercase().next().unwrap_or(c);
    let mods = Mods {
        shift: lower != c,
        ..Mods::default()
    };
    let key = key_press(Key::Char(lower), mods, Some(c.to_string()));
    Step::Done(len, Some(key))
}

fn parse_escape(b: &[u8]) -> Step {
    let Some(&kind) = b.get(1) else {
        return Step::Incomplete;
    };
    match kind {
        b'[' => parse_csi(b),
        b'_' | b'P' | b']' | b'^' | b'X' => parse_string(b),
        b'O' => match b.get(2) {
            None => Step::Incomplete,
            Some(&f) => Step::Done(3, letter_key(f, Mods::default(), KeyState::Press)),
        },
        ESC => Step::Done(1, Some(key_press(Key::Escape, Mods::default(), None))),
        _ => match parse_one(&b[1..]) {
            Step::Incomplete => Step::Incomplete,
            Step::Done(len, Some(Input::Key(mut k))) => {
                k.mods.alt = true;
                Step::Done(len + 1, Some(Input::Key(k)))
            }
            Step::Done(len, _) => Step::Done(len + 1, None),
        },
    }
}

/// Parses an APC, DCS, OSC, PM or SOS string terminated by ST (or BEL).
fn parse_string(b: &[u8]) -> Step {
    let body_start = 2;
    let mut i = body_start;
    while i < b.len() {
        if b[i] == 0x07 {
            return Step::Done(i + 1, string_input(b[1], &b[body_start..i]));
        }
        if b[i] == ESC {
            return match b.get(i + 1) {
                None => Step::Incomplete,
                Some(b'\\') => Step::Done(i + 2, string_input(b[1], &b[body_start..i])),
                // A new escape sequence aborts the string.
                Some(_) => Step::Done(i, None),
            };
        }
        i += 1;
    }
    Step::Incomplete
}

fn string_input(kind: u8, body: &[u8]) -> Option<Input> {
    let body = std::str::from_utf8(body).ok()?;
    if kind == b'P' {
        return body
            .strip_prefix(">|")
            .map(|v| Input::Version(v.to_owned()));
    }
    let rest = body.strip_prefix('G').filter(|_| kind == b'_')?;
    let (keys, message) = rest.split_once(';')?;
    let id = keys
        .split(',')
        .find_map(|kv| kv.strip_prefix("i="))?
        .parse()
        .ok()?;
    Some(Input::Graphics {
        id,
        message: message.to_owned(),
    })
}

/// A parsed control sequence parameter list: `;` separated fields of `:` separated values.
struct Params<'a>(&'a str);

impl Params<'_> {
    fn field(&self, index: usize) -> &str {
        self.0.split(';').nth(index).unwrap_or("")
    }

    /// Sub value of a field, or `None` if missing or empty.
    fn get(&self, index: usize, sub: usize) -> Option<u32> {
        self.field(index)
            .split(':')
            .nth(sub)
            .and_then(|v| v.parse().ok())
    }

    fn or(&self, index: usize, default: u32) -> u32 {
        self.get(index, 0).unwrap_or(default)
    }
}

fn parse_csi(b: &[u8]) -> Step {
    let mut i = 2;
    let prefix = match b.get(i) {
        None => return Step::Incomplete,
        Some(&c @ (b'<' | b'=' | b'>' | b'?')) => {
            i += 1;
            Some(c)
        }
        Some(_) => None,
    };
    let params_start = i;
    while i < b.len() && (0x30..=0x3f).contains(&b[i]) {
        i += 1;
    }
    let params_end = i;
    while i < b.len() && (0x20..=0x2f).contains(&b[i]) {
        i += 1;
    }
    let Some(&fin) = b.get(i) else {
        return Step::Incomplete;
    };
    let len = i + 1;
    if !(0x40..=0x7e).contains(&fin) {
        return Step::Done(len, None);
    }
    let params = Params(std::str::from_utf8(&b[params_start..params_end]).unwrap_or(""));
    let intermediates = &b[params_end..i];
    Step::Done(len, csi_input(prefix, &params, intermediates, fin))
}

fn csi_input(prefix: Option<u8>, p: &Params<'_>, intermediates: &[u8], fin: u8) -> Option<Input> {
    match (prefix, intermediates, fin) {
        (Some(b'<'), [], b'M' | b'm') => mouse(p, fin == b'm'),
        (Some(b'?'), [], b'u') => Some(Input::KeyboardFlags),
        (Some(b'?'), [], b'c') => Some(Input::DeviceAttributes),
        (Some(b'?'), [b'$'], b'y') => Some(Input::Mode {
            mode: p.or(0, 0),
            status: p.or(1, 0),
        }),
        (None, [], b'n') if p.or(0, 1) == 0 => Some(Input::StatusOk),
        (None, [], b't') => window_report(p),
        (None, [], b'I') => Some(Input::Focus(true)),
        (None, [], b'O') => Some(Input::Focus(false)),
        (None, [], b'Z') => {
            let mods = Mods {
                shift: true,
                ..Mods::default()
            };
            Some(key_press(Key::Tab, mods, None))
        }
        (None, [], b'u') => kitty_key(p),
        (None, [], b'~') => {
            let key = tilde_key(p.or(0, 0))?;
            let (mods, state) = mods_and_state(p);
            Some(Input::Key(KeyEvent {
                key,
                mods,
                state,
                text: None,
            }))
        }
        (None, [], _) => {
            let (mods, state) = mods_and_state(p);
            letter_key(fin, mods, state)
        }
        _ => None,
    }
}

fn window_report(p: &Params<'_>) -> Option<Input> {
    let n = |i| u16::try_from(p.or(i, 0)).unwrap_or(u16::MAX);
    match p.or(0, 0) {
        48 => Some(Input::Resize(TermSize {
            rows: n(1),
            cols: n(2),
            height_px: n(3),
            width_px: n(4),
        })),
        6 => Some(Input::CellSize {
            height: n(1),
            width: n(2),
        }),
        _ => None,
    }
}

fn mouse(p: &Params<'_>, release: bool) -> Option<Input> {
    let code = p.get(0, 0)?;
    let x = p.get(1, 0)?;
    let y = p.get(2, 0)?;
    let mods = Mods {
        shift: code & 4 != 0,
        alt: code & 8 != 0,
        ctrl: code & 16 != 0,
        super_key: false,
    };
    let low = code & 3;
    let kind = if code & 64 != 0 {
        let (dx, dy) = match low {
            0 => (0.0, -1.0),
            1 => (0.0, 1.0),
            2 => (-1.0, 0.0),
            _ => (1.0, 0.0),
        };
        MouseKind::Scroll { dx, dy }
    } else if code & 32 != 0 {
        MouseKind::Move
    } else {
        let button = match (code & 128 != 0, low) {
            (false, 0) => Button::Left,
            (false, 1) => Button::Middle,
            (false, 2) => Button::Right,
            (true, 0) => Button::Back,
            (true, 1) => Button::Forward,
            _ => return None,
        };
        if release {
            MouseKind::Release(button)
        } else {
            MouseKind::Press(button)
        }
    };
    Some(Input::Mouse(RawMouse { kind, x, y, mods }))
}

fn mods_and_state(p: &Params<'_>) -> (Mods, KeyState) {
    let bits = p.get(1, 0).unwrap_or(1).saturating_sub(1);
    let mods = Mods {
        shift: bits & 1 != 0,
        alt: bits & 2 != 0,
        ctrl: bits & 4 != 0,
        super_key: bits & 8 != 0,
    };
    let state = match p.get(1, 1) {
        Some(2) => KeyState::Repeat,
        Some(3) => KeyState::Release,
        _ => KeyState::Press,
    };
    (mods, state)
}

const fn letter_key(fin: u8, mods: Mods, state: KeyState) -> Option<Input> {
    let key = match fin {
        b'A' => Key::Up,
        b'B' => Key::Down,
        b'C' => Key::Right,
        b'D' => Key::Left,
        b'F' => Key::End,
        b'H' => Key::Home,
        b'P' => Key::F(1),
        b'Q' => Key::F(2),
        b'R' => Key::F(3),
        b'S' => Key::F(4),
        _ => return None,
    };
    Some(Input::Key(KeyEvent {
        key,
        mods,
        state,
        text: None,
    }))
}

const fn tilde_key(code: u32) -> Option<Key> {
    Some(match code {
        2 => Key::Insert,
        3 => Key::Delete,
        5 => Key::PageUp,
        6 => Key::PageDown,
        7 => Key::Home,
        8 => Key::End,
        11..=15 => Key::F((code - 10) as u8),
        17..=21 => Key::F((code - 11) as u8),
        23..=26 => Key::F((code - 12) as u8),
        28 | 29 => Key::F((code - 13) as u8),
        31..=34 => Key::F((code - 14) as u8),
        _ => return None,
    })
}

/// Maps a kitty keyboard protocol key code to a key.
fn kitty_code(code: u32) -> Key {
    match code {
        9 => Key::Tab,
        13 | 57414 => Key::Enter,
        27 => Key::Escape,
        8 | 127 => Key::Backspace,
        57358 => Key::CapsLock,
        57376..=57398 => Key::F((code - 57376 + 13) as u8),
        57399..=57408 => Key::Char(char::from(b'0' + (code - 57399) as u8)),
        57409 => Key::Char('.'),
        57410 => Key::Char('/'),
        57411 => Key::Char('*'),
        57412 => Key::Char('-'),
        57413 => Key::Char('+'),
        57415 => Key::Char('='),
        57417 => Key::Left,
        57418 => Key::Right,
        57419 => Key::Up,
        57420 => Key::Down,
        57421 => Key::PageUp,
        57422 => Key::PageDown,
        57423 => Key::Home,
        57424 => Key::End,
        57425 => Key::Insert,
        57426 => Key::Delete,
        57441 | 57447 => Key::Shift,
        57442 | 57448 => Key::Ctrl,
        57443 | 57449 => Key::Alt,
        57444 | 57450 => Key::Super,
        _ => char::from_u32(code)
            .filter(|c| !c.is_control())
            .map_or(Key::Other(code), Key::Char),
    }
}

fn kitty_key(p: &Params<'_>) -> Option<Input> {
    let key = kitty_code(p.get(0, 0)?);
    let (mods, state) = mods_and_state(p);
    let text: String = p
        .field(2)
        .split(':')
        .filter_map(|c| c.parse().ok().and_then(char::from_u32))
        .collect();
    let text = (!text.is_empty()).then_some(text);
    Some(Input::Key(KeyEvent {
        key,
        mods,
        state,
        text,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Mods = Mods {
        shift: false,
        ctrl: false,
        alt: false,
        super_key: false,
    };
    const SHIFT: Mods = Mods {
        shift: true,
        ..NONE
    };
    const CTRL: Mods = Mods { ctrl: true, ..NONE };
    const ALT: Mods = Mods { alt: true, ..NONE };

    fn parse(bytes: &[u8]) -> Vec<Input> {
        let mut parser = Parser::default();
        parser.push(bytes);
        let mut out = Vec::new();
        parser.parse(false, &mut out);
        out
    }

    fn key(input: &Input) -> &KeyEvent {
        match input {
            Input::Key(k) => k,
            other => panic!("expected key, got {other:?}"),
        }
    }

    #[test]
    fn keys() {
        use KeyState::{Press, Release, Repeat};
        let kitty = "\x1b[97;2;65u\x1b[97;2:3u\x1b[99;5u\x1b[27u\x1b[57441;2u";
        let functional = "\x1b[A\x1b[1;5:2C\x1b[3~\x1b[15;1:3~\x1b[13~";
        let legacy = "x\rÅ\x03\x1bb";
        let out = parse(format!("{kitty}{functional}{legacy}").as_bytes());
        let keys: Vec<_> = out
            .iter()
            .map(|i| {
                let k = key(i);
                (k.key, k.mods, k.state, k.text.as_deref())
            })
            .collect();
        assert_eq!(
            keys,
            [
                (Key::Char('a'), SHIFT, Press, Some("A")),
                (Key::Char('a'), SHIFT, Release, None),
                (Key::Char('c'), CTRL, Press, None),
                (Key::Escape, NONE, Press, None),
                (Key::Shift, SHIFT, Press, None),
                (Key::Up, NONE, Press, None),
                (Key::Right, CTRL, Repeat, None),
                (Key::Delete, NONE, Press, None),
                (Key::F(5), NONE, Release, None),
                (Key::F(3), NONE, Press, None),
                (Key::Char('x'), NONE, Press, Some("x")),
                (Key::Enter, NONE, Press, None),
                (Key::Char('å'), SHIFT, Press, Some("Å")),
                (Key::Char('c'), CTRL, Press, None),
                (Key::Char('b'), ALT, Press, Some("b")),
            ]
        );
    }

    #[test]
    fn mouse() {
        let out = parse(b"\x1b[<0;100;200M\x1b[<0;100;200m\x1b[<35;5;6M\x1b[<65;1;1M\x1b[<18;1;1M");
        let events: Vec<_> = out
            .iter()
            .map(|i| match i {
                Input::Mouse(m) => (m.kind, m.x, m.y, m.mods),
                other => panic!("expected mouse, got {other:?}"),
            })
            .collect();
        assert_eq!(
            events,
            [
                (MouseKind::Press(Button::Left), 100, 200, NONE),
                (MouseKind::Release(Button::Left), 100, 200, NONE),
                (MouseKind::Move, 5, 6, NONE),
                (MouseKind::Scroll { dx: 0.0, dy: 1.0 }, 1, 1, NONE),
                (MouseKind::Press(Button::Right), 1, 1, CTRL),
            ]
        );
    }

    #[test]
    fn replies() {
        let out = parse(b"\x1b_Gi=31;OK\x1b\\\x1b[?27u\x1b[?1016;2$y\x1b[48;50;120;1000;1200t\x1b[6;20;10t\x1b[?62;4c\x1b[0n\x1b[I\x1bP>|kitty(0.51.1)\x1b\\");
        assert_eq!(
            out,
            [
                Input::Graphics {
                    id: 31,
                    message: "OK".into()
                },
                Input::KeyboardFlags,
                Input::Mode {
                    mode: 1016,
                    status: 2
                },
                Input::Resize(TermSize {
                    cols: 120,
                    rows: 50,
                    width_px: 1200,
                    height_px: 1000
                }),
                Input::CellSize {
                    width: 10,
                    height: 20
                },
                Input::DeviceAttributes,
                Input::StatusOk,
                Input::Focus(true),
                Input::Version("kitty(0.51.1)".into()),
            ]
        );
    }

    #[test]
    fn split_input_waits_for_rest() {
        let mut parser = Parser::default();
        let mut out = Vec::new();
        for chunk in [
            &b"\x1b[<0;1"[..],
            b"0;2",
            b"0M\x1b_Gi=1;O",
            b"K\x1b",
            b"\\\xc3",
            b"\xa5\x1b",
        ] {
            parser.push(chunk);
            parser.parse(false, &mut out);
        }
        assert!(
            matches!(
                &out[..],
                [
                    Input::Mouse(RawMouse { x: 10, y: 20, .. }),
                    Input::Graphics { id: 1, .. },
                    Input::Key(KeyEvent {
                        key: Key::Char('å'),
                        ..
                    }),
                ]
            ),
            "mouse, graphics reply and å: {out:?}"
        );
        assert!(parser.has_pending(), "a lone escape waits for more");
        parser.parse(true, &mut out);
        assert!(!parser.has_pending(), "flushing consumes it");
        assert_eq!(out.last().map(|i| key(i).key), Some(Key::Escape));
    }
}
