use super::*;
use artemis_stream::Input;
use pad::{Event, Keyboard, Mouse, MouseSettings, OverlayAction, Pad, ShortcutError};

impl Live {
    pub fn mouse_settings(&self) -> MouseSettings {
        let p = &self.profile;
        MouseSettings {
            swap_buttons: p.swap_mouse_keys,
            swap_sticks: p.swap_mouse_sticks,
            invert_scroll: p.swap_mouse_scroll,
            speed_percent: p.mouse_speed_multiplier.clamp(0, 100) as u8,
            wheel_percent: p.mouse_wheel_percent.clamp(1, 100) as u8,
        }
    }
}

impl Overlay {
    pub(crate) fn input_button(&mut self, button: Button) -> Vec<Effect> {
        if self.page == Page::Mouse {
            // Desktop keys, as on the ROG Ally. Plus leaves mouse mode.
            let code = match button {
                Button::A => 0x0d,
                Button::B => 0x1b,
                Button::Left => 0x25,
                Button::Up => 0x26,
                Button::Right => 0x27,
                Button::Down => 0x28,
                Button::Start => return self.back(),
                Button::X => return self.enter(Page::Keyboard),
                Button::Back => {
                    self.live.hints ^= true;
                    return vec![];
                }
                _ => return vec![],
            };
            return vec![Effect::Key(code)];
        }
        match pad::overlay_action(button, self.page == Page::Keyboard) {
            Some(OverlayAction::ShowKeyboard) => self.enter(Page::Keyboard),
            Some(OverlayAction::HideKeyboard | OverlayAction::Dismiss) => self.back(),
            Some(OverlayAction::ToggleHints) => {
                self.live.hints ^= true;
                vec![]
            }
            Some(OverlayAction::Key(code)) => vec![Effect::Key(code)],
            None => vec![],
        }
    }

    /// Call per frame with the raw pad. Keyboard focus suppresses mouse input.
    pub fn mouse_frame(
        &self,
        mouse: &mut Mouse,
        raw: Pad,
        now_ms: u64,
        send: impl FnMut(Input) -> bool,
    ) -> bool {
        self.page != Page::Mouse
            || mouse.overlay(raw, self.live.mouse_settings(), now_ms, stream_sink(send))
    }

    pub fn screen_keys(
        &self,
        keyboard: &mut Keyboard,
        keys: &[u16],
        send: impl FnMut(Input) -> bool,
    ) -> bool {
        self.page == Page::Keyboard && keyboard.screen(keys, stream_sink(send))
    }
}

impl Effect {
    /// Dispatch a keyboard effect with the session's keyboard. Keep calling
    /// keyboard.poll(now_ms, stream_sink(send)) even when the overlay closes.
    pub fn send_keys(
        self,
        keyboard: &mut Keyboard,
        now_ms: u64,
        send: impl FnMut(Input) -> bool,
    ) -> Option<Result<(), ShortcutError>> {
        match self {
            Effect::Shortcut(s) => Some(keyboard.shortcut(s.keys, now_ms, stream_sink(send))),
            Effect::Key(code) => Some(keyboard.overlay_key(code, now_ms, stream_sink(send))),
            _ => None,
        }
    }
}

/// Adapts only keyboard and overlay mouse events. Other input requires the
/// normal session event router (particularly for controller and local rumble).
pub fn stream_sink(mut send: impl FnMut(Input) -> bool) -> impl FnMut(Event) -> bool {
    move |event| {
        send(match event {
            Event::Key {
                code,
                pressed,
                modifiers,
            } => Input::Key {
                code,
                pressed,
                modifiers,
            },
            Event::MouseMove(x, y) => Input::MouseMove(x, y),
            Event::MouseButton { button, pressed } => Input::MouseButton {
                button: button as u8,
                pressed,
            },
            Event::Scroll(delta) => Input::Scroll(i16::from(delta) * 120),
            _ => return false,
        })
    }
}
