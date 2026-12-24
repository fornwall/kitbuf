use kitbuf_core::{Button, Key, KeyState, MouseKind};
use pyo3::{
    exceptions::PyValueError,
    intern,
    prelude::*,
    types::{PyFloat, PyString, PyTuple},
};

/// Modifier keys held during a key or mouse event.
///
/// Construct one to build events for tests, such as
/// `Event.KeyDown("c", mods=Mods(ctrl=True))`. In a `case`, a pattern such as
/// `Mods(ctrl=True)` matches whatever other modifiers are also held.
#[pyclass(module = "kitbuf", frozen, eq, hash, get_all, from_py_object)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Mods {
    /// Whether Shift is held.
    shift: bool,
    /// Whether Control is held.
    ctrl: bool,
    /// Whether Alt (Option) is held.
    alt: bool,
    /// Whether Super (Command or Windows) is held.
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

/// Match the event returned by a window against one of its variants.
///
/// Events compare equal when their variants and fields are equal.
#[pyclass(module = "kitbuf", frozen, eq)]
#[derive(PartialEq)]
pub enum Event {
    /// On `case Event.Redraw()`, draw and present a frame at the current canvas size.
    Redraw {},
    /// The canvas changed size. Resize your pixel buffer before the next presentation.
    Resize {
        /// New canvas width in pixels.
        width: usize,
        /// New canvas height in pixels.
        height: usize,
    },
    /// The terminal gained or lost focus. Losing focus clears the held keys.
    Focus {
        /// True when the terminal gained focus.
        focused: bool,
    },
    /// The user answered the active dialog. Match `case Event.Dialog(ok=True)` for OK.
    Dialog {
        /// True for OK, False for Cancel.
        ok: bool,
    },
    /// Another thread or a signal handler called `Waker.wake`. Several wakes may arrive as one.
    Wake {},
    /// A key went down or auto-repeats. For example, `case Event.KeyDown(key="q")`.
    ///
    /// Match `repeat=False` to ignore auto-repeat. When constructing one,
    /// `mods` defaults to `Mods()`.
    #[pyo3(constructor = (key, repeat=false, text=None, mods=Mods::default()))]
    KeyDown {
        /// The unshifted key name.
        ///
        /// Character keys use the lowercase character itself, such as `"a"` or
        /// `" "`. Named keys are listed in `Keys`, such as `Keys.ESCAPE`
        /// (`"escape"`), and function keys are `"f1"` through `"f35"`. Other
        /// codes use `"other:<code>"`.
        key: String,
        /// True when the key auto-repeats while held, False when it went down.
        repeat: bool,
        /// Text produced by this key, when available. Shift+A can produce `"A"`.
        ///
        /// Text typed without a key, as with an input method or an on-screen
        /// keyboard, comes as one `KeyDown` for each character, without a
        /// `KeyUp`. Pasted text is ignored.
        text: Option<String>,
        /// Modifiers held during the event.
        mods: Mods,
    },
    /// A key went up. For example, `case Event.KeyUp(key=Keys.SHIFT)`.
    ///
    /// When constructing one, `mods` defaults to `Mods()`.
    #[pyo3(constructor = (key, mods=Mods::default()))]
    KeyUp {
        /// The unshifted key name, as for `Event.KeyDown.key`.
        key: String,
        /// Modifiers held during the event.
        mods: Mods,
    },
    /// The pointer moved, a button changed state, or the wheel scrolled.
    ///
    /// When constructing one, `mods` defaults to `Mods()`.
    #[pyo3(constructor = (kind, x, y, col=0, row=0, button=None, dx=0.0, dy=0.0, mods=Mods::default()))]
    Mouse {
        /// One of `"press"`, `"release"`, `"move"` or `"scroll"`.
        kind: String,
        /// Horizontal canvas position in pixels, measured from the left.
        x: f32,
        /// Vertical canvas position in pixels, measured from the top.
        y: f32,
        /// Zero-based terminal column under the pointer.
        col: i32,
        /// Zero-based terminal row under the pointer.
        row: i32,
        /// Button pressed or released, or None for motion and scrolling.
        ///
        /// Possible names are `"left"`, `"middle"`, `"right"`, `"back"` and `"forward"`.
        button: Option<String>,
        /// Horizontal wheel steps. Negative scrolls left.
        dx: f32,
        /// Vertical wheel steps. Negative scrolls up.
        dy: f32,
        /// Modifiers held during the event.
        mods: Mods,
    },
}

#[pymethods]
impl Event {
    /// The constructor call, with each field as a keyword argument.
    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        let (py, slf) = (slf.py(), slf.as_any());
        let variant = slf.get_type();
        let mut repr = variant.qualname()?.to_string() + "(";
        for name in variant.getattr("__match_args__")?.cast::<PyTuple>()? {
            let mut value = slf.getattr(name.cast::<PyString>()?)?;
            if value.is_instance_of::<PyFloat>() {
                // The f64 holding an f32 can take 17 digits. Show the fewest that
                // read back as the same f32, as Python's repr does for its floats.
                // Rust's float formatting would add about 29 KB to the binary.
                let stored: f32 = value.extract()?;
                for digits in 1..=9 {
                    let short = intern!(py, "%.*g").rem((digits, &value))?;
                    let short = py.get_type::<PyFloat>().call1((short,))?;
                    if short.extract::<f32>()? == stored {
                        value = short;
                        break;
                    }
                }
            }
            if !repr.ends_with('(') {
                repr += ", ";
            }
            repr += &name.to_string();
            repr += "=";
            repr += &value.repr()?.to_string();
        }
        Ok(repr + ")")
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
            NativeEvent::Key(event) => {
                let (key, mods) = (key_name(event.key), event.mods.into());
                match event.state {
                    KeyState::Release => Self::KeyUp { key, mods },
                    state => Self::KeyDown {
                        key,
                        repeat: state == KeyState::Repeat,
                        text: event.text,
                        mods,
                    },
                }
            }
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
    // Events name the unshifted key, and control characters by the key's name.
    // No uppercase or control character is ever held.
    if let (Some(c), None) = (chars.next(), chars.next())
        && !c.is_control()
    {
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
