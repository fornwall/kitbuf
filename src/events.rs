use kitbuf_core::{Button, Key, KeyState, MouseKind};
use pyo3::{exceptions::PyValueError, prelude::*};

/// Modifier keys held during a keyboard or mouse event.
#[pyclass(module = "kitbuf", frozen, get_all, from_py_object)]
#[derive(Clone, Copy, Default)]
pub struct Mods {
    shift: bool,
    ctrl: bool,
    alt: bool,
    super_key: bool,
}

#[pymethods]
impl Mods {
    #[new]
    #[pyo3(signature = (*, shift=false, ctrl=false, alt=false, super_key=false))]
    const fn new(shift: bool, ctrl: bool, alt: bool, super_key: bool) -> Self {
        Self {
            shift,
            ctrl,
            alt,
            super_key,
        }
    }
}

impl From<kitbuf_core::Mods> for Mods {
    fn from(mods: kitbuf_core::Mods) -> Self {
        Self {
            shift: mods.shift,
            ctrl: mods.ctrl,
            alt: mods.alt,
            super_key: mods.super_key,
        }
    }
}

/// A terminal event. Match its variant, for example `case Event.Redraw():`.
#[pyclass(module = "kitbuf", frozen)]
pub enum Event {
    Redraw {},
    Resize {
        width: usize,
        height: usize,
    },
    Focus {
        focused: bool,
    },
    Dialog {
        ok: bool,
    },
    Wake {},
    #[pyo3(constructor = (key, state=String::from("press"), text=None, mods=Mods::default()))]
    Key {
        key: String,
        state: String,
        text: Option<String>,
        mods: Mods,
    },
    #[pyo3(constructor = (kind, x, y, col=0, row=0, button=None, dx=0.0, dy=0.0, mods=Mods::default()))]
    Mouse {
        kind: String,
        x: f32,
        y: f32,
        col: i32,
        row: i32,
        button: Option<String>,
        dx: f32,
        dy: f32,
        mods: Mods,
    },
}

impl From<kitbuf_core::Event> for Event {
    fn from(event: kitbuf_core::Event) -> Self {
        use kitbuf_core::Event as NativeEvent;
        match event {
            NativeEvent::Redraw => Self::Redraw {},
            NativeEvent::Resize { width, height } => Self::Resize { width, height },
            NativeEvent::Focus(focused) => Self::Focus { focused },
            NativeEvent::Dialog { ok } => Self::Dialog { ok },
            NativeEvent::Wake => Self::Wake {},
            NativeEvent::Key(event) => Self::Key {
                key: key_name(event.key),
                state: match event.state {
                    KeyState::Press => "press",
                    KeyState::Repeat => "repeat",
                    KeyState::Release => "release",
                }
                .into(),
                text: event.text,
                mods: event.mods.into(),
            },
            NativeEvent::Mouse(event) => {
                let (kind, button, dx, dy) = match event.kind {
                    MouseKind::Press(button) => ("press", Some(button), 0.0, 0.0),
                    MouseKind::Release(button) => ("release", Some(button), 0.0, 0.0),
                    MouseKind::Move => ("move", None, 0.0, 0.0),
                    MouseKind::Scroll { dx, dy } => ("scroll", None, dx, dy),
                };
                Self::Mouse {
                    kind: kind.into(),
                    x: event.x,
                    y: event.y,
                    col: event.col,
                    row: event.row,
                    button: button.map(|button| {
                        match button {
                            Button::Left => "left",
                            Button::Middle => "middle",
                            Button::Right => "right",
                            Button::Back => "back",
                            Button::Forward => "forward",
                        }
                        .into()
                    }),
                    dx,
                    dy,
                    mods: event.mods.into(),
                }
            }
        }
    }
}

const NAMED_KEYS: &[(Key, &str)] = &[
    (Key::Enter, "enter"),
    (Key::Tab, "tab"),
    (Key::Backspace, "backspace"),
    (Key::Escape, "escape"),
    (Key::Up, "up"),
    (Key::Down, "down"),
    (Key::Left, "left"),
    (Key::Right, "right"),
    (Key::Home, "home"),
    (Key::End, "end"),
    (Key::PageUp, "page_up"),
    (Key::PageDown, "page_down"),
    (Key::Insert, "insert"),
    (Key::Delete, "delete"),
    (Key::Shift, "shift"),
    (Key::Ctrl, "ctrl"),
    (Key::Alt, "alt"),
    (Key::Super, "super"),
    (Key::CapsLock, "caps_lock"),
];

fn key_name(key: Key) -> String {
    match key {
        Key::Char(c) => c.to_string(),
        Key::F(n) => format!("f{n}"),
        Key::Other(code) => format!("other:{code}"),
        _ => NAMED_KEYS
            .iter()
            .find(|(k, _)| *k == key)
            .expect("every named Key has an entry")
            .1
            .into(),
    }
}

pub fn parse_key(name: &str) -> PyResult<Key> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Ok(Key::Char(c));
    }
    NAMED_KEYS
        .iter()
        .find(|(_, n)| *n == name)
        .map(|(key, _)| *key)
        .or_else(|| {
            name.strip_prefix('f')?
                .parse()
                .ok()
                .filter(|n| (1..=35).contains(n))
                .map(Key::F)
        })
        .or_else(|| name.strip_prefix("other:")?.parse().ok().map(Key::Other))
        .ok_or_else(|| PyValueError::new_err(format!("unknown key {name:?}")))
}
