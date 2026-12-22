//! HostKeyboardShortcuts.cpp presets in menu order. Names are English fallbacks.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum HostDeviceOs {
    #[default]
    Windows,
    MacOS,
    Linux,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    pub id: &'static str,
    pub name: &'static str,
    pub keys: &'static [u16],
}

pub const TASK_SWITCHER: Shortcut = Shortcut {
    id: "task_switcher",
    name: "Task switcher",
    keys: &[0xa2, 0xa4, 9],
};

pub const MOVE_LEFT: Shortcut = Shortcut {
    id: "move_window_left",
    name: "Move window left",
    keys: &[0x5b, 0xa0, 0x25],
};
pub const MOVE_RIGHT: Shortcut = Shortcut {
    id: "move_window_right",
    name: "Move window right",
    keys: &[0x5b, 0xa0, 0x27],
};

pub fn close_window(os: HostDeviceOs) -> Shortcut {
    Shortcut {
        id: "close_window",
        name: if os == HostDeviceOs::MacOS {
            "Quit focused app"
        } else {
            "Close window"
        },
        keys: if os == HostDeviceOs::MacOS {
            &[0x5b, 0x51]
        } else {
            &[0xa4, 0x73]
        },
    }
}

pub fn standard_shortcuts(os: HostDeviceOs) -> Vec<Shortcut> {
    let preset = |id, name, keys| Shortcut { id, name, keys };
    let mut shortcuts = vec![
        preset("escape", "Escape", &[0x1b]),
        preset("fullscreen", "Fullscreen", &[0x7a]),
        preset("toggle_fullscreen", "Toggle fullscreen", &[0xa4, 13]),
        preset("reverse_tab", "Previous focus", &[0xa0, 9]),
        MOVE_LEFT,
        MOVE_RIGHT,
    ];
    if os == HostDeviceOs::MacOS {
        shortcuts.extend([
            close_window(os),
            preset("paste", "Paste", &[0x5b, 0x56]),
            preset("meta", "Command menu", &[0x5b]),
            preset("task_manager", "Force quit", &[0x5b, 0xa4, 0x1b]),
            TASK_SWITCHER,
            preset("switch_host_ime", "Switch keyboard language", &[0xa2, 0x20]),
            preset("desktop", "Hide application", &[0x5b, 0x48]),
        ]);
    } else {
        shortcuts.extend([
            close_window(os),
            preset("paste", "Paste", &[0xa2, 0x56]),
            preset(
                "meta",
                if os == HostDeviceOs::Linux {
                    "Super key"
                } else {
                    "Start menu"
                },
                &[0x5b],
            ),
            preset("desktop", "Show desktop", &[0x5b, 0x44]),
            TASK_SWITCHER,
            preset("task_manager", "Task manager", &[0xa2, 0xa0, 0x1b]),
            preset("switch_host_ime", "Switch keyboard language", &[0x5b, 0x20]),
        ]);
        if os == HostDeviceOs::Windows {
            shortcuts.push(preset("game_bar", "Game Bar", &[0x5b, 0x47]));
        }
    }
    shortcuts
}

pub use standard_shortcuts as shortcut_menu;

const SYMBOLS: &[(&str, u16)] = &[
    ("BACKSPACE", 8),
    ("TAB", 9),
    ("ENTER", 13),
    ("SHIFT", 0x10),
    ("CTRL", 0x11),
    ("ALT", 0x12),
    ("PAUSE", 0x13),
    ("CAPSLOCK", 0x14),
    ("IME", 0x15),
    ("ESC", 0x1b),
    ("SPACE", 0x20),
    ("PAGEUP", 0x21),
    ("PAGEDOWN", 0x22),
    ("END", 0x23),
    ("HOME", 0x24),
    ("LEFT", 0x25),
    ("UP", 0x26),
    ("RIGHT", 0x27),
    ("DOWN", 0x28),
    ("PRINTSCREEN", 0x2c),
    ("INSERT", 0x2d),
    ("DELETE", 0x2e),
    ("LWIN", 0x5b),
    ("WIN", 0x5b),
    ("RWIN", 0x5c),
    ("CMD", 0x5b),
    ("SUPER", 0x5b),
    ("META", 0x5b),
    ("NUMLOCK", 0x90),
    ("SCROLLLOCK", 0x91),
    ("LSHIFT", 0xa0),
    ("RSHIFT", 0xa1),
    ("LCTRL", 0xa2),
    ("RCTRL", 0xa3),
    ("LALT", 0xa4),
    ("RALT", 0xa5),
    ("OEM_1", 0xba),
    ("OEM_PLUS", 0xbb),
    ("OEM_COMMA", 0xbc),
    ("OEM_MINUS", 0xbd),
    ("OEM_PERIOD", 0xbe),
    ("OEM_2", 0xbf),
    ("OEM_3", 0xc0),
    ("OEM_4", 0xdb),
    ("OEM_5", 0xdc),
    ("OEM_6", 0xdd),
    ("OEM_7", 0xde),
];

pub fn virtual_key(symbol: &str) -> Option<u16> {
    let name = symbol.to_ascii_uppercase().replace(['-', ' '], "_");
    if let [c] = name.as_bytes() {
        return c.is_ascii_alphanumeric().then_some(*c as u16);
    }
    if let Some(n) = name.strip_prefix('F').and_then(|s| s.parse::<u16>().ok()) {
        return (1..=24).contains(&n).then(|| 0x6f + n);
    }
    SYMBOLS
        .iter()
        .find(|(s, _)| *s == name)
        .map(|&(_, key)| key)
}

pub fn key_symbol(key: u16) -> Option<String> {
    match key {
        0x30..=0x39 | 0x41..=0x5a => Some((key as u8 as char).to_string()),
        0x70..=0x87 => Some(format!("F{}", key - 0x6f)),
        _ => SYMBOLS
            .iter()
            .find(|(_, k)| *k == key)
            .map(|&(name, _)| name.to_owned()),
    }
}

pub const MAX_SHORTCUT_KEYS: usize = 8;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutError {
    MissingName,
    Empty,
    TooLong,
    UnknownKey(u16),
    Duplicate(u16),
    KeyHeld(u16),
    SendFailed,
}

pub fn validate_shortcut(name: &str, keys: &[u16]) -> Result<(), ShortcutError> {
    if name.is_empty() {
        return Err(ShortcutError::MissingName);
    }
    validate_keys(keys)
}

pub(crate) fn validate_keys(keys: &[u16]) -> Result<(), ShortcutError> {
    if keys.is_empty() {
        return Err(ShortcutError::Empty);
    }
    if keys.len() > MAX_SHORTCUT_KEYS {
        return Err(ShortcutError::TooLong);
    }
    for (idx, &code) in keys.iter().enumerate() {
        if key_symbol(code).is_none() {
            return Err(ShortcutError::UnknownKey(code));
        }
        if keys[..idx].contains(&code) {
            return Err(ShortcutError::Duplicate(code));
        }
    }
    Ok(())
}
