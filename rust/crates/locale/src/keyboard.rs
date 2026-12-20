use crate::{
    legends::{legend, KEYBOARD_LOCALES},
    Key,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    Compact,
    Full,
    Numpad,
    CompactPlus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub code: u8,
    pub down: bool,
}

/// Keep desired state separate from acknowledged sends. A transient failure
/// while releasing a key is retried when the frontend next flushes changes.
pub struct Keyboard {
    pub(crate) layout: Layout,
    locale: usize,
    pressed: [bool; 256],
    sent: [bool; 256],
}

impl Keyboard {
    pub fn new(keyboard_type: i32, keyboard_locale: i32) -> Self {
        let layout = match keyboard_type {
            1 => Layout::Full,
            2 => Layout::Numpad,
            3 => Layout::CompactPlus,
            _ => Layout::Compact,
        };
        let mut result = Self {
            layout,
            locale: 0,
            pressed: [false; 256],
            sent: [false; 256],
        };
        result.set_locale(keyboard_locale);
        result
    }
    pub fn layout(&self) -> Layout {
        self.layout
    }
    pub fn locale(&self) -> usize {
        self.locale
    }
    pub fn set_locale(&mut self, locale: i32) {
        self.locale = usize::try_from(locale)
            .ok()
            .filter(|&n| n < KEYBOARD_LOCALES.len())
            .unwrap_or(0);
        if self.layout == Layout::CompactPlus && self.locale == 0 {
            self.release(Key::Iso);
        }
    }

    pub fn label(&self, key: Key) -> &'static str {
        use Key::*;
        if self.layout == Layout::CompactPlus {
            match key {
                AltGr => return "AltGr",
                Delete => return "Del",
                CapsLock => return "Caps Lock",
                Backspace => return "Backspace",
                Enter => return "Enter",
                _ => {}
            }
        }
        // The original compact and number pages are locked to English.
        let language = if matches!(self.layout, Layout::Compact | Layout::Numpad) {
            0
        } else {
            self.locale
        };
        let [base, shift, altgr] = legend(language, key);
        if self.is_down(AltGr) && !altgr.is_empty() {
            altgr
        } else if self.is_down(LeftShift) || self.is_down(RightShift) {
            shift
        } else {
            base
        }
    }
    pub fn is_down(&self, key: Key) -> bool {
        self.pressed[key as usize]
    }
    pub fn press(&mut self, key: Key) {
        self.pressed[key as usize] = true;
    }
    pub fn release(&mut self, key: Key) {
        self.pressed[key as usize] = false;
    }
    pub fn release_all(&mut self) {
        self.pressed.fill(false);
    }
    pub fn toggle(&mut self, key: Key) {
        self.pressed[key as usize] = !self.is_down(key);
    }

    /// Call once per frame and after release_all. Return true from the sink
    /// only after delivery. The result reports whether all changes were sent.
    pub fn send_changes(&mut self, mut send: impl FnMut(KeyEvent) -> bool) -> bool {
        let mut complete = true;
        // Finish releases before starting a new chord. Missing Ctrl-down
        // or a pending Ctrl-up must never turn X into the wrong command.
        for phase in 0..4 {
            if phase == 3 && !complete {
                break;
            }
            for key in Key::ALL {
                let down = self.is_down(key);
                if self.sent[key as usize] == down {
                    continue;
                }
                let order = match (key.is_modifier(), down) {
                    (true, true) => 0,
                    (false, false) => 1,
                    (false, true) => 3,
                    (true, false) => 2,
                };
                if phase == order {
                    if send(KeyEvent {
                        code: key.code(),
                        down,
                    }) {
                        self.sent[key as usize] = down;
                    } else {
                        complete = false;
                    }
                }
            }
        }
        complete
    }
}
