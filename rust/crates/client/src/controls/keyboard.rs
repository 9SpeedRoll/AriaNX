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
    pub fn new(p: &Profile, touch_only: bool) -> Self {
        Self {
            grid: Grid::new(p.keyboard_type, p.keyboard_locale),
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
                (0..KEYBOARD_LOCALES.len()).map(artemis_overlay::keyboard::locale_name),
            );
            p.selected = selected;
            p.footer = format!("{back} Back    {accept} Select");
            p
        } else {
            let mut p = display::Page::rows(self.grid.title(), self.grid.lines());
            p.selected = self.grid.focus.0;
            p.footer = if self.touch_only {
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
        let mut footer = self.page(p, message).footer;
        // The in-stream keyboard uses the bundled font without Hangul.
        if let Some(c) = catalog.filter(|c| !matches!(c.code(), "en-US" | "ko")) {
            footer = crate::localized::hints(c, &footer);
        }
        if self.frame.as_ref().is_none_or(|f| f.mode() != mode) {
            self.frame = Some(display::Frame::new(mode));
        }
        let frame = self.frame.as_mut()?;
        self.grid
            .draw(frame.rgba_mut(), mode.dimensions().0, &footer)
            .then_some(frame)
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
    ) -> Vec<Effect> {
        let Some(mut selected) = self.choosing else {
            return vec![];
        };
        let p = &m.live().profile;
        let mut page = self.page(p, None);
        let tap = self.touch.sample(&mut page, point);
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
        if edge == Some(if p.swap_ui_ab { Button::B } else { Button::A })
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

    pub fn update(
        &mut self,
        m: &mut Overlay,
        edge: Option<Button>,
        pad: Pad,
        raw: &Peripherals,
        text: &mut bool,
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
            let point = (raw.touch_count == 1)
                .then(|| (raw.touches[0].x as usize, raw.touches[0].y as usize));
            return self.locale(m, edge, point);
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
