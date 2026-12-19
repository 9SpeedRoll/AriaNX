//! Artemis application logic shared by the desktop client and Switch front end.
pub mod about;
pub mod address;
pub mod art;
#[cfg(feature = "native-stream")]
pub mod connection;
pub mod console;
pub mod control;
pub mod controls;
pub mod credentials;
pub mod desktop;
#[cfg(all(target_os = "horizon", target_arch = "aarch64"))]
#[path = "../../../switch/entropy.rs"]
mod entropy;
pub mod hosts;
pub mod launch;
pub mod launch_links;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
mod layer;
pub mod live_settings;
pub mod logging;
#[cfg(all(target_os = "horizon", feature = "switch-media"))]
mod media;
pub mod mesh;
pub mod pair;
pub mod playing_input;
pub mod preferences;
pub mod session;
#[cfg(target_os = "horizon")]
mod switch;
#[cfg(any(test, all(target_os = "horizon", feature = "switch-tls")))]
mod updates;
