//! Input events and the parser turning terminal bytes into them.

use std::collections::VecDeque;

use crate::sys::TermSize;

/// An event from [`Window::next_event`](crate::Window::next_event).
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Time to draw a frame and [`present`](crate::Window::present) it.
    ///
    /// It comes after [`request_redraw`](crate::Window::request_redraw), and
    /// when the window needs a frame, such as when it opens and after a resize.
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
    /// A [`Waker`](crate::Waker) woke the window. It comes as soon as input
    /// would, also while animating, and asks for no frame.
    Wake,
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
    ///
    /// Text typed without a key, as with an input method or an on-screen
    /// keyboard, comes as a press of each character, and no release follows.
    /// Pasted text is ignored.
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
    /// Horizontal canvas position in pixels (fractional when scaled, possibly outside the canvas).
    pub x: f32,
    /// Vertical canvas position in pixels (fractional when scaled, possibly outside the canvas).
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
    /// Zero-based pixel offsets in mode 1016, otherwise one-based cells.
    pub x: i32,
    pub y: i32,
    pub mods: Mods,
}

/// Something parsed from the terminal: user input or a reply to a query.
#[derive(Debug, PartialEq)]
pub(crate) enum Input {
    /// A key event, and the number that tells apart the keys with the same
    /// [`Key`], such as left and right shift.
    Key(KeyEvent, u32),
    /// A character typed without a key.
    Text(char),
    /// The start (`true`) or end (`false`) of pasted text.
    Paste(bool),
    Mouse(RawMouse),
    Focus(bool),
    /// Terminal size, from an in-band resize report (mode 2048) or polling.
    Resize(TermSize),
    /// Reply to `CSI 16 t`: the size of a cell in pixels.
    CellSize {
        width: u16,
        height: u16,
    },
    /// Kitty graphics reply for an image and whether it succeeded.
    Graphics {
        id: u32,
        ok: bool,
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
    /// Whether text that comes now is pasted, not typed.
    pasting: bool,
}

impl Parser {
    /// Parses complete events and keeps the unfinished suffix for the next read.
    /// Skips pasted text, but not the replies that can come in the middle of it.
    pub(crate) fn push(&mut self, bytes: &[u8], out: &mut VecDeque<Input>) {
        self.buf.extend_from_slice(bytes);
        let mut rest = self.buf.as_slice();
        while let Some((len, input)) = parse_one(rest) {
            match input {
                Some(Input::Paste(start)) => self.pasting = start,
                Some(Input::Text(_)) if self.pasting => {}
                Some(input) => out.push_back(input),
                None => {}
            }
            rest = &rest[len..];
        }
        self.buf.drain(..self.buf.len() - rest.len());
    }
}

/// Bytes consumed by a complete sequence and the input it produced, if any.
type Parsed = (usize, Option<Input>);

fn parse_one(b: &[u8]) -> Option<Parsed> {
    if *b.first()? != ESC {
        return parse_text(b);
    }
    match *b.get(1)? {
        b'[' => parse_csi(b),
        b'_' | b'P' | b']' => parse_string(b),
        ESC => Some((1, None)),
        // Not text, such as `ESC b` from Ghostty for option+left on macOS.
        _ => Some((2, None)),
    }
}

/// Parses a character outside of escape sequences. The kitty keyboard protocol
/// sends every key as a sequence, so it was typed without a key, or pasted.
fn parse_text(b: &[u8]) -> Option<Parsed> {
    let len = b[0].leading_ones().max(1) as usize;
    let text = str::from_utf8(b.get(..len)?).unwrap_or_default();
    let Some(c) = text.chars().next().filter(|c| !c.is_control()) else {
        return Some((1, None));
    };
    Some((len, Some(Input::Text(c))))
}

/// Parses an APC or DCS string, which kitty graphics and XTVERSION reply with,
/// or an OSC string.
fn parse_string(b: &[u8]) -> Option<Parsed> {
    let end = 2 + b[2..].iter().position(|&byte| byte == ESC)?;
    if *b.get(end + 1)? != b'\\' {
        // A new escape sequence aborts the string.
        return Some((end, None));
    }
    Some((end + 2, string_input(b[1], &b[2..end])))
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
        ok: message == "OK",
    })
}

fn parse_csi(b: &[u8]) -> Option<Parsed> {
    let prefix = b.get(2).copied().filter(|c| (b'<'..=b'?').contains(c));
    let params_start = 2 + usize::from(prefix.is_some());
    let mut i = params_start;
    // Pixel mouse drags and releases outside the grid can have signed offsets.
    while (0x30..=0x3f).contains(b.get(i)?) || (prefix == Some(b'<') && b[i] == b'-') {
        i += 1;
    }
    let params_end = i;
    while (0x20..=0x2f).contains(b.get(i)?) {
        i += 1;
    }
    if b[i] == ESC {
        // An interrupted CSI leaves the next escape sequence intact.
        return Some((i, None));
    }
    let params = &b[params_start..params_end];
    let intermediates = &b[params_end..i];
    Some((i + 1, csi_input(prefix, params, intermediates, b[i])))
}

fn first_number(field: &str) -> Option<u32> {
    field.split(':').next()?.parse().ok()
}

fn csi_input(prefix: Option<u8>, params: &[u8], intermediates: &[u8], fin: u8) -> Option<Input> {
    let mut params = str::from_utf8(params).ok()?.split(';');
    let mut next = || first_number(params.next()?);
    match (prefix, intermediates, fin) {
        (Some(b'<'), [], b'M' | b'm') => mouse(
            next()?,
            params.next()?.parse().ok()?,
            params.next()?.parse().ok()?,
            fin == b'm',
        ),
        (Some(b'?'), [], b'u') => Some(Input::KeyboardFlags),
        (Some(b'?'), [], b'c') => Some(Input::DeviceAttributes),
        (Some(b'?'), [b'$'], b'y') => Some(Input::Mode {
            mode: next().unwrap_or(0),
            status: next().unwrap_or(0),
        }),
        (None, [], b'n') if next() == Some(0) => Some(Input::StatusOk),
        (None, [], b't') => {
            let code = next()?;
            let mut size = || u16::try_from(next().unwrap_or(0)).unwrap_or(u16::MAX);
            match code {
                48 => Some(Input::Resize(TermSize {
                    rows: size(),
                    cols: size(),
                    height_px: size(),
                    width_px: size(),
                })),
                6 => Some(Input::CellSize {
                    height: size(),
                    width: size(),
                }),
                _ => None,
            }
        }
        (None, [], b'I') => Some(Input::Focus(true)),
        (None, [], b'O') => Some(Input::Focus(false)),
        (None, [], _) => {
            let first = params.next()?;
            let number = first_number(first);
            let mut key = match (fin, number) {
                (b'~', Some(200)) => return Some(Input::Paste(true)),
                (b'~', Some(201)) => return Some(Input::Paste(false)),
                (b'~', _) => tilde_key(number?)?,
                (b'u', _) => kitty_code(number?),
                _ => letter_key(fin)?,
            };
            let (mods, state) = mods_and_state(params.next().unwrap_or_default());
            // On a layout without Latin letters, ctrl+c is the key in the place
            // of c on a US keyboard. A release has to match its press, which may
            // have come before ctrl.
            if mods.ctrl
                && state != KeyState::Release
                && matches!(key, Key::Char(c) if !c.is_ascii())
                && first.split(':').nth(2) == Some("99")
            {
                key = Key::Char('c');
            }
            let text = if fin == b'u' {
                params.next().and_then(key_text)
            } else {
                None
            };
            let event = KeyEvent {
                key,
                mods,
                state,
                text,
            };
            Some(Input::Key(event, number.unwrap_or(1)))
        }
        _ => None,
    }
}

fn key_text(field: &str) -> Option<String> {
    let text: String = field
        .split(':')
        .filter_map(|s| char::from_u32(s.parse().ok()?))
        .collect();
    (!text.is_empty()).then_some(text)
}

const fn mouse(code: u32, x: i32, y: i32, release: bool) -> Option<Input> {
    if code & 256 != 0 {
        // Kitty reports the pointer leaving the window, without a valid position.
        return None;
    }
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

fn mods_and_state(field: &str) -> (Mods, KeyState) {
    let mut values = field.split(':');
    let mut next = || values.next()?.parse::<u32>().ok();
    let bits = next().unwrap_or(1).saturating_sub(1);
    let mods = Mods {
        shift: bits & 1 != 0,
        alt: bits & 2 != 0,
        ctrl: bits & 4 != 0,
        super_key: bits & 8 != 0,
    };
    let state = match next() {
        Some(2) => KeyState::Repeat,
        Some(3) => KeyState::Release,
        _ => KeyState::Press,
    };
    (mods, state)
}

const fn letter_key(fin: u8) -> Option<Key> {
    Some(match fin {
        b'A' => Key::Up,
        b'B' => Key::Down,
        b'C' => Key::Right,
        b'D' => Key::Left,
        b'E' => Key::Other(57427), // Keypad 5 without Num Lock.
        b'F' => Key::End,
        b'H' => Key::Home,
        b'P' => Key::F(1),
        b'Q' => Key::F(2),
        b'R' => Key::F(3),
        b'S' => Key::F(4),
        _ => return None,
    })
}

/// Maps the number of a `CSI number ~` key, which the kitty keyboard
/// protocol uses up to F12, to a key. Higher function keys use `CSI u`.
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
        23 | 24 => Key::F((code - 12) as u8),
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
        57344..=63743 => Key::Other(code), // Reserved for functional keys.
        _ => char::from_u32(code)
            .filter(|c| !c.is_control())
            .map_or(Key::Other(code), Key::Char),
    }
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

    fn parse(bytes: &[u8]) -> VecDeque<Input> {
        let mut parser = Parser::default();
        let mut split = VecDeque::new();
        for byte in bytes.chunks(1) {
            parser.push(byte, &mut split);
        }
        let mut out = VecDeque::new();
        Parser::default().push(bytes, &mut out);
        assert_eq!(split, out, "events are independent of read boundaries");
        out
    }

    #[test]
    fn keys() {
        use KeyState::{Press, Release, Repeat};
        let cases = [
            ("\x1b[97;2;65u", (Key::Char('a'), SHIFT, Press, Some("A"))),
            ("\x1b[97;2:3u", (Key::Char('a'), SHIFT, Release, None)),
            // Ignore overflow and preserve empty subvalues.
            (
                "\x1b[4294967296u\x1b[97:65;:2;65::4294967296:128512u",
                (Key::Char('a'), NONE, Repeat, Some("A😀")),
            ),
            ("\x1b[57441;2u", (Key::Shift, SHIFT, Press, None)),
            ("\x1b[57361u", (Key::Other(57361), NONE, Press, None)),
            ("\x1b[1;\x1b[A", (Key::Up, NONE, Press, None)),
            ("\x1b[1;5:2C", (Key::Right, CTRL, Repeat, None)),
            ("\x1b[3~", (Key::Delete, NONE, Press, None)),
            ("\x1b[15;1:3~", (Key::F(5), NONE, Release, None)),
            ("\x1b[A", (Key::Up, NONE, Press, None)),
            // Keypad 5 without Num Lock, in kitty and in Ghostty.
            ("\x1b[E", (Key::Other(57427), NONE, Press, None)),
            ("\x1b[57427u", (Key::Other(57427), NONE, Press, None)),
            // An unfinished reply is abandoned when a new escape sequence starts.
            (
                "\x1b]title\x07\x1b_Gi=1\x1b[233;3u",
                (Key::Char('é'), ALT, Press, None),
            ),
            // The Cyrillic es of a Russian layout makes ctrl+c, and is otherwise itself.
            ("\x1b[1089::99;5u", (Key::Char('c'), CTRL, Press, None)),
            ("\x1b[1089::99u", (Key::Char('\u{441}'), NONE, Press, None)),
            (
                "\x1b[1089::99;5:3u",
                (Key::Char('\u{441}'), CTRL, Release, None),
            ),
            // On Dvorak, j is in the place of c.
            ("\x1b[106::99;5u", (Key::Char('j'), CTRL, Press, None)),
        ];
        let bytes: String = cases.iter().map(|&(seq, _)| seq).collect();
        let out = parse(bytes.as_bytes());
        let keys: Vec<_> = out
            .iter()
            .map(|i| match i {
                Input::Key(k, _) => (k.key, k.mods, k.state, k.text.as_deref()),
                other => panic!("expected key, got {other:?}"),
            })
            .collect();
        assert_eq!(keys, cases.map(|(_, key)| key));
    }

    #[test]
    fn text_is_typed_unless_pasted() {
        // Control characters and what follows an escape are not text. Neither
        // is pasted text, but a reply can come in the middle of it.
        let out = parse("aÅ😀\r\x03\x1bb\x1b\x1b[200~bÅ\x1b[0n\n\x1b[201~ ".as_bytes());
        assert_eq!(
            out,
            [
                Input::Text('a'),
                Input::Text('Å'),
                Input::Text('😀'),
                Input::StatusOk,
                Input::Text(' '),
            ]
        );
        // Bytes that are not UTF-8 are skipped, and end where a sequence starts.
        assert_eq!(
            parse(b"\x80\xc3\x1b[0n\xc3b"),
            [Input::StatusOk, Input::Text('b')]
        );
    }

    #[test]
    fn mouse() {
        let out = parse(b"\x1b[<0;100;200M\x1b[<0;100;200m\x1b[<35;5;6M\x1b[<65;1;1M\x1b[<18;1;1M\x1b[<0;-7;-11m\x1b[<288;0;0M");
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
                (MouseKind::Release(Button::Left), -7, -11, NONE),
            ]
        );
    }

    #[test]
    fn replies() {
        let out = parse(b"\x1b_Gi=31;OK\x1b\\\x1b[?27u\x1b[?1016;2$y\x1b[48;50;120;1000;1200t\x1b[6;20;10t\x1b[?62;4c\x1b[0n\x1b[I\x1bP>|kitty(0.51.1)\x1b\\");
        assert_eq!(
            out,
            [
                Input::Graphics { id: 31, ok: true },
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
}
