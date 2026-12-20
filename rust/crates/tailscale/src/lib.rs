//! Offline codecs and policy, plus an opt-in adapter to Artemis's native provider.
#![deny(unsafe_code, unsafe_op_in_unsafe_fn)]

pub mod auth;
pub mod control;
#[cfg(feature = "native-provider")]
#[allow(unsafe_code)]
pub mod native;
#[cfg(not(target_os = "horizon"))]
pub mod packet;
pub mod path;
pub mod provider;
#[cfg(not(target_os = "horizon"))]
pub mod state;

pub type Key = [u8; 32];
pub type Result<T> = std::result::Result<T, &'static str>;

pub const CAPABILITY: u32 = 68;
pub const REFERENCE: &str = "37317073bae97cd17b6d1064e280b6d0cfce5c2b";
