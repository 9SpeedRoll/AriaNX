//! Switch update policy and staging. Run blocking operations on a worker.
//! Enable `network` for HTTPS. The frontend supplies confirmation and RomFS
//! callbacks. Relaunch is always an independent user action.
//! Before an update, inspect_recovery checks for active transactions,
//! abandoned downloads and surviving backups. Ask before invoking
//! recover. If both the application and previous.nro exist, preserve both for
//! manual inspection. Desktop staging requires advisory locks. Switch requires
//! exclusive application ownership of the update files.
#![forbid(unsafe_code)]

mod catalog;
mod lifecycle;
#[cfg(feature = "network")]
mod network;
mod nro;
mod recovery;
mod staging;
mod token;
mod version;

pub use catalog::*;
pub use lifecycle::*;
#[cfg(feature = "network")]
pub use network::UpdateClient;
pub use nro::{nro_author, verify_nro, verify_rust_nro, APP_AUTHOR};
pub use recovery::{inspect_recovery, recover, recover_cancellable, Recovery};
pub use staging::*;
pub use token::*;
pub use version::*;
