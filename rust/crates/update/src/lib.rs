//! Switch update policy and staging. Run blocking operations on a worker.
//! The frontend owns HTTP, confirmations, RomFS unmount/remount and relaunch.
//! Before an update, inspect_recovery checks the persistent .nro.update.lock
//! and classifies abandoned downloads and surviving backups. Ask before invoking
//! recover. If both the application and previous.nro exist, preserve both for
//! manual inspection. A filesystem without advisory locking cannot stage updates.
#![forbid(unsafe_code)]

mod catalog;
mod nro;
mod recovery;
mod staging;
mod token;
mod version;

pub use catalog::*;
pub use nro::verify_nro;
pub use recovery::{inspect_recovery, recover, Recovery};
pub use staging::*;
pub use token::*;
pub use version::*;
