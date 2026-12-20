//! TouchControlProfile.cpp normalized layout and virtual gamepad composition.
use crate::Gamepad;
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binding {
    A,
    B,
    X,
    Y,
    Dpad,
    Start,
    Back,
    Guide,
    Lb,
    Rb,
    Lt,
    Rt,
    LeftStick,
    RightStick,
    L3,
    R3,
}

use Binding::*;

const DEFAULTS: [(Binding, &str, &str, [f32; 4]); 16] = [
    (Dpad, "dpad", "D", [0.04, 0.58, 0.19, 0.34]),
    (LeftStick, "left-stick", "LS", [0.25, 0.68, 0.15, 0.27]),
    (RightStick, "right-stick", "RS", [0.62, 0.68, 0.15, 0.27]),
    (A, "a", "A", [0.88, 0.67, 0.075, 0.13]),
    (B, "b", "B", [0.80, 0.78, 0.075, 0.13]),
    (X, "x", "X", [0.80, 0.56, 0.075, 0.13]),
    (Y, "y", "Y", [0.72, 0.67, 0.075, 0.13]),
    (Lb, "lb", "LB", [0.04, 0.05, 0.12, 0.09]),
    (Rb, "rb", "RB", [0.84, 0.05, 0.12, 0.09]),
    (Lt, "lt", "LT", [0.18, 0.05, 0.12, 0.09]),
    (Rt, "rt", "RT", [0.70, 0.05, 0.12, 0.09]),
    (Back, "back", "Back", [0.40, 0.08, 0.07, 0.07]),
    (Guide, "guide", "Guide", [0.465, 0.05, 0.07, 0.07]),
    (Start, "start", "Start", [0.53, 0.08, 0.07, 0.07]),
    (L3, "l3", "L3", [0.29, 0.58, 0.07, 0.09]),
    (R3, "r3", "R3", [0.66, 0.58, 0.07, 0.09]),
];

impl Binding {
    pub fn from_name(name: &str) -> Option<Self> {
        DEFAULTS.iter().find(|row| row.1 == name).map(|row| row.0)
    }
    pub fn name(self) -> &'static str {
        DEFAULTS.iter().find(|row| row.0 == self).unwrap().1
    }
}

#[derive(Clone, Debug)]
pub struct TouchControl {
    pub id: String,
    pub label: String,
    pub binding: Binding,
    /// x, y, width, height
    pub rect: [f32; 4],
    pub opacity: f32,
    pub z: i32,
}

#[derive(Debug)]
pub struct TouchProfile {
    pub version: u32,
    pub id: String,
    pub name: String,
    pub landscape: Vec<TouchControl>,
    pub portrait: Vec<TouchControl>,
}

impl Default for TouchProfile {
    fn default() -> Self {
        let landscape: Vec<_> = DEFAULTS
            .into_iter()
            .enumerate()
            .map(|(z, (binding, id, label, rect))| TouchControl {
                id: id.into(),
                label: label.into(),
                binding,
                rect,
                opacity: 0.65,
                z: z as i32,
            })
            .collect();
        let mut portrait = landscape.clone();
        for c in &mut portrait {
            let [x, y, w, h] = c.rect;
            c.rect = [y, 1.0 - x - w, h, w];
        }
        Self {
            version: 1,
            id: "artemis-default".into(),
            name: "AriaNX-Rust Default".into(),
            landscape,
            portrait,
        }
    }
}

impl TouchProfile {
    pub fn validate(&mut self) -> Result<(), &'static str> {
        if self.version != 1
            || self.id.is_empty()
            || self.id.len() > 64
            || self.name.is_empty()
            || self.name.len() > 96
        {
            return Err("Invalid touch profile");
        }
        for layout in [&mut self.landscape, &mut self.portrait] {
            if layout.len() > 64 {
                return Err("Too many controls");
            }
            let mut ids = HashSet::new();
            for c in layout {
                if c.id.is_empty() || c.id.len() > 64 || c.label.len() > 24 || !ids.insert(&c.id) {
                    return Err("Invalid or duplicate control ID or label");
                }
                let [x, y, w, h] = c.rect;
                if !c.rect.iter().all(|v| v.is_finite())
                    || !(0.035..=0.5).contains(&w)
                    || !(0.035..=0.5).contains(&h)
                    || x < 0.0
                    || y < 0.0
                    || x + w > 1.0
                    || y + h > 1.0
                {
                    return Err("Control outside normalized layout");
                }
                c.opacity = if c.opacity.is_nan() {
                    0.65
                } else {
                    c.opacity.clamp(0.15, 1.0)
                };
                c.z = c.z.clamp(-1000, 1000);
            }
        }
        Ok(())
    }

    pub fn hit(&self, portrait: bool, [x, y]: [f32; 2]) -> Option<&TouchControl> {
        let layout = if portrait {
            &self.portrait
        } else {
            &self.landscape
        };
        layout
            .iter()
            .filter(|c| {
                let [l, t, w, h] = c.rect;
                (l..=l + w).contains(&x) && (t..=t + h).contains(&y)
            })
            .max_by_key(|c| c.z)
    }
}

impl Gamepad {
    /// A centered but touched virtual stick still overrides the physical axis.
    pub fn merge_virtual(mut self, touch: Gamepad, sticks_touched: [bool; 2]) -> Self {
        self.flags |= touch.flags;
        for i in 0..2 {
            self.triggers[i] = self.triggers[i].max(touch.triggers[i]);
        }
        if sticks_touched[0] {
            self.left = touch.left;
        }
        if sticks_touched[1] {
            self.right = touch.right;
        }
        self
    }
}
