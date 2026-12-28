use crate::{shortcuts::validate_keys, Event, ShortcutError};

pub const SHORTCUT_MS: u64 = 50;
pub const OVERLAY_KEY_MS: u64 = 100;

/// Virtual keys in KeyboardView's key index order, independent of locale labels.
pub const SCREEN_KEYS: &[u16] = &[
    0x08, 0x1b, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x41, 0x42, 0x43, 0x44,
    0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x4b, 0x4c, 0x4d, 0x4e, 0x4f, 0x50, 0x51, 0x52, 0x53, 0x54,
    0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x0d, 0x20, 0xa3, 0xa5, 0xa1, 0x5b, 0xbe, 0xbc, 0x70, 0x71,
    0x72, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x7b, 0x09, 0x24, 0x23, 0x21, 0x22, 0x2e,
    0xba, 0xbf, 0xc0, 0xdb, 0xdc, 0xdd, 0xde, 0xbd, 0xbb, 0x28, 0x25, 0x27, 0x26, 0x14, 0xe2, 0xa4,
    0xa2, 0xa0,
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
    // The host still has the key down after rejecting an up. Keep the
    // modifier byte for retries, independently of the original input source.
    pending_up: Option<u8>,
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
        if pressed && !self.flush(None, &mut send) {
            return false;
        }
        let index = self.held.iter().position(|k| k.code == code);
        if !pressed {
            // Even an unmatched up must be forwarded and retried on failure.
            let i = index.unwrap_or_else(|| {
                self.held.push(Held {
                    code,
                    ..Held::default()
                });
                self.held.len() - 1
            });
            let key = &mut self.held[i];
            key.physical = false;
            if key.screen || key.until.is_some() {
                return true;
            }
            key.pending_up = Some(modifiers);
            return self.release(i, &mut send);
        }
        if !send(Event::Key {
            code,
            pressed,
            modifiers,
        }) {
            return false;
        }
        if let Some(i) = index {
            self.held[i].physical = true;
        } else {
            self.held.push(Held {
                code,
                physical: true,
                ..Held::default()
            });
        }
        true
    }

    /// Pass the current set of on-screen virtual keys, or an empty slice on close.
    pub fn screen(&mut self, down: &[u16], mut send: impl FnMut(Event) -> bool) -> bool {
        let mut ok = self.flush(None, &mut send);
        // Finish the previous chord before starting another in the same sample.
        // Release the letter before its modifier and press modifiers first.
        for phase in 0..4 {
            for &code in SCREEN_KEYS {
                let pressed = down.contains(&code);
                let modifier = matches!(code, 0xa0..=0xa5 | 0x5b);
                let order = match (pressed, modifier) {
                    (false, false) => 0,
                    (false, true) => 1,
                    (true, true) => 2,
                    (true, false) => 3,
                };
                if order != phase || (pressed && !ok) {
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

    /// Repeated actions get a fresh down edge. A physical or on-screen
    /// action key must be released by its owner before it can be retriggered.
    pub fn shortcut(
        &mut self,
        keys: &[u16],
        now_ms: u64,
        send: impl FnMut(Event) -> bool,
    ) -> Result<(), ShortcutError> {
        validate_keys(keys)?;
        self.timed(keys, now_ms, SHORTCUT_MS, send)
    }

    pub(crate) fn timed(
        &mut self,
        keys: &[u16],
        now_ms: u64,
        duration_ms: u64,
        mut send: impl FnMut(Event) -> bool,
    ) -> Result<(), ShortcutError> {
        if !self.flush(Some(now_ms), &mut send) {
            return Err(ShortcutError::SendFailed);
        }
        let deadline = now_ms.saturating_add(duration_ms);
        // Only prefix modifiers may be shared. A single-key Meta shortcut,
        // for example, still needs a new down edge.
        let modifier = |code: u16| matches!(code, 0x10..=0x12 | 0x5b..=0x5c | 0xa0..=0xa5);
        let retrigger =
            |code: u16| keys.last() == Some(&code) || (!modifier(code) && keys.contains(&code));
        if let Some(k) = self
            .held
            .iter()
            .find(|k| (k.physical || k.screen) && retrigger(k.code))
        {
            return Err(ShortcutError::KeyHeld(k.code));
        }
        for i in (0..self.held.len()).rev() {
            let key = self.held[i];
            // A timed modifier from a different action must not alter this one.
            let stale =
                modifier(key.code) && !keys.contains(&key.code) && !key.physical && !key.screen;
            if (retrigger(key.code) || stale) && !self.release(i, &mut send) {
                return Err(ShortcutError::SendFailed);
            }
        }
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
        let code = self.held[i].code;
        let modifiers = self.held[i].pending_up.unwrap_or(0);
        if !send(Event::Key {
            code,
            pressed: false,
            modifiers,
        }) {
            self.held[i] = Held {
                code,
                pending_up: Some(modifiers),
                ..Held::default()
            };
            return false;
        }
        self.held.remove(i);
        true
    }

    /// Retry rejected key-ups from any source and release expired chords.
    pub fn poll(&mut self, now_ms: u64, mut send: impl FnMut(Event) -> bool) -> bool {
        self.flush(Some(now_ms), &mut send)
    }

    fn flush(&mut self, now_ms: Option<u64>, send: &mut impl FnMut(Event) -> bool) -> bool {
        let mut ok = true;
        for i in (0..self.held.len()).rev() {
            let key = &mut self.held[i];
            if key.pending_up.is_some()
                || key
                    .until
                    .zip(now_ms)
                    .is_some_and(|(deadline, now)| deadline <= now)
            {
                if key.physical || key.screen {
                    key.until = None;
                } else {
                    ok &= self.release(i, send);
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
