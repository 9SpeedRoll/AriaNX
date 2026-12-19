//! Artemis application logic shared by the desktop client and Switch front end.
pub mod address;
pub mod control;
#[cfg(not(target_os = "horizon"))]
pub mod desktop;
pub mod session;
#[cfg(target_os = "horizon")]
mod switch;
