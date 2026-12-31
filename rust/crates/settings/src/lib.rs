//! Artemis Switch settings and stream profiles. Edits are in memory until save.
#![forbid(unsafe_code)]
mod apollo;
pub use apollo::{ApolloDisplay, ApolloLaunch};
mod profile;
pub use profile::*;
mod storage;
mod store;
pub use store::*;
mod switch;
pub use switch::*;
mod virtual_controls;
pub use virtual_controls::VirtualOptions;
mod global;
pub use global::*;
mod settings;
pub use settings::*;
mod sidecars;
pub use sidecars::*;
pub use storage::{open_saved, replace_file, MAX_SETTINGS_BYTES};
