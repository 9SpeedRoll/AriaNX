use super::*;
use artemis_pad::Peripherals;

#[derive(Default)]
pub(super) struct View {
    previous: Buttons,
    repeat: u64,
    touch: display::Touch,
    touching: bool,
    touch_x: usize,
    message: Option<&'static str>,
    capture: Option<BindingCapture>,
    players: Option<usize>,
    text: bool,
    key: usize,
    scroll: Option<usize>,
}
struct BindingCapture {
    action: Action,
    start: Option<u64>,
    ids: Vec<i32>,
    ready: bool,
}

fn title(page: Page) -> &'static str {
    match page {
        Page::Quick => "Quick Actions",
        Page::More => "More",
        Page::Options => "Options",
        Page::Controllers => "Controllers",
        Page::Diagnostics => "Diagnostics",
        Page::Clipboard => "Clipboard",
        Page::Performance => "Performance",
        Page::Commands => "Server commands",
        Page::Shortcuts => "Host shortcuts",
        Page::Display => "Display",
        Page::Disconnect => "Disconnect",
        Page::Confirm { .. } => "Confirm disconnect",
        Page::Mouse => "Mouse controls",
        Page::Keyboard => "Keyboard",
        Page::Closed => "",
    }
}
fn binding(ids: &[i32]) -> String {
    const LABELS: [&str; 17] = [
        "ZL", "L", "LS", "Up", "Right", "Down", "Left", "Minus", "Guide", "Plus", "RS", "Y", "B",
        "A", "X", "R", "ZR",
    ];
    if ids.is_empty() {
        return "Off".into();
    }
    ids.iter()
        .filter_map(|&i| LABELS.get(i as usize).copied())
        .collect::<Vec<_>>()
        .join(" + ")
}

fn keys(layout: i32) -> Vec<u16> {
    let mut keys = match layout {
        2 => "7894561230",
        _ => "QWERTYUIOPASDFGHJKLZXCVBNM1234567890",
    }
    .encode_utf16()
    .collect::<Vec<_>>();
    keys.extend([13, 32, 8, 0x1b, 9, 0x25, 0x26, 0x27, 0x28]);
    if layout != 2 {
        keys.extend([0xbe, 0xbc, 0xba, 0xbf, 0xbd, 0xbb, 0xde, 0xdb, 0xdd, 0xdc]);
    }
    if matches!(layout, 1 | 3) {
        keys.extend(0x70..=0x7b);
    }
    if layout == 1 {
        keys.extend([0x2e, 0x24, 0x23, 0x21, 0x22, 0x14, 0x5b]);
    }
    keys
}

impl View {
    pub fn notice(&mut self, message: &'static str) {
        self.message = Some(message);
    }
    pub fn take_text_request(&mut self) -> bool {
        std::mem::take(&mut self.text)
    }
    pub fn reset_touch(&mut self) {
        self.touch = Default::default();
        self.touching = false;
        self.scroll = None;
    }
    pub fn reset_input(&mut self) {
        self.previous = Buttons::default();
        self.reset_touch();
    }
    pub fn capture(&mut self, action: Action) {
        self.capture = Some(BindingCapture {
            action,
            start: None,
            ids: vec![],
            ready: false,
        });
    }
    pub fn players(&mut self, count: usize) {
        self.players = Some(count);
    }

    pub fn page(&self, m: &Overlay) -> Option<display::Page> {
        let page = m.page();
        let live = m.live();
        let (accept, back) = if live.profile.swap_ui_ab {
            ("B", "A")
        } else {
            ("A", "B")
        };
        let keyboard = if live.profile.swap_ui_xy { "Y" } else { "X" };
        if page == Page::Closed || (page == Page::Mouse && !live.hints) {
            return None;
        }
        let mut out = if let Some(c) = &self.capture {
            display::Page::rows(
                "Button binding",
                vec![
                    if c.ready {
                        "Use this binding?"
                    } else {
                        "Press buttons for 4 seconds"
                    }
                    .into(),
                    binding(&c.ids),
                ],
            )
        } else if let Some(count) = self.players {
            display::Page::rows(
                "Connected controllers",
                if count == 0 {
                    vec!["No controllers".into()]
                } else {
                    (1..=count)
                        .map(|i| format!("P{i}  /  Host slot {i}"))
                        .collect()
                },
            )
        } else if page == Page::Mouse {
            let (move_stick, scroll_stick) = if live.profile.swap_mouse_sticks {
                ("Right", "Left")
            } else {
                ("Left", "Right")
            };
            let click = if live.profile.swap_mouse_keys {
                "ZL / ZR"
            } else {
                "ZR / ZL"
            };
            display::Page::rows(
                title(page),
                [
                    format!("{keyboard}  Keyboard"),
                    format!("{move_stick} stick  Move"),
                    format!("{scroll_stick} stick  Scroll"),
                    format!("{click}  Left / right click"),
                    "L / R  Slow / fast".into(),
                    "Minus  Hide hints".into(),
                ],
            )
        } else if page == Page::Keyboard {
            let mut out = display::Page::rows(
                title(page),
                keys(live.profile.keyboard_type).into_iter().map(|key| {
                    artemis_input::key_symbol(key).unwrap_or_else(|| format!("{key:X}"))
                }),
            );
            out.selected = self.key;
            out
        } else {
            let rows = m.rows();
            let focus = m.focused();
            let selected = rows
                .iter()
                .position(|r| Some(r.action) == focus)
                .unwrap_or(0);
            let mut out = display::Page::rows(
                title(page),
                rows.into_iter().map(|row| {
                    let detail = match row.action {
                        Action::GuideButtons => binding(&live.guide_buttons),
                        Action::MouseButtons | Action::Open(Page::Mouse) => {
                            binding(&live.mouse_buttons)
                        }
                        _ => row.detail,
                    };
                    display::Row {
                        label: row.title,
                        detail,
                        disabled: !row.enabled,
                        percent: row.progress.map(|v| (v * 100.).round() as u8),
                        ..Default::default()
                    }
                }),
            );
            out.selected = self.scroll.unwrap_or(selected);
            out
        };
        out.layout = display::Layout::Overlay;
        let footer = if self.capture.is_some() || self.players.is_some() {
            format!("{back} Back     {accept} OK")
        } else if page == Page::Keyboard {
            format!("{back} Back   {accept} Key   ZL Type   {keyboard} Delete")
        } else if page == Page::Mouse {
            format!("{back} Back   {keyboard} Keyboard")
        } else if m.tabs().contains(&page) {
            format!("{back} Back   {accept} Select   L/R Tabs")
        } else {
            format!("{back} Back   {accept} Select")
        };
        out.footer = self.message.unwrap_or(&footer).into();
        Some(out)
    }

    fn edge(&mut self, pad: Pad, pressed: Buttons, now: u64, stick: bool) -> Option<Button> {
        use Button::*;
        let [x, y] = pad.left;
        let held: Buttons = KEYS
            .into_iter()
            .filter(|&b| {
                pad.buttons.has(b)
                    || stick
                        && match b {
                            Up => y < -0.6,
                            Down => y > 0.6,
                            Left => x < -0.6,
                            Right => x > 0.6,
                            _ => false,
                        }
            })
            .collect();
        let edge = [B, A, X, Y, Lb, Rb, Back, Lt, Up, Down, Left, Right]
            .into_iter()
            .find(|&b| {
                held.has(b)
                    && if pad.buttons.has(b) {
                        pressed.has(b)
                    } else {
                        !self.previous.has(b)
                    }
            });
        self.previous = held;
        if edge.is_some() {
            self.repeat = now.saturating_add(350);
            return edge;
        }
        if now >= self.repeat {
            self.repeat = now.saturating_add(85);
            return [Up, Down, Left, Right].into_iter().find(|&b| held.has(b));
        }
        None
    }

    pub fn update(
        &mut self,
        m: &mut Overlay,
        pad: Pad,
        pressed: Buttons,
        peripherals: &Peripherals,
        now: u64,
    ) -> Vec<Effect> {
        use Button::*;
        let page = m.page();
        let edge = self.edge(pad, pressed, now, page != Page::Mouse);
        let p = &m.live().profile;
        let accept = if p.swap_ui_ab { B } else { A };
        let cancel = if p.swap_ui_ab { A } else { B };
        if edge.is_some() {
            self.message = None;
        }
        if let Some(c) = &mut self.capture {
            if !c.ready {
                if c.start.is_none() && pad.buttons == Buttons::default() {
                    c.start = Some(now);
                }
                if let Some(start) = c.start {
                    if now.saturating_sub(start) < 4000 {
                        for (i, b) in KEYS.iter().enumerate() {
                            if pad.buttons.has(*b) && !c.ids.contains(&(i as i32)) {
                                c.ids.push(i as i32);
                            }
                        }
                    } else if pad.buttons == Buttons::default() {
                        c.ready = true;
                    }
                }
                return vec![];
            }
            if edge == Some(accept) {
                let c = self.capture.take().unwrap();
                return m.set_buttons(c.action, c.ids);
            }
            if edge == Some(cancel) {
                self.capture = None;
            }
            return vec![];
        }
        if self.players.is_some() {
            if edge == Some(accept) || edge == Some(cancel) {
                self.players = None;
            }
            return vec![];
        }
        if peripherals.touch_count > 1 || edge.is_some() && self.touching {
            self.touch = Default::default();
            self.touching = false;
        }
        let point = (peripherals.touch_count == 1 && edge.is_none()).then(|| {
            let f = peripherals.touches[0];
            (f.x as usize, f.y as usize)
        });
        if point.is_some() || self.touching {
            self.touching = point.is_some();
            if let Some((x, _)) = point {
                self.touch_x = x;
            }
            if let Some(mut visible) = self.page(m) {
                if let Some(action) = self.touch.sample(&mut visible, point) {
                    self.message = None;
                    return self.tap(m, action);
                }
            }
        }
        let Some(button) = edge else {
            return vec![];
        };
        if page == Page::Keyboard {
            let codes = keys(p.keyboard_type);
            match button {
                Up => self.key = self.key.checked_sub(1).unwrap_or(codes.len() - 1),
                Down => self.key = (self.key + 1) % codes.len(),
                Left => self.key = self.key.saturating_sub(7),
                Right => self.key = (self.key + 7).min(codes.len() - 1),
                Lt => self.text = true,
                b if b == accept => return vec![Effect::Key(codes[self.key])],
                _ => return m.press(button),
            }
            return vec![];
        }
        if (self.scroll.is_some() || matches!(page, Page::Performance | Page::Diagnostics))
            && matches!(button, Up | Down)
        {
            let rows = m.rows();
            let focused = m.focused();
            let i = self
                .scroll
                .or_else(|| rows.iter().position(|row| Some(row.action) == focused))
                .unwrap_or(0);
            let next = if button == Up {
                i.saturating_sub(1)
            } else {
                (i + 1).min(rows.len() - 1)
            };
            return self.tap(m, display::Action::Focus(next));
        }
        if self.scroll.is_some() && (button == accept || matches!(button, Left | Right)) {
            return vec![];
        }
        m.press(button)
    }

    fn tap(&mut self, m: &mut Overlay, action: display::Action) -> Vec<Effect> {
        use display::Action::*;
        match action {
            Back => return m.back(),
            Activate(0) if m.page() == Page::Mouse => {
                return m.press(if m.live().profile.swap_ui_xy {
                    Button::Y
                } else {
                    Button::X
                });
            }
            Activate(i) | Focus(i) if m.page() == Page::Keyboard => {
                if let Some(&code) = keys(m.live().profile.keyboard_type).get(i) {
                    self.key = i;
                    if matches!(action, Activate(_)) {
                        return vec![Effect::Key(code)];
                    }
                }
            }
            Activate(i) | Focus(i) => {
                let rows = m.rows();
                let Some(row) = rows.get(i) else {
                    return vec![];
                };
                self.scroll = None;
                if matches!(action, Focus(_)) {
                    if !row.enabled {
                        self.scroll = Some(i);
                    } else {
                        for _ in 0..rows.len() {
                            if m.focused() == Some(row.action) {
                                break;
                            }
                            m.press(Button::Down);
                        }
                    }
                } else if row.progress.is_some() {
                    // Overlay slider track in display's 1280 x 720 touch space.
                    return m.slide(row.action, (self.touch_x as f32 - 72.) / 438.);
                } else {
                    return m.activate(row.action);
                }
            }
            _ => {}
        }
        vec![]
    }
}

#[cfg(target_os = "horizon")]
pub(super) fn rumble(device: u32, strength: u16) -> bool {
    extern "C" {
        fn artemis_pad_rumble(device: u32, low: u16, high: u16, left: u16, right: u16) -> u32;
    }
    // SAFETY: calls run on the HID thread. The shim validates hot-plug generation tokens.
    unsafe { artemis_pad_rumble(device, strength, strength, 0, 0) == 0 }
}
#[cfg(not(target_os = "horizon"))]
pub(super) fn rumble(_: u32, _: u16) -> bool {
    false
}

pub(super) enum Edit {
    Failed,
    #[cfg_attr(not(target_os = "horizon"), allow(dead_code))]
    Exit,
    #[cfg_attr(not(target_os = "horizon"), allow(dead_code))]
    Text(String),
    #[cfg(target_os = "horizon")]
    Cancelled,
}

#[cfg(not(target_os = "horizon"))]
pub(super) fn edit(_: Option<&str>) -> Edit {
    Edit::Failed
}

#[cfg(target_os = "horizon")]
pub(super) fn edit(initial: Option<&str>) -> Edit {
    use std::ffi::{c_char, CStr, CString};
    extern "C" {
        fn artemis_preferences_keyboard(
            title: *const c_char,
            guide: *const c_char,
            initial: *const c_char,
            limit: u32,
            flags: u32,
            out: *mut c_char,
            capacity: usize,
        ) -> i32;
    }
    let title = if initial.is_some() {
        c"Edit clipboard"
    } else {
        c"Type on host"
    };
    let value = initial.unwrap_or_default();
    if value.encode_utf16().count() > 120 || value.chars().any(char::is_control) {
        return Edit::Failed;
    }
    let Ok(text) = CString::new(value) else {
        return Edit::Failed;
    };
    let mut buf = zeroize::Zeroizing::new([0u8; 4096]);
    // SAFETY: the applet borrows terminated strings synchronously and writes
    // at most the supplied capacity. Called on the applet thread only.
    match unsafe {
        artemis_preferences_keyboard(
            title.as_ptr(),
            c"".as_ptr(),
            text.as_ptr(),
            120,
            0,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    } {
        -2 => Edit::Exit,
        0 => Edit::Cancelled,
        1 => match CStr::from_bytes_until_nul(&buf[..])
            .ok()
            .and_then(|s| s.to_str().ok())
        {
            Some(s) => Edit::Text(s.into()),
            None => Edit::Failed,
        },
        _ => Edit::Failed,
    }
}
