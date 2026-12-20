use artemis_input::{Event, Keyboard};

/// Snapshot of libnx's USB keyboard usage bitmap and modifier word.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Keys {
    pub bits: [u64; 4],
    pub modifiers: u64,
}

/// Standard USB keyboard usage to Windows VK, independent of the host layout.
/// Keep keypad Enter and main Enter under one VK owner.
pub fn usb_to_vk(usage: u8) -> Option<u16> {
    let key = match usage {
        4..=29 => usage - 4 + b'A',
        30..=38 => usage - 30 + b'1',
        39 => b'0',
        40..=57 => [
            13, 27, 8, 9, 32, 0xbd, 0xbb, 0xdb, 0xdd, 0xdc, 0xdc, 0xba, 0xde, 0xc0, 0xbc, 0xbe,
            0xbf, 0x14,
        ][usize::from(usage - 40)],
        58..=69 => usage - 58 + 0x70,
        70..=88 => [
            0x2c, 0x91, 0x13, 0x2d, 0x24, 0x21, 0x2e, 0x23, 0x22, 0x27, 0x25, 0x28, 0x26, 0x90,
            0x6f, 0x6a, 0x6d, 0x6b, 13,
        ][usize::from(usage - 70)],
        89..=97 => usage - 89 + 0x61,
        98 => 0x60,
        99 => 0x6e,
        100 => 0xe2,
        101 => 0x5d,
        103 => 0xbb,
        104..=115 => usage - 104 + 0x7c,
        133 => 0x6c,
        224..=231 => [0xa2, 0xa0, 0xa4, 0x5b, 0xa3, 0xa1, 0xa5, 0x5c][usize::from(usage - 224)],
        _ => return None,
    };
    Some(key.into())
}

#[derive(Default)]
pub(crate) struct Usb {
    held: Vec<u16>,
}

fn modifier(vk: u16) -> u8 {
    match vk {
        0xa0 | 0xa1 => 1,
        0xa2 | 0xa3 => 2,
        0xa4 | 0xa5 => 4,
        0x5b | 0x5c => 8,
        _ => 0,
    }
}

impl Keys {
    fn virtual_keys(self) -> Vec<u16> {
        let mut out = Vec::new();
        for (word, mut bits) in self.bits.into_iter().enumerate() {
            while bits != 0 {
                let usage = (word * 64 + bits.trailing_zeros() as usize) as u8;
                bits &= bits - 1;
                if let Some(key) = usb_to_vk(usage) {
                    if !out.contains(&key) {
                        out.push(key);
                    }
                }
            }
        }
        // Some keyboards supply modifiers only in the separate HID word.
        for (bit, left, right) in [
            (1, 0xa2, 0xa3),
            (2, 0xa0, 0xa1),
            (4, 0xa4, 0xa4),
            (8, 0xa5, 0xa5),
            (16, 0x5b, 0x5c),
        ] {
            if self.modifiers & bit != 0 && !out.contains(&left) && !out.contains(&right) {
                out.push(left);
            }
        }
        out
    }
}

impl Usb {
    pub fn update(
        &mut self,
        keys: Keys,
        keyboard: &mut Keyboard,
        mut send: impl FnMut(Event) -> bool,
    ) -> bool {
        let wanted = keys.virtual_keys();
        let mut ok = true;
        // Release old action keys before their modifiers. Keyboard owns retry
        // of a rejected up, even if the USB device disappears.
        for mods in [false, true] {
            for i in (0..self.held.len()).rev() {
                let vk = self.held[i];
                if (modifier(vk) != 0) == mods && !wanted.contains(&vk) {
                    self.held.remove(i);
                    ok &= keyboard.physical(vk, false, self.modifiers(), &mut send);
                }
            }
        }
        for mods in [true, false] {
            for &vk in &wanted {
                if ok && (modifier(vk) != 0) == mods && !self.held.contains(&vk) {
                    ok = keyboard.physical(vk, true, self.modifiers() | modifier(vk), &mut send);
                    if ok {
                        self.held.push(vk);
                    }
                }
            }
        }
        ok
    }

    fn modifiers(&self) -> u8 {
        self.held.iter().fold(0, |m, &vk| m | modifier(vk))
    }
}
