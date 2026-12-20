use artemis_input::{Battery, Pad};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MotionSample {
    /// m/s² in the client frame.
    pub acceleration: [f32; 3],
    /// Radians/s. artemis-input converts to degrees/s once.
    pub angular_velocity: [f32; 3],
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Sample {
    pub device: u32,
    pub handheld: bool,
    /// A sideways JoyLeft or JoyRight. The stick is normalized to pad.left.
    pub single_joycon: bool,
    pub pad: Pad,
    pub battery: Battery,
    pub motion: Option<MotionSample>,
}

impl Sample {
    /// Pinned Borealis switch_input.cpp applies a per-axis threshold before
    /// gameplay remapping. Keep the original axes for menus and mouse assist.
    pub(crate) fn gameplay(self, digital: bool) -> Pad {
        use artemis_input::Button::*;
        let mut pad = self.pad;
        if self.single_joycon && digital {
            let [x, y] = pad.left;
            for (value, direction) in [(x, Right), (-x, Left), (y, Down), (-y, Up)] {
                if value > 0.3 {
                    pad.buttons.insert(direction);
                }
            }
            pad.left = [0.; 2];
        }
        pad
    }
}

#[cfg(any(test, all(target_os = "horizon", target_arch = "aarch64")))]
pub(crate) mod hid {
    use super::*;
    use artemis_input::Button::*;

    /// Shared with native/pad.c. Only fixed-width scalars cross the boundary.
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct Raw {
        pub buttons: u64,
        pub sticks: [i32; 4],
        pub device: u32,
        pub level: u8,
        pub powered: u8,
        pub charging: u8,
        pub motion: u8,
        pub accel: [f32; 3],
        pub gyro: [f32; 3],
        pub single_joycon: u8,
    }

    const _: () = assert!(std::mem::size_of::<Raw>() == 64);

    #[test]
    fn npad_buttons_and_sticks_are_mapped_once() {
        let sample = Sample::from(Raw {
            buttons: 1 | 1 << 9 | 1 << 10 | 1 << 13 | 1 << 16 | 1 << 23,
            sticks: [-32768, 32767, 0, -32767],
            device: 0x100,
            level: 3,
            charging: 1,
            powered: 1,
            ..Default::default()
        });
        assert!(sample.handheld);
        assert_eq!(sample.pad.buttons, [A, Rt, Start, Up].into());
        assert_eq!(sample.battery, Battery::from_npad(3, true, true, true));
        assert!(sample.motion.is_none());
        let mapping = artemis_input::Mapping {
            switch: true,
            ..Default::default()
        };
        let pad = mapping.gamepad(sample.pad, Default::default(), false);
        assert_eq!(pad.flags, 0x2011);
        assert_eq!(pad.triggers, [0, 255]);
        assert_eq!(pad.left, [-32767, 32767]);
        assert_eq!(pad.right, [0, -32767]);
    }

    #[test]
    fn sideways_halves_share_the_same_logical_layout() {
        // Opposite physical rotations land at upper right on either half.
        for (sticks, bits) in [
            ([32767, -32767, 0, 0], [12, 13, 14, 15, 24, 25, 4, 11]),
            ([0, 0, -32767, 32767], [0, 1, 3, 2, 26, 27, 5, 10]),
        ] {
            for (bit, key) in bits.into_iter().zip([B, Y, X, A, Lb, Rb, Lsb, Start]) {
                let sample = Sample::from(Raw {
                    device: 0x101,
                    single_joycon: 1,
                    buttons: (1 << bit) | (1 << 18) | (1 << 20),
                    sticks,
                    ..Default::default()
                });
                let analog = sample.gameplay(false);
                assert_eq!(analog.left, [1., -1.]);
                assert_eq!(analog.right, [0.; 2]);
                assert_eq!(analog.buttons, [key].into());
                let digital = sample.gameplay(true);
                assert_eq!(digital.buttons, [key, Right, Up].into());
                assert_eq!(digital.left, [0.; 2]);
                assert_eq!(digital.right, [0.; 2]);
            }
        }
    }

    #[test]
    fn solo_deadzone_is_strict_and_independent_on_each_axis() {
        let mut sample = Sample {
            single_joycon: true,
            ..Default::default()
        };
        for (left, buttons) in [
            ([-0.3, 0.3], [].into()),
            ([-0.301, 0.301], [Left, Down].into()),
            ([0.3, -0.301], [Up].into()),
            ([0.301, -0.3], [Right].into()),
        ] {
            sample.pad.left = left;
            assert_eq!(sample.gameplay(true).buttons, buttons);
        }
    }

    #[test]
    fn sensor_axes_are_rotated_and_scaled_before_delivery() {
        let sample = Sample::from(Raw {
            device: 0x301,
            motion: 1,
            accel: [1., -1., 0.5],
            gyro: [-1., 0.5, 1.],
            ..Default::default()
        });
        assert!(!sample.handheld);
        let motion = sample.motion.unwrap();
        assert_eq!(motion.acceleration, [-9.80665, -4.903325, -9.80665]);
        use std::f32::consts::{PI, TAU};
        assert_eq!(motion.angular_velocity, [-TAU, TAU, -PI]);
    }

    fn layout(raw: &Raw) -> Pad {
        let [lx, ly, rx, ry] = raw.sticks.map(|v| (v as f32 / 32767.0).clamp(-1.0, 1.0));
        if raw.single_joycon != 0 {
            // The left directional cluster and right ABXY cluster become
            // the same face buttons when the two halves turn sideways.
            let buttons = [
                (12, 0, B),
                (13, 1, Y),
                (14, 3, X),
                (15, 2, A),
                (24, 26, Lb),
                (25, 27, Rb),
                (4, 5, Lsb),
                (11, 10, Start),
            ]
            .into_iter()
            .filter_map(|(l, r, key)| {
                (raw.buttons & ((1u64 << l) | (1u64 << r)) != 0).then_some(key)
            })
            .collect();
            return Pad {
                buttons,
                left: [ry - ly, rx - lx],
                ..Default::default()
            };
        }
        // Low 16 libnx bits only. Higher bits include synthetic stick
        // directions, which must not also become D-pad presses.
        let buttons = [
            A, B, X, Y, Lsb, Rsb, Lb, Rb, Lt, Rt, Start, Back, Left, Up, Right, Down,
        ]
        .into_iter()
        .enumerate()
        .filter_map(|(i, b)| (raw.buttons & (1 << i) != 0).then_some(b))
        .collect();
        Pad {
            buttons,
            left: [lx, -ly],
            right: [rx, -ry],
            triggers: [0.; 2],
        }
    }

    impl From<Raw> for Sample {
        fn from(raw: Raw) -> Self {
            let [x, y, z] = raw.accel;
            let [gx, gy, gz] = raw.gyro;
            Self {
                device: raw.device,
                handheld: raw.device & 0xff == 0,
                single_joycon: raw.single_joycon != 0,
                pad: layout(&raw),
                battery: Battery::from_npad(
                    raw.level.into(),
                    raw.powered != 0,
                    raw.charging != 0,
                    true,
                ),
                motion: (raw.motion != 0).then(|| MotionSample {
                    acceleration: [-x, -z, y].map(|v| v * 9.80665),
                    angular_velocity: [gx, gz, -gy].map(|v| v * std::f32::consts::TAU),
                }),
            }
        }
    }
}
