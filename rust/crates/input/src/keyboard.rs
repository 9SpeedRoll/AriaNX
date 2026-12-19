use crate::{shortcuts::validate_keys, Event, ShortcutError};

pub const SHORTCUT_MS: u64 = 50;
pub const OVERLAY_KEY_MS: u64 = 100;

/// Virtual keys in KeyboardView's key index order, independent of locale labels.
pub const SCREEN_KEYS: &[u16] = &[
    0x08, 0x1b, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x41, 0x42, 0x43, 0x44,
    0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x4b, 0x4c, 0x4d, 0x4e, 0x4f, 0x50, 0x51, 0x52, 0x53, 0x54,
    0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x0d, 0x20, 0xa3, 0xa5, 0xa1, 0x5b, 0xbe, 0xbc, 0x70, 0x71,
    0x72, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x7b, 0x09, 0x2e, 0xba, 0xbf, 0xc0, 0xdb,
    0xdc, 0xdd, 0xde, 0xbd, 0xbb, 0x28, 0x25, 0x27, 0x26, 0x14, 0xe2, 0xa4, 0xa2, 0xa0,
];

/// GLFW key tokens (not hardware scan codes), as in glfwKeyToVKKey.
pub fn glfw_to_vk(key: u16) -> u16 {
    match key {
        290..=301 => key - 290 + 0x70,
        320..=329 => key - 320 + 0x60,
        39 => 0xde,
        44 => 0xbc,
        45 => 0xbd,
        46 => 0xbe,
        47 => 0xbf,
        59 => 0xba,
        61 => 0xbb,
        91 => 0xdb,
        92 => 0xdc,
        93 => 0xdd,
        96 => 0xc0,
        161 => 0xe2,
        256..=269 => [
            0x1b, 13, 9, 8, 0x2d, 0x2e, 0x27, 0x25, 0x28, 0x26, 0x21, 0x22, 0x24, 0x23,
        ][(key - 256) as usize],
        280..=283 => [0x14, 0x91, 0x90, 0x2c][(key - 280) as usize],
        330 => 0x6e,
        331 => 0x6f,
        332 => 0x6a,
        334 => 0x6b,
        335 => 13,
        340..=347 => [0xa0, 0xa2, 0xa4, 0x5b, 0xa1, 0xa3, 0xa5, 0x5c][(key - 340) as usize],
        _ => key,
    }
}

#[derive(Default, Clone, Copy)]
struct Held {
    code: u16,
    physical: bool,
    screen: bool,
    until: Option<u64>,
}

#[derive(Default)]
pub struct Keyboard {
    // Press order makes disconnect and partial-send rollback deterministic.
    held: Vec<Held>,
}

impl Keyboard {
    /// Forward physical VK events, including repeats and the original modifier byte.
    pub fn physical(
        &mut self,
        code: u16,
        pressed: bool,
        modifiers: u8,
        mut send: impl FnMut(Event) -> bool,
    ) -> bool {
        let index = self.held.iter().position(|k| k.code == code);
        if let Some(i) = index {
            if !pressed && (self.held[i].screen || self.held[i].until.is_some()) {
                self.held[i].physical = false;
                return true;
            }
        }
        if !send(Event::Key {
            code,
            pressed,
            modifiers,
        }) {
            return false;
        }
        match (index, pressed) {
            (Some(i), false) => {
                self.held.remove(i);
            }
            (Some(i), true) => self.held[i].physical = true,
            (None, true) => self.held.push(Held {
                code,
                physical: true,
                ..Held::default()
            }),
            _ => {}
        }
        true
    }

    /// Pass the current set of on-screen virtual keys, or an empty slice on close.
    pub fn screen(&mut self, down: &[u16], mut send: impl FnMut(Event) -> bool) -> bool {
        let mut ok = true;
        // Modifier presses precede regular keys and releases follow them.
        for phase in 0..3 {
            for &code in SCREEN_KEYS {
                let pressed = down.contains(&code);
                let modifier = matches!(code, 0xa0..=0xa5 | 0x5b);
                let order = if !modifier {
                    1
                } else if pressed {
                    0
                } else {
                    2
                };
                if order != phase {
                    continue;
                }
                let index = self.held.iter().position(|k| k.code == code);
                if let Some(i) = index {
                    let k = &mut self.held[i];
                    if pressed == k.screen {
                        continue;
                    }
                    if pressed || k.physical || k.until.is_some() {
                        k.screen = pressed;
                    } else {
                        ok &= self.release(i, &mut send);
                    }
                } else if pressed {
                    if send(Event::Key {
                        code,
                        pressed,
                        modifiers: 0,
                    }) {
                        self.held.push(Held {
                            code,
                            screen: true,
                            ..Held::default()
                        });
                    } else {
                        ok = false;
                    }
                }
            }
        }
        ok
    }

    pub fn shortcut(
        &mut self,
        keys: &[u16],
        now_ms: u64,
        send: impl FnMut(Event) -> bool,
    ) -> Result<(), ShortcutError> {
        validate_keys(keys)?;
        self.timed(keys, now_ms.saturating_add(SHORTCUT_MS), send)
    }

    pub(crate) fn timed(
        &mut self,
        keys: &[u16],
        deadline: u64,
        mut send: impl FnMut(Event) -> bool,
    ) -> Result<(), ShortcutError> {
        let start = self.held.len();
        for &code in keys {
            if self.held[..start].iter().any(|k| k.code == code) {
                continue;
            }
            if !send(Event::Key {
                code,
                pressed: true,
                modifiers: 0,
            }) {
                for i in (start..self.held.len()).rev() {
                    self.release(i, &mut send);
                }
                return Err(ShortcutError::SendFailed);
            }
            self.held.push(Held {
                code,
                until: Some(0),
                ..Held::default()
            });
        }
        // Extend shared modifiers only after every press succeeded.
        for k in &mut self.held {
            if keys.contains(&k.code) {
                k.until = k.until.max(Some(deadline));
            }
        }
        Ok(())
    }

    fn release(&mut self, i: usize, send: &mut impl FnMut(Event) -> bool) -> bool {
        if !send(Event::Key {
            code: self.held[i].code,
            pressed: false,
            modifiers: 0,
        }) {
            return false;
        }
        self.held.remove(i);
        true
    }

    /// Release expired chords in reverse order. Failed releases remain due.
    pub fn poll(&mut self, now_ms: u64, mut send: impl FnMut(Event) -> bool) -> bool {
        let mut ok = true;
        for i in (0..self.held.len()).rev() {
            let key = &mut self.held[i];
            if key.until.is_some_and(|deadline| deadline <= now_ms) {
                if key.physical || key.screen {
                    key.until = None;
                } else {
                    ok &= self.release(i, &mut send);
                }
            }
        }
        ok
    }

    pub fn release_all(&mut self, mut send: impl FnMut(Event) -> bool) -> bool {
        for i in (0..self.held.len()).rev() {
            self.release(i, &mut send);
        }
        self.held.is_empty()
    }
}
