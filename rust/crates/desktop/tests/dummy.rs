#![cfg(feature = "native")]

use std::process::Command;

// Run on a fresh process's main thread. No environment changes or SDL lifetime
// can leak to other test threads.
#[test]
fn real_codecs_and_renderer_on_isolated_dummy_drivers() {
    let status = Command::new(env!("CARGO_BIN_EXE_artemis-desktop"))
        .arg("--self-test")
        .env("SDL_AUDIO_DRIVER", "dummy")
        .env("SDL_VIDEO_DRIVER", "dummy")
        .env("SDL_RENDER_DRIVER", "software")
        .status()
        .unwrap();
    assert!(status.success(), "Desktop self-test failed with {status}");
}
