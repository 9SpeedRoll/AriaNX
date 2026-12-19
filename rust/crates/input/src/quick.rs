use crate::{
    Button, Buttons, Event, Keyboard, Shortcut, ShortcutError, MOVE_LEFT, MOVE_RIGHT,
    OVERLAY_KEY_MS,
};

/// QuickTab rows. The runtime supplies the matched command indices from the
/// host's advertised list. None for the whole group means commands unavailable.
#[derive(Debug, Default, Clone, Copy)]
pub struct ServerCommands {
    pub restart: Option<u8>,
    pub reset_display: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuickAction {
    Mouse,
    MouseSpeed,
    Keyboard,
    MoveLeft,
    MoveRight,
    ToggleTouch,
    HostShortcuts,
    RestartServer(u8),
    ResetDisplay(u8),
    ServerCommands,
    Volume,
}

pub fn quick_actions(commands: Option<ServerCommands>) -> Vec<QuickAction> {
    use QuickAction::*;
    let mut rows = vec![
        Mouse,
        MouseSpeed,
        Keyboard,
        MoveLeft,
        MoveRight,
        ToggleTouch,
        HostShortcuts,
    ];
    if let Some(commands) = commands {
        rows.extend(commands.restart.map(RestartServer));
        rows.extend(commands.reset_display.map(ResetDisplay));
        rows.push(ServerCommands);
    }
    rows.push(Volume);
    rows
}

impl QuickAction {
    pub fn shortcut(self) -> Option<Shortcut> {
        match self {
            Self::MoveLeft => Some(MOVE_LEFT),
            Self::MoveRight => Some(MOVE_RIGHT),
            _ => None,
        }
    }
}

pub fn volume_percent(progress: f32, amplified: bool) -> u16 {
    (progress.clamp(0.0, 1.0) * if amplified { 500.0 } else { 100.0 }) as u16
}

#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
pub enum PointerMode {
    MultiTouch,
    Absolute,
    AbsoluteSwapped,
    #[default]
    TrackpadNatural,
    TrackpadGaming,
    Disabled,
}

impl PointerMode {
    /// Drop held input before applying this change. Enabled always resumes in MultiTouch.
    pub fn toggle(self) -> Self {
        if self == Self::Disabled {
            Self::MultiTouch
        } else {
            Self::Disabled
        }
    }

    pub fn mouse_assist(self, touches: usize, keyboard_open: bool) -> bool {
        !keyboard_open
            && touches == 1
            && matches!(self, Self::TrackpadNatural | Self::TrackpadGaming)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayAction {
    Dismiss,
    HideKeyboard,
    ShowKeyboard,
    ToggleHints,
    Key(u16),
}

pub fn overlay_action(button: Button, keyboard_open: bool) -> Option<OverlayAction> {
    use OverlayAction::*;
    Some(match (button, keyboard_open) {
        (Button::B, true) => HideKeyboard,
        (Button::B, false) => Dismiss,
        (Button::X, false) => ShowKeyboard,
        (Button::Back, false) => ToggleHints,
        (Button::Lb, true) => Key(0x25),
        (Button::Rb, true) => Key(0x27),
        (Button::Y, true) => Key(0x20),
        (Button::X, true) => Key(0x08),
        _ => return None,
    })
}

impl Keyboard {
    pub fn overlay_key(
        &mut self,
        code: u16,
        now_ms: u64,
        send: impl FnMut(Event) -> bool,
    ) -> Result<(), ShortcutError> {
        self.timed(&[code], now_ms.saturating_add(OVERLAY_KEY_MS), send)
    }
}

/// Raw unified buttons drive menus independently of host remapping.
/// An empty binding disables a chord. Zero seconds fires on the second sample.
#[derive(Clone, Copy, Debug, Default)]
pub struct Chord {
    pub buttons: Buttons,
    pub hold_seconds: u32,
}

#[derive(Default)]
struct Hold {
    since: Option<u64>,
    fired: bool,
}

impl Hold {
    fn sample(&mut self, down: bool, seconds: u32, now_ms: u64) -> bool {
        if !down {
            *self = Self::default();
        } else if let Some(since) = self.since {
            if !self.fired && now_ms.saturating_sub(since) >= u64::from(seconds) * 1000 {
                self.fired = true;
                return true;
            }
        } else {
            self.since = Some(now_ms);
        }
        false
    }
}

#[derive(Default)]
pub struct MenuChords {
    overlay: Hold,
    mouse: Hold,
    escape: Hold,
    system_down: bool,
}

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenMenus {
    pub overlay: bool,
    pub mouse: bool,
}

impl MenuChords {
    pub fn default_overlay() -> Chord {
        Chord {
            buttons: [Button::Back, Button::Start].into(),
            hold_seconds: 0,
        }
    }

    /// Call only while focused. Pass the configured Home/Capture override as
    /// system_down. Guide overrides instead enter the normal pad as Button::Guide.
    pub fn update(
        &mut self,
        raw: Buttons,
        overlay: Chord,
        mouse: Chord,
        system_down: bool,
        now_ms: u64,
    ) -> OpenMenus {
        let system_edge = system_down && !self.system_down;
        self.system_down = system_down;
        OpenMenus {
            overlay: self.overlay.sample(
                raw.matches(overlay.buttons),
                overlay.hold_seconds,
                now_ms,
            ) || system_edge,
            mouse: self
                .mouse
                .sample(raw.matches(mouse.buttons), mouse.hold_seconds, now_ms),
        }
    }

    /// Call for Escape down, repeat and up events. True opens the in-game menu.
    pub fn escape(&mut self, down: bool, now_ms: u64) -> bool {
        self.escape.sample(down, 2, now_ms)
    }
}
