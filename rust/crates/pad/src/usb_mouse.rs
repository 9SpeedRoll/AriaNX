//! Decode raw USB HID mouse reports into the same runs the system mouse uses.
use crate::{MouseRun, Peripherals};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Field {
    bit: u32,
    size: u32,
}

/// Where one mouse keeps its movement and buttons, from its report descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    id: Option<u8>,
    x: Field,
    y: Field,
    wheel: Option<Field>,
    pan: Option<Field>,
    /// Left, right, middle, back, forward.
    buttons: [Option<Field>; 5],
}

#[derive(Clone, Copy, Default)]
struct Found {
    x: Option<Field>,
    y: Option<Field>,
    wheel: Option<Field>,
    pan: Option<Field>,
    buttons: [Option<Field>; 5],
}

#[derive(Clone, Copy, Default)]
struct Global {
    page: u32,
    size: u32,
    count: u32,
    id: u8,
}

impl Layout {
    pub fn parse(mut descriptor: &[u8]) -> Option<Self> {
        let mut global = Global::default();
        let mut stack = Vec::new();
        let mut usages = Vec::new();
        let (mut first, mut last) = (None, None);
        let mut numbered = false;
        // Bits used and fields found, for each report ID.
        let mut reports = std::collections::BTreeMap::<u8, (u32, Found)>::new();
        while let Some((&prefix, rest)) = descriptor.split_first() {
            if prefix == 0xfe {
                let length = usize::from(*rest.first()?);
                descriptor = rest.get(length + 2..)?;
                continue;
            }
            let length = [0, 1, 2, 4][usize::from(prefix & 3)];
            let data = rest.get(..length)?;
            descriptor = &rest[length..];
            let value = data
                .iter()
                .rev()
                .fold(0u32, |v, &byte| v << 8 | u32::from(byte));
            // A four byte usage carries its own page.
            let usage = |page: u32| {
                if length == 4 {
                    value
                } else {
                    page << 16 | value
                }
            };
            match prefix & 0xfc {
                0x04 => global.page = value,
                0x74 => global.size = value,
                0x94 => global.count = value,
                0x84 => {
                    global.id = value as u8;
                    numbered = true;
                }
                0xa4 => stack.push(global),
                0xb4 => global = stack.pop()?,
                0x08 => usages.push(usage(global.page)),
                0x18 => first = Some(usage(global.page)),
                0x28 => last = Some(usage(global.page)),
                main @ (0x80 | 0x90 | 0xb0 | 0xa0 | 0xc0) => {
                    if main == 0x80 {
                        if global.size > 32 || global.count > 1024 {
                            return None;
                        }
                        let (used, found) = reports.entry(global.id).or_default();
                        // Data, variable fields only. Skip padding and arrays.
                        if value & 3 == 2 {
                            for i in 0..global.count {
                                let usage = match (first, last) {
                                    (Some(a), Some(b)) => Some(a.saturating_add(i).min(b)),
                                    _ => usages.get(i as usize).or(usages.last()).copied(),
                                };
                                let field = Some(Field {
                                    bit: *used + i * global.size,
                                    size: global.size,
                                });
                                let relative = value & 4 != 0;
                                match usage {
                                    Some(0x0001_0030) if relative => found.x = field,
                                    Some(0x0001_0031) if relative => found.y = field,
                                    Some(0x0001_0038) if relative => found.wheel = field,
                                    Some(0x000c_0238) if relative => found.pan = field,
                                    Some(button @ 0x0009_0001..=0x0009_0005) => {
                                        found.buttons[(button - 0x0009_0001) as usize] = field;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        *used = used.checked_add(global.size * global.count)?;
                        if *used > 4096 {
                            return None;
                        }
                    }
                    usages.clear();
                    (first, last) = (None, None);
                }
                _ => {}
            }
        }
        reports.into_iter().find_map(|(id, (_, found))| {
            Some(Self {
                id: numbered.then_some(id),
                x: found.x?,
                y: found.y?,
                wheel: found.wheel,
                pan: found.pan,
                buttons: found.buttons,
            })
        })
    }

    /// Movement, wheel and libnx button bits, or None for another report.
    fn decode(&self, mut report: &[u8]) -> Option<([i32; 2], [i32; 2], u32)> {
        if let Some(id) = self.id {
            let (&first, rest) = report.split_first()?;
            if first != id {
                return None;
            }
            report = rest;
        }
        let read = |field: Field| -> Option<i32> {
            let mut value = 0u32;
            for i in 0..field.size {
                let bit = field.bit + i;
                let byte = *report.get((bit / 8) as usize)?;
                value |= u32::from(byte >> (bit % 8) & 1) << i;
            }
            let shift = 32 - field.size.clamp(1, 32);
            Some(((value << shift) as i32) >> shift)
        };
        let movement = [read(self.x)?, read(self.y)?];
        // One tick for each report, as for the system mouse. Horizontal first.
        let tick = |field: Option<Field>| field.and_then(read).map_or(0, i32::signum);
        let wheel = [tick(self.pan), tick(self.wheel)];
        let buttons = self
            .buttons
            .iter()
            .zip([1, 2, 4, 16, 8])
            .filter(|(field, _)| field.and_then(read).is_some_and(|v| v != 0))
            .fold(0, |mask, (_, bit)| mask | bit);
        Some((movement, wheel, buttons))
    }
}

/// Replaces the system mouse in a frame with every raw report since the last.
#[derive(Default)]
pub struct Merge {
    buttons: u32,
}

impl Merge {
    /// Stale motion is what piled up while nothing was reading. Keep only its
    /// buttons.
    pub fn apply<'a>(
        &mut self,
        layout: &Layout,
        reports: impl Iterator<Item = &'a [u8]>,
        stale: bool,
        frame: &mut Peripherals,
    ) {
        frame.previous_count = 0;
        let mut run = MouseRun {
            buttons: self.buttons,
            ..Default::default()
        };
        let mut used = false;
        for (movement, wheel, buttons) in reports.filter_map(|r| layout.decode(r)) {
            if buttons != run.buttons {
                let slot = frame.previous_count as usize;
                if used && slot < frame.previous.len() {
                    frame.previous[slot] = run;
                    frame.previous_count += 1;
                    run = MouseRun::default();
                }
                run.buttons = buttons;
            }
            used = true;
            if !stale {
                for i in 0..2 {
                    run.movement[i] = run.movement[i].saturating_add(movement[i]);
                    run.wheel[i] = run.wheel[i].saturating_add(wheel[i]);
                }
            }
        }
        self.buttons = run.buttons;
        frame.movement = run.movement;
        frame.wheel = run.wheel;
        frame.buttons = run.buttons;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Five buttons, 16-bit X and Y, wheel and horizontal pan, report ID 2.
    const GAMING: &[u8] = &[
        0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x85, 0x02, 0x09, 0x01, 0xa1, 0x00, 0x05, 0x09, 0x19,
        0x01, 0x29, 0x05, 0x15, 0x00, 0x25, 0x01, 0x95, 0x05, 0x75, 0x01, 0x81, 0x02, 0x95, 0x01,
        0x75, 0x03, 0x81, 0x03, 0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x16, 0x01, 0x80, 0x26, 0xff,
        0x7f, 0x75, 0x10, 0x95, 0x02, 0x81, 0x06, 0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x75, 0x08,
        0x95, 0x01, 0x81, 0x06, 0x05, 0x0c, 0x0a, 0x38, 0x02, 0x81, 0x06, 0xc0, 0xc0,
    ];

    // The boot layout: three buttons and 8-bit movement, without an ID.
    const PLAIN: &[u8] = &[
        0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, 0x05, 0x09, 0x19, 0x01, 0x29, 0x03, 0x95, 0x03, 0x75,
        0x01, 0x81, 0x02, 0x95, 0x01, 0x75, 0x05, 0x81, 0x01, 0x05, 0x01, 0x09, 0x30, 0x09, 0x31,
        0x75, 0x08, 0x95, 0x02, 0x81, 0x06, 0xc0,
    ];

    fn gaming(buttons: u8, x: i16, y: i16, wheel: i8) -> Vec<u8> {
        let mut report = vec![2, buttons];
        report.extend(x.to_le_bytes());
        report.extend(y.to_le_bytes());
        report.extend([wheel as u8, 0]);
        report
    }

    #[test]
    fn reads_wide_movement_wheel_and_side_buttons() {
        let layout = Layout::parse(GAMING).unwrap();
        assert_eq!(
            layout.decode(&gaming(0b11000, -3000, 2000, -1)),
            Some(([-3000, 2000], [0, -1], 16 | 8))
        );
        assert_eq!(layout.decode(&[1, 0, 0, 0, 0, 0, 0, 0]), None);
        assert_eq!(layout.decode(&[2, 0, 1]), None);
        let plain = Layout::parse(PLAIN).unwrap();
        assert_eq!(plain.decode(&[2, 0xff, 5]), Some(([-1, 5], [0, 0], 2)));
    }

    #[test]
    fn rejects_descriptors_without_a_mouse() {
        assert_eq!(Layout::parse(&[]), None);
        assert_eq!(Layout::parse(&GAMING[..20]), None);
        assert_eq!(Layout::parse(&[0x06, 0x00]), None);
    }

    #[test]
    fn keeps_every_count_and_click_in_order() {
        let layout = Layout::parse(GAMING).unwrap();
        let reports = [gaming(0, 5, 0, 0), gaming(1, 7, 1, 0), gaming(0, 11, 0, 1)];
        let mut merge = Merge::default();
        let mut frame = Peripherals::default();
        merge.apply(
            &layout,
            reports.iter().map(Vec::as_slice),
            false,
            &mut frame,
        );
        assert_eq!(frame.previous_count, 2);
        let runs = [frame.previous[0], frame.previous[1]].map(|r| (r.buttons, r.movement));
        assert_eq!(runs, [(0, [5, 0]), (1, [7, 1])]);
        assert_eq!(
            (frame.buttons, frame.movement, frame.wheel),
            (0, [11, 0], [0, 1])
        );
    }

    #[test]
    fn holds_buttons_between_polls_and_drops_stale_motion() {
        let layout = Layout::parse(GAMING).unwrap();
        let mut merge = Merge::default();
        let mut frame = Peripherals::default();
        let press = gaming(1, 100, 100, 1);
        merge.apply(&layout, std::iter::once(press.as_slice()), true, &mut frame);
        assert_eq!(
            (frame.buttons, frame.movement, frame.wheel),
            (1, [0, 0], [0, 0])
        );
        merge.apply(&layout, std::iter::empty(), false, &mut frame);
        assert_eq!((frame.buttons, frame.previous_count), (1, 0));
    }
}
