//! Artemis application logic shared by the desktop client and Switch front end.
pub mod about;
pub mod address;
#[cfg(any(test, target_os = "horizon"))]
mod app_lifecycle;
pub mod art;
mod benchmarks;
#[cfg(any(
    test,
    all(
        target_os = "horizon",
        feature = "switch-media",
        feature = "switch-private-tests"
    )
))]
mod combinations;
#[cfg(feature = "native-stream")]
pub mod connection;
pub mod console;
pub mod control;
pub mod controls;
pub mod credentials;
#[cfg(any(test, target_os = "horizon", feature = "stream-hud"))]
pub mod debug_view;
pub mod desktop;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
mod display_recovery;
#[cfg(all(target_os = "horizon", target_arch = "aarch64"))]
#[path = "../../../switch/entropy.rs"]
mod entropy;
#[cfg(any(test, target_os = "horizon", feature = "stream-hud"))]
mod hitches;
pub mod hosts;
#[cfg(any(test, feature = "stream-hud"))]
pub mod hud;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
mod image_rotation;
pub mod launch;
pub mod launch_links;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
mod layer;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
mod lifecycle;
pub mod live_settings;
pub mod localized;
pub mod logging;
#[cfg(all(target_os = "horizon", feature = "switch-media"))]
mod media;
pub mod mesh;
#[cfg(any(test, target_os = "horizon"))]
mod nav_repeat;
pub mod pair;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
mod phase;
pub mod playing_input;
pub mod preferences;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
mod presentation_delay;
#[cfg(all(target_os = "horizon", feature = "switch-media"))]
mod raw_mouse;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
mod receive_timing;
pub mod session;
mod slider;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
mod stream_probe;
#[cfg(target_os = "horizon")]
mod switch;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
mod switch_system;
#[cfg(feature = "switch-usb-probe")]
mod usb;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
mod virtual_controls;

#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
mod nbx;
