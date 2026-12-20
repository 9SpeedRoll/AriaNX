use artemis_input::{Binding, Button, Gamepad, TouchControl};
use artemis_stream::Controller;

#[derive(Clone, Copy)]
pub(crate) struct Capture {
    binding: Binding,
    rect: [f32; 4],
}

impl From<&TouchControl> for Capture {
    fn from(control: &TouchControl) -> Self {
        Self {
            binding: control.binding,
            rect: control.rect,
        }
    }
}

#[derive(Default)]
pub(crate) struct Virtual {
    state: Gamepad,
    sticks: [bool; 2],
}

impl Virtual {
    pub fn guide(&mut self) {
        self.state.flags |= Button::Guide as u16;
    }

    pub fn apply(&mut self, control: Capture, [x, y]: [f32; 2]) {
        use Binding::*;
        let [l, t, w, h] = control.rect;
        let dx = ((x - l) / w * 2. - 1.).clamp(-1., 1.);
        let dy = (1. - (y - t) / h * 2.).clamp(-1., 1.);
        let s = &mut self.state;
        let mut flag = |button: Button| s.flags |= button as u16;
        match control.binding {
            A => flag(Button::A),
            B => flag(Button::B),
            X => flag(Button::X),
            Y => flag(Button::Y),
            Lb => flag(Button::Lb),
            Rb => flag(Button::Rb),
            Start => flag(Button::Start),
            Back => flag(Button::Back),
            Guide => flag(Button::Guide),
            L3 => flag(Button::Lsb),
            R3 => flag(Button::Rsb),
            Lt => s.triggers[0] = 255,
            Rt => s.triggers[1] = 255,
            Dpad => {
                if dx.abs() >= 0.33 {
                    flag(if dx < 0. { Button::Left } else { Button::Right });
                }
                if dy.abs() >= 0.33 {
                    flag(if dy < 0. { Button::Down } else { Button::Up });
                }
            }
            LeftStick | RightStick => {
                let left = control.binding == LeftStick;
                self.sticks[usize::from(!left)] = true;
                let axes = [dx, dy].map(|v| (v * 32767.).round() as i16);
                if left {
                    s.left = axes;
                } else {
                    s.right = axes;
                }
            }
        }
    }

    pub fn merge(&self, base: Controller) -> Controller {
        let state = Gamepad {
            flags: base.buttons as u16,
            triggers: base.triggers,
            left: base.left,
            right: base.right,
        }
        .merge_virtual(self.state, self.sticks);
        Controller {
            buttons: state.flags.into(),
            triggers: state.triggers,
            left: state.left,
            right: state.right,
            ..base
        }
    }
}
