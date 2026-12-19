//! Artemis application logic shared by the desktop client and Switch front end.
pub mod address;
#[cfg(feature = "native-stream")]
pub mod connection;
#[cfg(any(test, target_os = "horizon"))]
mod console;
pub mod control;
pub mod credentials;
pub mod desktop;
#[cfg(all(target_os = "horizon", target_arch = "aarch64"))]
#[path = "../../../switch/entropy.rs"]
mod entropy;
pub mod hosts;
pub mod launch;
#[cfg(all(target_os = "horizon", feature = "switch-media"))]
mod media;
pub mod pair;
pub mod session;
#[cfg(target_os = "horizon")]
mod switch;
