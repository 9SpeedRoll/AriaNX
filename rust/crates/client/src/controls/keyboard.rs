//! A controller hold and any number of fingers may own the same physical key.
//! Merge them before calling PlayingInput::screen_keys, which shares release
//! bookkeeping with timed shortcuts and the USB keyboard.
use super::*;
use artemis_locale::{Action as KeyAction, Key, KEYBOARD_LOCALES};
use artemis_overlay::keyboard::{Grid, Position};
use artemis_pad::Peripherals;

struct Contact {
    id: u32,
    position: Option<Position>,
    start: u64,
    started_above: bool,
    used: bool,
}
#[derive(Default)]
pub(super) struct DesktopTouch {
    id: u32,
    origin: [u32; 2],
    dragging: bool,
}
pub(super) enum Pointer {
    Click([u32; 2]),
    Start([u32; 2], [u32; 2]),
    Move([u32; 2]),
    Up,
}

pub(super) struct KeyboardView {
    grid: Grid,
    pub(super) hints_until: Option<u64>,
    labels: display::Labels,
    hangul: bool,
    // StreamingView::addKeyboard creates a non-focusable keyboard. The
    // StreamingInputOverlay keyboard instead takes over the controller.
    touch_only: bool,
    controller: Option<Key>,
    contacts: Vec<Contact>,
    desktop: Option<DesktopTouch>,
    pub(super) pointer: Option<Pointer>,
    once: Vec<(Key, u64)>,
    consumed: bool,
    choosing: Option<usize>,
    touch: display::Touch,
    blocked: bool,
    frame: Option<display::Frame>,
}

impl KeyboardView {
    pub fn new(p: &Profile, touch_only: bool, hints_until: Option<u64>) -> Self {
        let mut labels = display::Labels::default();
        let hangul = labels.supports(KEYBOARD_LOCALES[5], 25);
        Self {
            labels,
            hangul,
            grid: Grid::new(p.keyboard_type, p.keyboard_locale),
            hints_until,
            touch_only,
            controller: None,
            contacts: vec![],
            desktop: None,
            pointer: None,
            once: vec![],
            consumed: false,
            choosing: None,
            touch: Default::default(),
            // The fingers which opened this keyboard must never type.
            blocked: touch_only,
            frame: None,
        }
    }
    fn locale_name(&self, index: usize) -> &'static str {
        if self.hangul && index == 5 {
            KEYBOARD_LOCALES[index]
        } else {
            artemis_overlay::keyboard::locale_name(index)
        }
    }
    pub fn gameplay(&self) -> bool {
        self.touch_only && self.choosing.is_none()
    }
    pub fn page(&self, profile: &Profile, message: Option<&str>) -> display::Page {
        let (accept, back) = if profile.swap_ui_ab {
            ("B", "A")
        } else {
            ("A", "B")
        };
        let (delete, space) = if profile.swap_ui_xy {
            ("Y", "X")
        } else {
            ("X", "Y")
        };
        let mut page = if let Some(selected) = self.choosing {
            let mut p = display::Page::rows(
                "Keyboard language",
                (0..KEYBOARD_LOCALES.len()).map(|i| self.locale_name(i)),
            );
            p.selected = selected;
            self.touch.apply_scroll(&mut p);
            p.footer = format!("{back} Back    {accept} Select");
            p
        } else {
            // Both live video and input-only screens compare this page to
            // invalidate their cached overlay even on an idle desktop.
            let title = if self.hints_until.is_some() {
                self.grid.title_with_locale(|i| self.locale_name(i))
            } else {
                String::new()
            };
            let mut p = display::Page::rows(title, self.grid.lines());
            p.selected = self.grid.focus.0;
            p.footer = if self.hints_until.is_none() {
                String::new()
            } else if self.touch_only {
                match profile.keyboard_fingers {
                    n @ (3 | 4) => format!("Tap above to click    {n} fingers above to hide"),
                    _ => "Tap above to click    Tap Hide to close".into(),
                }
            } else {
                format!("{back} Back    {accept} Key    {delete} Delete    {space} Space    L/R Cursor    + Language    ZL Type")
            };
            p
        };
        if let Some(text) = message {
            page.footer = text.into();
        }
        page.layout = display::Layout::Overlay;
        page
    }
    pub fn draw(
        &mut self,
        mode: display::Mode,
        p: &Profile,
        message: Option<&str>,
        catalog: Option<&crate::localized::Catalog>,
    ) -> Option<&display::Frame> {
        if self.choosing.is_some() {
            return None;
        }
        let page = self.page(p, message);
        let mut footer = page.footer;
        if let Some(c) = catalog.filter(|c| c.code() != "en-US") {
            let translated = crate::localized::hints(c, &footer);
            if self.labels.supports(&translated, 23) {
                footer = translated;
            }
        }
        if self.frame.as_ref().is_none_or(|f| f.mode() != mode) {
            self.frame = Some(display::Frame::new(mode));
        }
        let frame = self.frame.as_mut()?;
        if page.title.is_empty() && footer.is_empty() {
            self.grid
                .draw_without_header(frame.rgba_mut(), mode.dimensions().0)?;
            return Some(frame);
        }
        let y = self.grid.draw_keys(frame.rgba_mut(), mode.dimensions().0)?;
        self.labels.centered(
            frame,
            [18, y, 376, 48],
            &page.title,
            25,
            [255, 220, 233, 255],
        );
        self.labels
            .centered(frame, [408, y, 746, 48], &footer, 23, [255; 4]);
        Some(frame)
    }

    pub fn down(&self) -> Vec<u16> {
        self.grid.held().collect()
    }

    /// Ordinary USB key-ups are suppressed while a finger owns the key.
    /// A release for a still-held key means the session has canceled input
    /// (e.g. the first sample of a menu chord). Require fresh touches.
    pub fn released_by_gameplay(&mut self, code: u16) {
        if self.gameplay() && self.grid.held().any(|held| held == code) {
            self.clear();
        }
    }

    fn clear(&mut self) {
        self.controller = None;
        self.contacts.clear();
        self.desktop = None;
        self.once.clear();
        self.grid.locked.clear();
        self.consumed = false;
        self.grid.keyboard.release_all();
        self.blocked = true;
        self.touch = Default::default();
    }

    fn select(&mut self, pos: Position, now: u64) {
        let b = self.grid.button(pos);
        match b.action {
            KeyAction::SelectLocale => {
                self.clear();
                self.choosing = Some(self.grid.keyboard.locale());
            }
            KeyAction::SwitchPage => {
                self.controller = None;
                self.contacts.clear();
                self.grid.switch_page();
                self.once.retain(|&(k, _)| self.grid.keyboard.is_down(k));
                self.grid.locked.retain(|&k| self.grid.keyboard.is_down(k));
                self.blocked = true;
            }
            KeyAction::Key(key) if b.toggle || key == Key::Win => {
                if self
                    .once
                    .iter()
                    .any(|&(k, t)| k == key && now.saturating_sub(t) <= 320)
                {
                    self.grid.locked.push(key);
                } else if self.grid.locked.contains(&key)
                    || self.once.iter().any(|&(k, _)| k == key)
                {
                    self.grid.locked.retain(|&k| k != key);
                    self.grid.keyboard.release(key);
                } else {
                    self.once.push((key, now));
                    self.grid.keyboard.press(key);
                    return;
                }
                self.once.retain(|&(k, _)| k != key);
            }
            KeyAction::Key(key) => self.controller = Some(key),
        }
    }

    /// The open language list has no further item in this direction.
    pub(super) fn at_end(&self, button: Button) -> bool {
        match button {
            Button::Up => self.choosing == Some(0),
            Button::Down => self.choosing == Some(KEYBOARD_LOCALES.len() - 1),
            _ => false,
        }
    }

    fn locale(
        &mut self,
        m: &mut Overlay,
        edge: Option<Button>,
        point: Option<(usize, usize)>,
        now: u64,
    ) -> Vec<Effect> {
        let Some(mut selected) = self.choosing else {
            return vec![];
        };
        let p = &m.live().profile;
        let mut page = self.page(p, None);
        let tap = if edge.is_some() {
            self.touch = Default::default();
            self.blocked = point.is_some();
            page.stop_scroll()
        } else {
            self.touch.sample_at(&mut page, point, now)
        };
        if edge == Some(if p.swap_ui_ab { Button::A } else { Button::B })
            || tap == Some(display::Action::Back)
        {
            self.choosing = None;
            self.clear();
            return vec![];
        }
        if let Some(display::Action::Activate(i) | display::Action::Focus(i)) = tap {
            selected = i;
        }
        if (edge == Some(if p.swap_ui_ab { Button::B } else { Button::A }) && tap.is_none())
            || matches!(tap, Some(display::Action::Activate(_)))
        {
            self.grid.set_locale(selected);
            self.choosing = None;
            self.clear();
            return m.select_keyboard_locale(selected);
        }
        let n = KEYBOARD_LOCALES.len();
        self.choosing = Some(match edge {
            Some(Button::Up) => (selected + n - 1) % n,
            Some(Button::Down) => (selected + 1) % n,
            _ => selected,
        });
        vec![]
    }

    fn touches(&mut self, raw: &Peripherals, now: u64, count: i32) -> bool {
        let fingers = &raw.touches[..(raw.touch_count as usize).min(raw.touches.len())];
        let top = self.grid.rows[0][0].rect[1];
        // A key sliding off its cap never becomes a desktop contact.
        let hints = self.hints_until.is_some();
        let above = |x: u32, y: u32| (y as usize) < top - if hints || x >= 1160 { 54 } else { 4 };
        if matches!(count, 3 | 4)
            && fingers.len() == count as usize
            && fingers.iter().all(|f| {
                above(f.x, f.y)
                    && self
                        .contacts
                        .iter()
                        .find(|c| c.id == f.id)
                        .is_none_or(|c| c.started_above)
            })
        {
            return true;
        }
        // A second desktop finger cancels the pending click before a chord forms.
        if fingers.iter().filter(|f| above(f.x, f.y)).count() > 1
            && self.desktop.as_ref().is_some_and(|d| !d.dragging)
        {
            self.desktop = None;
        }
        if let Some(d) = &mut self.desktop {
            if let Some(f) = fingers.iter().find(|f| f.id == d.id) {
                let xy = [f.x, f.y];
                if !d.dragging
                    && f.x.abs_diff(d.origin[0]).max(f.y.abs_diff(d.origin[1]))
                        > artemis_input::TOUCH_SLOP_PX
                {
                    self.pointer = Some(Pointer::Start(d.origin, xy));
                    d.dragging = true;
                } else if d.dragging {
                    self.pointer = Some(Pointer::Move(xy));
                }
            } else {
                self.pointer = Some(if d.dragging {
                    Pointer::Up
                } else {
                    Pointer::Click(d.origin)
                });
                self.desktop = None;
            }
        }
        let mut released = Vec::new();
        self.contacts.retain_mut(|c| {
            if let Some(f) = fingers.iter().find(|f| f.id == c.id) {
                if c.position != self.grid.hit(f.x as usize, f.y as usize) {
                    c.position = None;
                }
                true
            } else {
                if let Some(pos) = c.position {
                    released.push((pos, c.used, now.saturating_sub(c.start)));
                }
                false
            }
        });
        for (pos, used, age) in released {
            let b = self.grid.button(pos);
            match b.action {
                KeyAction::Key(k) if b.toggle || k == Key::Win => {
                    if !used && age < 400 {
                        self.select(pos, now);
                    } else if !self.once.iter().any(|&(key, _)| key == k)
                        && !self.grid.locked.contains(&k)
                    {
                        self.grid.keyboard.release(k);
                    }
                }
                KeyAction::Key(_) => {}
                _ => self.select(pos, now),
            }
            if self.blocked {
                return false;
            }
        }
        for f in fingers {
            if self.contacts.iter().any(|c| c.id == f.id) {
                continue;
            }
            let pos = self.grid.hit(f.x as usize, f.y as usize);
            if let Some(pos) = pos {
                self.grid.focus = pos;
            } else if (f.y as usize) < top - 4 {
                if f.x >= 1160 && f.y as usize >= top - 54 {
                    return true;
                }
                if self.desktop.is_none() && fingers.len() == 1 && above(f.x, f.y) {
                    self.desktop = Some(DesktopTouch {
                        id: f.id,
                        origin: [f.x, f.y],
                        dragging: false,
                    });
                }
            }
            self.contacts.push(Contact {
                id: f.id,
                position: pos,
                start: now,
                started_above: above(f.x, f.y),
                used: false,
            });
        }
        false
    }

    pub(super) fn consume_once(&mut self) {
        self.consumed = true;
        for c in &mut self.contacts {
            c.used = true;
        }
    }

    fn merge_holds(&mut self) {
        if matches!(self.pointer, Some(Pointer::Click(_) | Pointer::Up)) {
            self.consume_once();
        }

        // A second letter may arrive without an empty frame between keys.
        let newly_pressed = |k| !self.grid.keyboard.is_down(k);
        let next_key = self.consumed
            && (self.controller.is_some_and(newly_pressed)
                || self.contacts.iter().filter_map(|c| c.position).any(|pos| {
                    let b = self.grid.button(pos);
                    match b.action {
                        KeyAction::Key(k) if !b.toggle && k != Key::Win => newly_pressed(k),
                        _ => false,
                    }
                }));
        let mut regular = self.controller.is_some();
        for cap in self.grid.rows.iter().flatten() {
            if let KeyAction::Key(k) = cap.button.action {
                if !self.once.iter().any(|&(key, _)| key == k) && !self.grid.locked.contains(&k) {
                    self.grid.keyboard.release(k);
                }
            }
        }
        if let Some(k) = self.controller {
            self.grid.keyboard.press(k);
        }
        for c in &self.contacts {
            if let Some(pos) = c.position {
                let b = self.grid.button(pos);
                if let KeyAction::Key(k) = b.action {
                    if !b.toggle && k != Key::Win {
                        regular = true;
                        self.grid.keyboard.press(k);
                    }
                }
            }
        }
        if self.consumed && (!regular || next_key) {
            for (key, _) in self.once.drain(..) {
                self.grid.keyboard.release(key);
            }
        }
        self.consumed = regular && !self.once.is_empty();
        for c in &mut self.contacts {
            if let Some(pos) = c.position {
                let b = self.grid.button(pos);
                if let KeyAction::Key(k) = b.action {
                    if b.toggle || k == Key::Win {
                        c.used |= regular;
                        self.grid.keyboard.press(k);
                    }
                }
            }
        }
    }

    pub fn update(
        &mut self,
        m: &mut Overlay,
        edge: Option<Button>,
        pad: Pad,
        raw: &Peripherals,
        text: &mut bool,
        now: u64,
    ) -> Vec<Effect> {
        use Button::*;
        let p = &m.live().profile;
        let accept = if p.swap_ui_ab { B } else { A };
        let cancel = if p.swap_ui_ab { A } else { B };
        if self.blocked {
            if raw.touch_count != 0 || pad.buttons.has(accept) {
                return vec![];
            }
            self.blocked = false;
        }
        if self.choosing.is_some() {
            if raw.touch_count > 1 {
                self.clear();
                return vec![];
            }
            let point = (raw.touch_count == 1)
                .then(|| (raw.touches[0].x as usize, raw.touches[0].y as usize));
            return self.locale(m, edge, point, now);
        }
        if edge == Some(cancel) || self.touches(raw, now, p.keyboard_fingers) {
            return m.back();
        }
        if self.blocked {
            return vec![];
        }
        if !pad.buttons.has(accept) {
            self.controller = None;
        }
        match edge {
            Some(Up | Down | Left | Right) => {
                self.controller = None;
                let (dx, dy) = match edge {
                    Some(Up) => (0, -1),
                    Some(Down) => (0, 1),
                    Some(Left) => (-1, 0),
                    _ => (1, 0),
                };
                self.grid.move_focus(dx, dy);
            }
            Some(Start) => {
                self.clear();
                self.choosing = Some(self.grid.keyboard.locale());
            }
            Some(Lt) => {
                self.clear();
                *text = true;
                return vec![Effect::ReleaseInput];
            }
            Some(b) if b == accept => self.select(self.grid.focus, now),
            Some(b) => {
                self.merge_holds();
                let effects = m.press(b);
                // The controller sends its timed key after screen_keys this frame.
                if effects.iter().any(|e| matches!(e, Effect::Key(_))) {
                    self.consume_once();
                }
                return effects;
            }
            None => {}
        }
        self.merge_holds();
        vec![]
    }
}

#[cfg(test)]
mod caption_tests {
    use super::*;

    #[test]
    fn keyboard_uses_localized_captions_or_a_legible_fallback_in_both_modes() {
        let profile = Profile {
            keyboard_type: 1,
            keyboard_locale: 5,
            ..Profile::default()
        };
        let mut keyboard = KeyboardView::new(&profile, false, Some(4_000));
        assert!(keyboard
            .page(&profile, None)
            .title
            .contains("Korean (Dubeolsik)"));
        let ko = crate::localized::Catalog::new("ko", "").unwrap();
        let fr = crate::localized::Catalog::new("fr", "").unwrap();
        for mode in [display::Mode::Handheld, display::Mode::Docked] {
            let english = keyboard
                .draw(mode, &profile, None, None)
                .unwrap()
                .rgba()
                .to_vec();
            // Desktop has the bundled fonts but no libnx. Unsupported Hangul
            // hints should fall back to English, never a row of question marks.
            let fallback = keyboard.draw(mode, &profile, None, Some(&ko)).unwrap();
            assert!(fallback.rgba() == english);
            let localized = keyboard.draw(mode, &profile, None, Some(&fr)).unwrap();
            assert!(localized.rgba() != english);
            // Changing only the header must not disturb the keycaps.
            let offset = mode.dimensions().0 * mode.dimensions().1 * 3;
            assert!(localized.rgba()[offset..] == english[offset..]);
        }
    }
}
