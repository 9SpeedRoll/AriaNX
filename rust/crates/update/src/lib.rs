//! Switch update policy and staging. Run blocking operations on a worker.
//! The frontend owns HTTP, confirmations, RomFS unmount/remount and relaunch.
#![forbid(unsafe_code)]

mod catalog;
mod staging;
mod token;
mod version;

pub use catalog::*;
pub use staging::*;
pub use token::*;
pub use version::*;
