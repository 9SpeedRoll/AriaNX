use super::*;
use artemis_pad::Peripherals;

#[derive(Default)]
pub(super) struct View {
    previous: Buttons,
    last_edge: Option<Button>,
    repeat: u64,
    held_since: u64,
    touch: display::Touch,
    touch_id: Option<u32>,
    ignore_touch: bool,
    drag_anchor: Option<usize>,
    message: Option<&'static str>,
    capture: Option<BindingCapture>,
    players: Option<usize>,
    text: bool,
    pub(super) keyboard: Option<keyboard::KeyboardView>,
    scroll: Option<usize>,
    #[cfg(any(test, feature = "stream-hud"))]
    results: results::Scroller,
    /// The page last drawn and its bottom row.
    window: std::cell::Cell<Option<(Page, usize)>>,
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
        Page::Options => "Options",
        Page::MouseOptions => "Mouse settings",
        Page::KeyboardOptions => "Keyboard settings",
        Page::PictureOptions => "Picture quality",
        Page::PointerOptions => "Advanced pointer options",
        Page::Controllers => "Controllers",
        Page::Diagnostics => "Diagnostics",
        Page::Clipboard => "Clipboard",
        Page::Performance => "Performance",
        Page::Commands => "Server commands",
        Page::Shortcuts => "Host shortcuts",
        Page::Display => "Display",
        Page::ZoomOptions => "Zoom and position",
        Page::HorizontalPan => "Horizontal pan",
        Page::VerticalPan => "Vertical pan",
        Page::Benchmark => "Test my stream",
        Page::ConfirmQuit => "Disconnect",
        Page::Mouse => "Mouse mode",
        Page::Keyboard => "Keyboard",
        Page::Closed => "",
    }
}
fn tab_title(page: Page) -> &'static str {
    match page {
        Page::Quick => "Quick",
        page => title(page),
    }
}
/// Where a change made from this menu ends up, so a preset is never a guess.
/// The temporary clock override needs a reset hint even without a named preset.
fn scope(page: Page, focus: Option<Action>, profile: &Profile, switch: bool) -> String {
    use Action::*;
    if focus == Some(DisplayClock) {
        let default = artemis_locale::on_off(profile.pacing_preset().vsync_default());
        return format!("This stream only. Preset default is {default}.");
    }
    if profile.id.is_empty()
        || matches!(
            page,
            Page::ConfirmQuit | Page::Commands | Page::Shortcuts | Page::Clipboard
        )
    {
        return String::new();
    }
    let mut name: String = profile.name.chars().take(24).collect();
    if name.len() < profile.name.len() {
        name.push('…');
    }
    match focus {
        Some(ShowFps | FpsPosition | StatsDetail | Rotate) => "Saved for this device".into(),
        Some(PinchToZoom) => "Saved to your global settings".into(),
        Some(Action::Debug) => "For this stream only".into(),
        Some(KeyboardType) if profile.keyboard_type_override && !switch => {
            format!("Saved to preset “{name}”")
        }
        Some(KeyboardType) if !profile.keyboard_type_override => {
            "Saved to your global settings".into()
        }
        _ => format!("This stream only · “{name}” is unchanged"),
    }
}
// Physical buttons in the bundled Switch icon font, indexed in binding order.
fn mouse_binding(ids: &[i32]) -> String {
    const ICONS: [&str; 17] = [
        "\u{e0e6}", "\u{e0e4}", "\u{e104}", "\u{e0eb}", "\u{e0ee}", "\u{e0ec}", "\u{e0ed}",
        "\u{e0f0}", "Guide", "\u{e0ef}", "\u{e105}", "\u{e0e3}", "\u{e0e1}", "\u{e0e0}",
        "\u{e0e2}", "\u{e0e5}", "\u{e0e7}",
    ];
    ids.iter()
        .filter_map(|&id| ICONS.get(id as usize).copied())
        .collect::<Vec<_>>()
        .join(" + ")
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

impl View {
    pub fn sync_keyboard(&mut self, m: &Overlay, touch_only: bool, now: u64) {
        self.keyboard = (m.page() == Page::Keyboard).then(|| {
            keyboard::KeyboardView::new(
                &m.live().profile,
                touch_only,
                Some(now.saturating_add(4_000)),
            )
        });
        self.message = None;
    }
    pub fn suspend_input(&mut self, m: &Overlay) {
        // Video recovery clears all input state but does not reopen the keyboard.
        let keyboard = (m.page() == Page::Keyboard).then(|| {
            keyboard::KeyboardView::new(
                &m.live().profile,
                self.gameplay_keyboard(),
                self.keyboard.as_ref().and_then(|k| k.hints_until),
            )
        });
        *self = Self {
            keyboard,
            ..Self::default()
        };
    }
    pub fn expire_keyboard_hints(&mut self, now: u64) {
        if let Some(keyboard) = &mut self.keyboard {
            if keyboard.hints_until.is_some_and(|end| now >= end) {
                keyboard.hints_until = None;
            }
        }
    }
    pub fn gameplay_keyboard(&self) -> bool {
        self.keyboard
            .as_ref()
            .is_some_and(keyboard::KeyboardView::gameplay)
    }
    pub fn keyboard_frame(
        &mut self,
        mode: display::Mode,
        p: &Profile,
        catalog: Option<&crate::localized::Catalog>,
    ) -> Option<&display::Frame> {
        self.keyboard.as_mut()?.draw(mode, p, self.message, catalog)
    }
    pub fn held_keys(&self) -> Option<Vec<u16>> {
        self.keyboard.as_ref().map(|k| k.down())
    }
    pub fn forward_gameplay(&mut self, q: &impl Queue, packet: Input) -> bool {
        if let (
            Some(k),
            Input::Key {
                code,
                pressed: false,
                ..
            },
        ) = (&mut self.keyboard, &packet)
        {
            // PlayingInput retries a rejected release. Do not re-press the
            // canceled key from the old contact during that retry.
            k.released_by_gameplay(*code);
        }
        let action = match &packet {
            Input::Key {
                code,
                pressed: true,
                ..
            } => !matches!(*code, 0x10..=0x12 | 0x5b..=0x5c | 0xa0..=0xa5),
            Input::MouseButton { pressed: true, .. } => true,
            _ => false,
        };
        let sent = q.input(packet);
        if sent && action {
            if let Some(k) = &mut self.keyboard {
                k.consume_once();
            }
        }
        sent
    }
    pub fn notice(&mut self, message: &'static str) {
        self.message = Some(message);
    }
    pub fn take_text_request(&mut self) -> bool {
        std::mem::take(&mut self.text)
    }
    pub fn reset_touch(&mut self) {
        self.touch = Default::default();
        self.touch_id = None;
        self.drag_anchor = None;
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

    // Return the touch or pointer row separately so the localized warning
    // can follow its translated state without relying on text or row order.
    pub fn page(&self, m: &Overlay) -> Option<(display::Page, Option<usize>)> {
        let mut pointer = None;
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
                ("\u{e104}", "\u{e105}")
            } else {
                ("\u{e105}", "\u{e104}")
            };
            let click = if live.profile.swap_mouse_keys {
                "\u{e0e7} / \u{e0e5}"
            } else {
                "\u{e0e5} / \u{e0e7}"
            };
            let (enter, escape) = if live.profile.swap_ui_ab {
                ('\u{e0e1}', '\u{e0e0}')
            } else {
                ('\u{e0e0}', '\u{e0e1}')
            };
            let key = if live.profile.swap_ui_xy {
                '\u{e0e3}'
            } else {
                '\u{e0e2}'
            };
            display::Page::rows(
                title(page),
                [
                    format!("{key}  Keyboard"),
                    format!("{move_stick}  Move"),
                    format!("{scroll_stick}  Scroll"),
                    format!("{click}  Click / right"),
                    format!("{enter} / {escape}  Enter / Esc"),
                    "\u{e0e4} / \u{e0e6}  Slow / fast".into(),
                    "\u{e0f0}  Hide hints".into(),
                ],
            )
        } else if let Some(keyboard) = &self.keyboard {
            return Some((keyboard.page(&live.profile, self.message), None));
        } else {
            let rows = m.rows();
            let focus = m.focused_in(&rows);
            let selected = rows
                .iter()
                .position(|r| Some(r.action) == focus)
                .unwrap_or(0);
            let mut out = display::Page::rows(
                title(page),
                rows.into_iter().enumerate().map(|(i, row)| {
                    if row.action == Action::Pointer {
                        pointer = Some(i);
                    }
                    let detail = match row.action {
                        Action::GuideButtons => binding(&live.guide_buttons),
                        Action::Open(Page::Mouse) if row.detail.is_empty() => {
                            mouse_binding(&live.mouse_buttons)
                        }
                        Action::MouseButtons if !live.mouse_buttons.is_empty() => {
                            mouse_binding(&live.mouse_buttons)
                        }
                        Action::MouseButtons => "Unassigned".into(),
                        _ => row.detail,
                    };
                    display::Row {
                        label: row.title,
                        detail,
                        disabled: !row.enabled,
                        percent: row.progress.map(|v| (v * 100.).round() as u8),
                        buttons: row
                            .button
                            .map(|_| artemis_overlay::pan_step_labels().map(Into::into).into())
                            .unwrap_or_default(),
                        button: row.button.unwrap_or(0),
                        ..Default::default()
                    }
                }),
            );
            out.slider_touch = true;
            out.note = scope(page, focus, &live.profile, cfg!(target_os = "horizon"));
            let tabs = m.tabs();
            if let Some(current) = tabs.iter().position(|&t| t == page) {
                out.tabs = tabs.iter().map(|&t| tab_title(t).into()).collect();
                out.tab = current;
            }
            out.selected = self.drag_anchor.or(self.scroll).unwrap_or(selected);
            out
        };
        out.mouse_hints = page == Page::Mouse && self.capture.is_none() && self.players.is_none();
        out.layout = display::Layout::Overlay;
        out.window = self
            .window
            .get()
            .filter(|(shown, _)| *shown == page)
            .map(|(_, bottom)| bottom);
        self.touch.apply_scroll(&mut out);
        self.window.set(Some((page, out.bottom_line())));
        let footer = if self.capture.is_some() || self.players.is_some() {
            format!("{back} Back     {accept} OK")
        } else if page == Page::Mouse {
            format!("+ Exit   {keyboard} Keyboard")
        } else if m.tabs().contains(&page) {
            format!("{back} Back   {accept} Select   L/R Tabs")
        } else {
            format!("{back} Back   {accept} Select")
        };
        out.footer = self.message.unwrap_or(&footer).into();
        Some((out, pointer))
    }

    /// `hold` is a face button that repeats while held, if it was the last press.
    fn edge(
        &mut self,
        pad: Pad,
        pressed: Buttons,
        now: u64,
        stick: bool,
        hold: Option<Button>,
    ) -> Option<Button> {
        use Button::*;
        let [x, y] = pad.left;
        // Only the stronger axis counts, so scrolling cannot change a value.
        let sideways = x.abs() > y.abs();
        // Engage past 0.6 and hold down to 0.4, so a wavering stick does not
        // count as a new push each time.
        let past = |value: f32, b| value > if self.previous.has(b) { 0.4 } else { 0.6 };
        let held: Buttons = KEYS
            .into_iter()
            .filter(|&b| {
                pad.buttons.has(b)
                    || stick
                        && match b {
                            Up => !sideways && past(-y, Up),
                            Down => !sideways && past(y, Down),
                            Left => sideways && past(-x, Left),
                            Right => sideways && past(x, Right),
                            _ => false,
                        }
            })
            .collect();
        let edge = [B, A, X, Y, Lb, Rb, Back, Lt, Start, Up, Down, Left, Right]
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
            self.last_edge = edge;
            self.held_since = now;
            self.repeat = now.saturating_add(crate::slider::DELAY_MS);
            return edge;
        }
        if now >= self.repeat {
            if self.keyboard.is_some() {
                if let Some(key) = [Lb, Rb, X, Y].into_iter().find(|&b| held.has(b)) {
                    self.repeat = now.saturating_add(120);
                    return Some(key);
                }
            }
            self.repeat = now.saturating_add(crate::slider::interval_ms(
                now.saturating_sub(self.held_since),
            ));
            return hold
                .filter(|&b| held.has(b) && self.last_edge == Some(b))
                .or_else(|| [Up, Down, Left, Right].into_iter().find(|&b| held.has(b)));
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
        if let Some(keyboard) = self.keyboard.as_mut().filter(|k| k.gameplay()) {
            return keyboard.update(m, None, Pad::default(), peripherals, &mut self.text, now);
        }
        #[cfg(any(test, feature = "stream-hud"))]
        let beside_menu = {
            let free = self.touch_id.is_none() && !self.ignore_touch;
            self.results.update(m, pad, peripherals, free, now)
        };
        #[cfg(not(any(test, feature = "stream-hud")))]
        let beside_menu = false;
        let page = m.page();
        let p = &m.live().profile;
        let accept = if p.swap_ui_ab { B } else { A };
        let cancel = if p.swap_ui_ab { A } else { B };
        // Pan steps repeat while held. Nothing else in the menu does.
        let hold =
            (page.pan() && matches!(m.focused(), Some(Action::PanSteps { .. }))).then_some(accept);
        let edge = self.edge(pad, pressed, now, page != Page::Mouse, hold);
        if edge.is_some() {
            self.message = None;
        }
        if let Some(keyboard) = &mut self.keyboard {
            // Languages stop at both ends while held, like every other list.
            let edge = edge.filter(|&b| self.held_since == now || !keyboard.at_end(b));
            return keyboard.update(m, edge, pad, peripherals, &mut self.text, now);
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
        let touches = if beside_menu {
            0
        } else {
            peripherals.touch_count
        };
        let finger = peripherals.touches[0];
        if let Some(action) = self.touch_action(m, touches, finger, edge.is_some(), now) {
            self.message = None;
            if edge != Some(cancel) {
                return self.tap(m, action);
            }
        }
        let Some(button) = edge else {
            return vec![];
        };
        if (self.scroll.is_some() || page.dashboard() || page == Page::Diagnostics)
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
        // A held direction stops at the first or last row. Another press wraps.
        if matches!(button, Up | Down)
            && self.held_since != now
            && !matches!(page, Page::Mouse | Page::Keyboard)
        {
            let rows = m.rows();
            let mut enabled = rows.iter().filter(|row| row.enabled);
            let end = if button == Up {
                enabled.next()
            } else {
                enabled.next_back()
            };
            if end.map(|row| row.action) == m.focused() {
                return vec![];
            }
        }
        // Holding a direction steps a slider only. A switch or a list of
        // choices moves once per push, as it does in Settings.
        if matches!(button, Left | Right)
            && self.held_since != now
            && !matches!(page, Page::Mouse | Page::Keyboard)
        {
            let focused = m.focused();
            if !m
                .rows()
                .iter()
                .any(|row| Some(row.action) == focused && row.progress.is_some())
            {
                return vec![];
            }
        }
        m.press(button)
    }

    fn touch_action(
        &mut self,
        m: &Overlay,
        touches: u32,
        finger: artemis_pad::Finger,
        button: bool,
        now: u64,
    ) -> Option<display::Action> {
        // The strip has no invisible menu targets.
        if m.page() == Page::Mouse {
            return None;
        }
        let down = touches != 0;
        // A second finger or a controller interruption cancels this gesture.
        // Never turn its remaining contact into a tap on a different control.
        if self.ignore_touch
            || button
            || touches > 1
            || (down && self.touch_id.is_some_and(|id| id != finger.id))
        {
            let stop = self
                .touch
                .scrolling()
                .then(|| self.page(m)?.0.stop_scroll())
                .flatten();
            self.touch = Default::default();
            self.touch_id = None;
            self.drag_anchor = None;
            self.ignore_touch = down;
            return stop;
        }
        if !down && self.touch_id.is_none() && !self.touch.scrolling() {
            return None;
        }
        self.touch_id = down.then_some(finger.id);
        let point = down.then_some((finger.x as usize, finger.y as usize));
        let (mut visible, _) = self.page(m)?;
        let action = self.touch.sample_at(&mut visible, point, now);
        if !down {
            self.drag_anchor = None;
        } else if matches!(action, Some(display::Action::Slide(..))) {
            // Focusing a slider in a scrolled menu would otherwise move the
            // original track out from under the finger on the very next frame.
            self.drag_anchor = Some(visible.selected);
        }
        action
    }

    fn tap(&mut self, m: &mut Overlay, action: display::Action) -> Vec<Effect> {
        use display::Action::*;
        match action {
            Back => return m.back(),
            Tab(i) => {
                if let Some(&tab) = m.tabs().get(i) {
                    self.scroll = None;
                    m.select_tab(tab);
                }
            }
            Activate(0) if m.page() == Page::Mouse => {
                return m.press(if m.live().profile.swap_ui_xy {
                    Button::Y
                } else {
                    Button::X
                });
            }
            Slide(i, value) => {
                if let Some(row) = m
                    .rows()
                    .get(i)
                    .filter(|r| r.enabled && r.progress.is_some())
                {
                    self.scroll = None;
                    return m.slide(row.action, f32::from(value) / 1000.);
                }
            }
            RowButton(i, index) => {
                if let Some(row) = m.rows().get(i) {
                    self.scroll = None;
                    return m.press_step(row.action, index);
                }
            }
            Activate(i) | Focus(i) => {
                let rows = m.rows();
                let Some(row) = rows.get(i) else {
                    return vec![];
                };
                self.scroll = None;
                // Touch already drags these sliders. Only the controller opens
                // their step buttons, so a tap on the name just selects it.
                let slider = m.page() == Page::ZoomOptions
                    && matches!(row.action, Action::PanX | Action::PanY);
                if slider || matches!(action, Focus(_)) {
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

#[cfg(test)]
mod scope_tests {
    use super::*;

    #[test]
    fn vsync_alignment_explains_reset_with_or_without_a_preset() {
        for page in [Page::Options, Page::Performance] {
            let mut profile = Profile::default();
            let note = |p: &Profile| scope(page, Some(Action::DisplayClock), p, true);
            for preset in artemis_settings::PacingPreset::ALL {
                profile.set_pacing_preset(preset);
                profile.id.clear();
                let hint = note(&profile);
                assert!(hint.starts_with("This stream only. Preset default is "));
                assert!(hint.contains(artemis_locale::on_off(preset.vsync_default())));
                profile.id = "mobile".into();
                assert_eq!(note(&profile), hint);
            }
        }
    }

    #[test]
    fn the_menu_says_where_a_change_is_saved() {
        let mut p = Profile::default();
        let note = |p: &Profile, focus, switch| scope(Page::Quick, focus, p, switch);
        // No line at all, whichever row has focus, so rows never move.
        for focus in [None, Some(Action::Rotate), Some(Action::KeyboardType)] {
            assert_eq!(note(&p, focus, false), "");
        }
        p.id = "network-mobile".into();
        p.name = "Mobile data".into();
        assert_eq!(
            note(&p, None, false),
            "This stream only · “Mobile data” is unchanged"
        );
        assert_eq!(
            note(&p, Some(Action::Rotate), false),
            "Saved for this device"
        );
        p.keyboard_type_override = true;
        let keyboard = Some(Action::KeyboardType);
        assert_eq!(note(&p, keyboard, false), "Saved to preset “Mobile data”");
        assert_eq!(
            note(&p, keyboard, true),
            "This stream only · “Mobile data” is unchanged"
        );
    }
}
