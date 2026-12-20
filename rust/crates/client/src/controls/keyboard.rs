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
                "Tap above to close    Controller and USB input stay in game".into()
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
            .centered(frame, [414, y, 848, 48], &footer, 23, [255; 4]);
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
        self.grid.keyboard.release_all();
        self.blocked = true;
        self.touch = Default::default();
    }

    fn select(&mut self, pos: Position) {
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
                self.blocked = true;
            }
            KeyAction::Key(key) if b.toggle => self.grid.keyboard.toggle(key),
            KeyAction::Key(key) => self.controller = Some(key),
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

    fn touches(&mut self, raw: &Peripherals) -> bool {
        let fingers = &raw.touches[..(raw.touch_count as usize).min(raw.touches.len())];
        let mut released = Vec::new();
        self.contacts.retain_mut(|c| {
            if let Some(f) = fingers.iter().find(|f| f.id == c.id) {
                if c.position != self.grid.hit(f.x as usize, f.y as usize) {
                    c.position = None;
                }
                true
            } else {
                if let Some(pos) = c.position {
                    let b = self.grid.button(pos);
                    if b.toggle || !matches!(b.action, KeyAction::Key(_)) {
                        released.push(pos);
                    }
                }
                false
            }
        });
        for pos in released {
            self.select(pos);
            // A page or language change invalidates the old hit targets.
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
            } else if (f.y as usize) + 54 < self.grid.rows[0][0].rect[1] {
                return true;
            }
            self.contacts.push(Contact {
                id: f.id,
                position: pos,
            });
        }
        false
    }

    fn merge_holds(&mut self) {
        for cap in self.grid.rows.iter().flatten() {
            if let KeyAction::Key(key) = cap.button.action {
                if !cap.button.toggle {
                    self.grid.keyboard.release(key);
                }
            }
        }
        if let Some(key) = self.controller {
            self.grid.keyboard.press(key);
        }
        for pos in self.contacts.iter().filter_map(|c| c.position) {
            let b = self.grid.button(pos);
            if let KeyAction::Key(k) = b.action {
                if !b.toggle {
                    self.grid.keyboard.press(k);
                }
            }
        }
    }

    pub(super) fn frontend_keys(&self) -> Vec<Vec<&'static str>> {
        if self.choosing.is_some() {
            return vec![];
        }
        self.grid
            .rows
            .iter()
            .map(|row| row.iter().map(|cap| self.grid.label(cap.button)).collect())
            .collect()
    }
    pub(super) fn frontend_action(
        &mut self,
        m: &mut Overlay,
        action: display::Action,
        text: &mut bool,
        now: u64,
    ) -> Vec<Effect> {
        use artemis_host_ui::keys;
        use display::Action as A;
        let accept = if m.live().profile.swap_ui_ab {
            Button::B
        } else {
            Button::A
        };
        let edge = match action {
            A::Back | A::Buttons(keys::B) => {
                if m.live().profile.swap_ui_ab {
                    Button::A
                } else {
                    Button::B
                }
            }
            A::Buttons(keys::UP) => Button::Up,
            A::Buttons(keys::DOWN) => Button::Down,
            A::Buttons(keys::LEFT) => Button::Left,
            A::Buttons(keys::RIGHT) => Button::Right,
            A::Buttons(keys::A) => accept,
            A::Activate(i) if self.choosing.is_some() && i < KEYBOARD_LOCALES.len() => {
                self.choosing = Some(i);
                accept
            }
            A::Activate(i) if self.choosing.is_none() => {
                let pos = (i / 256, i % 256);
                if self
                    .grid
                    .rows
                    .get(pos.0)
                    .and_then(|r| r.get(pos.1))
                    .is_none()
                {
                    return vec![];
                }
                self.grid.focus = pos;
                self.select(pos);
                self.merge_holds();
                return vec![];
            }
            _ => return vec![],
        };
        self.update(
            m,
            Some(edge),
            Pad::default(),
            &Peripherals::default(),
            text,
            now,
        )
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
        if edge == Some(cancel) || self.touches(raw) {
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
            Some(b) if b == accept => self.select(self.grid.focus),
            Some(b) => {
                self.merge_holds();
                return m.press(b);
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
