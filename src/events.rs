use kitbuf_core::{Button, Key, KeyState, MouseKind};
use pyo3::{exceptions::PyValueError, intern, prelude::*, types::PyFloat};

/// Modifier keys held during a keyboard or mouse event.
#[pyclass(module = "kitbuf", frozen, eq, hash, get_all, from_py_object)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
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

    /// The constructor call, with only the flags that are set.
    fn __repr__(&self) -> String {
        let flags = [
            ("shift", self.shift),
            ("ctrl", self.ctrl),
            ("alt", self.alt),
            ("super_key", self.super_key),
        ];
        // Building the string directly takes less code than format! and join.
        let mut repr = String::from("Mods(");
        for (name, _) in flags.into_iter().filter(|&(_, held)| held) {
            if !repr.ends_with('(') {
                repr += ", ";
            }
            repr += name;
            repr += "=True";
        }
        repr + ")"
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
#[pyclass(module = "kitbuf", frozen, eq)]
#[derive(PartialEq)]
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

#[pymethods]
impl Event {
    /// The constructor call, with each field as a keyword argument.
    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        // Python quotes and escapes the strings. It formats the floats too:
        // Rust's float formatting would add about 29 KB to the binary.
        let str_repr = |value: Option<&str>| -> PyResult<_> { value.into_pyobject(py)?.repr() };
        let float_repr = |value: f32| -> PyResult<_> {
            // The f64 holding an f32 can take 17 digits. Show the fewest that
            // read back as the same f32, as Python's repr does for its floats.
            let float = py.get_type::<PyFloat>();
            for digits in 1..=9 {
                let short = float.call1((intern!(py, "%.*g").rem((digits, value))?,))?;
                if short.extract::<f32>()? == value {
                    return short.repr();
                }
            }
            float.call1((value,))?.repr() // NaN
        };
        let bool_repr = |value: bool| if value { "True" } else { "False" };
        Ok(match self {
            Self::Redraw {} => "Event.Redraw()".into(),
            Self::Wake {} => "Event.Wake()".into(),
            Self::Resize { width, height } => {
                format!("Event.Resize(width={width}, height={height})")
            }
            Self::Focus { focused } => format!("Event.Focus(focused={})", bool_repr(*focused)),
            Self::Dialog { ok } => format!("Event.Dialog(ok={})", bool_repr(*ok)),
            Self::Key {
                key,
                state,
                text,
                mods,
            } => format!(
                "Event.Key(key={}, state={}, text={}, mods={})",
                str_repr(Some(key))?,
                str_repr(Some(state))?,
                str_repr(text.as_deref())?,
                mods.__repr__(),
            ),
            Self::Mouse {
                kind,
                x,
                y,
                col,
                row,
                button,
                dx,
                dy,
                mods,
            } => format!(
                "Event.Mouse(kind={}, x={}, y={}, col={col}, row={row}, button={}, dx={}, dy={}, \
                 mods={})",
                str_repr(Some(kind))?,
                float_repr(*x)?,
                float_repr(*y)?,
                str_repr(button.as_deref())?,
                float_repr(*dx)?,
                float_repr(*dy)?,
                mods.__repr__(),
            ),
        })
    }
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

// Python lists these names in Keys, in src/kitbuf/__init__.py and __init__.pyi.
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
        // Input lowercases character keys like this, so no other is ever held.
        let lower = c.to_lowercase().next().unwrap_or(c);
        if lower != c {
            return Err(PyValueError::new_err(format!(
                "unknown key {name:?}: character keys are lowercase, as in \"{lower}\""
            )));
        }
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
