//! Exercise the real gameplay route, including the native client's wire format.
//! The only simulated device is the libnx sample source.
use super::Protocol;
use artemis_client::{
    connection::Connection,
    control::Connected,
    controls::{Outcome, StreamMenu},
    desktop::Desktop,
    playing_input::PlayingInput,
};
use artemis_input::{Motors, MAX_CONTROLLERS};
use artemis_pad::{Backend, Finger, Pads, Peripherals, Sample};
use artemis_settings::{PointerMode, ProfileStore, Settings};
use artemis_video::presentation::Size;
use std::{
    cell::Cell,
    ffi::c_void,
    fs,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

#[derive(Default)]
struct Screen {
    contacts: Cell<Peripherals>,
    handheld: bool,
}

impl Backend for &Screen {
    fn sample(&mut self, out: &mut [Sample; MAX_CONTROLLERS]) -> usize {
        out[0] = Sample {
            device: 1,
            handheld: self.handheld,
            ..Default::default()
        };
        usize::from(self.handheld)
    }
    fn peripherals(&mut self) -> Peripherals {
        self.contacts.get()
    }
    fn rumble(&mut self, _: u32, _: Motors) -> bool {
        true
    }
    fn suspend(&mut self) -> bool {
        true
    }
}

pub fn play(
    owner: &Connection,
    host: &Connected<Desktop>,
    protocol: Protocol,
    mut before_frame: impl FnMut(Instant),
) {
    let home = std::env::temp_dir().join(format!("aria-trackpad-{}", std::process::id()));
    fs::create_dir(&home).unwrap();
    Settings::default().save(&home).unwrap();
    let settings = Settings::load(&home).unwrap();
    let store = ProfileStore::load(&home).unwrap();
    fs::remove_dir_all(home).unwrap();
    assert!(store.selected_for_host("127.0.0.1").is_none());
    let profile = settings.effective_profile(&store, "127.0.0.1");
    assert_eq!(profile.pointer_mode, PointerMode::NaturalTrackpad);
    let mut menu = StreamMenu::new(&settings, &profile, host);
    // Cover stick/trigger assist with a neutral handheld pad on launch,
    // then standalone touchscreen input without a controller on resume.
    let screen = Screen {
        handheld: protocol == Protocol::EncryptedControl,
        ..Default::default()
    };
    let mut input = PlayingInput::new(Pads::new(&screen), &settings, &profile);
    let size = Size::new(1280, 720);
    // A cursor slide, then two stationary 30 ms taps 100 ms apart. Reuse
    // the same libnx finger ID and keep forwarding idle frames after lift.
    let start = Instant::now();
    for now in (0..=300).step_by(10) {
        before_frame(start + Duration::from_millis(now));
        let point = match now {
            10 => Some((320, 360)),
            20 => Some((440, 300)),
            60..90 | 160..190 => Some((600, 400)),
            _ => None,
        };
        let mut raw = Peripherals::default();
        if let Some((x, y)) = point {
            raw.touch_count = 1;
            raw.touches[0] = Finger { id: 7, x, y };
        }
        screen.contacts.set(raw);
        let capture = input.sample(now);
        assert_eq!(
            menu.frame(&mut input, capture, owner, now, size, size),
            Outcome::Continue
        );
        assert!(menu.gameplay_focus());
    }
}

// Use the linked host-compatible API from common-c's PlatformCrypto.h.
// The local HTTPS responder accepts the test client's own per-session key.
unsafe extern "C" {
    fn PltCreateCryptoContext() -> *mut c_void;
    fn PltDestroyCryptoContext(ctx: *mut c_void);
    fn PltDecryptMessage(
        ctx: *mut c_void,
        algorithm: i32,
        flags: i32,
        key: *mut u8,
        key_len: i32,
        iv: *mut u8,
        iv_len: i32,
        tag: *mut u8,
        tag_len: i32,
        input: *mut u8,
        input_len: i32,
        output: *mut u8,
        output_len: *mut i32,
    ) -> bool;
}

pub struct InputKey(Zeroizing<[u8; 16]>);

impl InputKey {
    pub fn parse(text: &str) -> Self {
        assert!(text.len() == 32 && text.bytes().all(|b| b.is_ascii_hexdigit()));
        let mut key = Zeroizing::new([0; 16]);
        for (i, byte) in key.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).unwrap();
        }
        Self(key)
    }

    pub fn verify(&mut self, protocol: Protocol, packets: &mut [Vec<u8>]) {
        // Native startup nudges the pointer by (+1,+1), then (-1,-1).
        // Require the user movement and two complete click pairs in order.
        assert_eq!(
            packets
                .iter()
                .filter(|p| matches!(p.len(), 31 | 37))
                .count(),
            4
        );
        let [.., movement, down1, up1, down2, up2] = packets else {
            panic!("missing mouse packets")
        };
        // Gen5+ NV_INPUT_HEADER uses network size, little-endian magic.
        // Delta (120,-60) scaled by the default 0.993, truncated to i16.
        self.check(
            protocol,
            movement,
            &[0, 0, 0, 8, 7, 0, 0, 0, 0, 119, 0xff, 197],
        );
        for (down, up) in [(down1, up1), (down2, up2)] {
            self.check(protocol, down, &[0, 0, 0, 5, 8, 0, 0, 0, 1]);
            self.check(protocol, up, &[0, 0, 0, 5, 9, 0, 0, 0, 1]);
        }
    }

    fn check(&mut self, protocol: Protocol, packet: &mut [u8], expected: &[u8]) {
        let mut iv = [0u8; 16];
        let header = match protocol {
            Protocol::EncryptedControl => {
                assert_eq!(packet.len(), 28 + expected.len());
                // Legacy Gen7.1.431 control format negotiated by this fixture.
                iv[0] = packet[4];
                8
            }
            Protocol::SeparateInput => {
                // Zero rikeyid and no preceding large input reports in this fixture.
                assert_eq!(packet.len(), 22 + expected.len());
                6
            }
        };
        let data = &mut packet[header..];
        let mut decoded = [0u8; 16];
        let mut length = decoded.len() as i32;
        let size = data.len() - 16;
        assert!(size <= decoded.len());
        // SAFETY: our owned payload is a contiguous 16-byte tag and body.
        // The backend may reorder those bytes. All buffers remain live until
        // return, and the context is destroyed before checking the result.
        const ALGORITHM_AES_GCM: i32 = 2; // PlatformCrypto.h
        let authenticated = unsafe {
            let ctx = PltCreateCryptoContext();
            assert!(!ctx.is_null());
            let data = data.as_mut_ptr();
            let ok = PltDecryptMessage(
                ctx,
                ALGORITHM_AES_GCM,
                0,
                self.0.as_mut_ptr(),
                16,
                iv.as_mut_ptr(),
                16,
                data,
                16,
                data.add(16),
                size as i32,
                decoded.as_mut_ptr(),
                &mut length,
            );
            PltDestroyCryptoContext(ctx);
            ok
        };
        assert!(authenticated, "loopback mouse packet authentication failed");
        assert_eq!(length as usize, size);
        let mut body = &decoded[..size];
        if protocol == Protocol::EncryptedControl {
            assert_eq!(body[..4], [6, 2, expected.len() as u8, 0]);
            body = &body[4..];
        }
        assert_eq!(body, expected);
    }
}
