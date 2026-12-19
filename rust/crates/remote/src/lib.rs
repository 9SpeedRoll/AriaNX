//! Transport-independent remote access policy and lifecycle for Artemis.
//! Providers are supplied by the embedding application. No provider starts by default.
#![deny(unsafe_code)]

pub mod adapters;
pub mod config;
mod discovery;
mod manager;
mod peer;
pub mod ports;
mod selection;

pub use discovery::*;
pub use manager::*;
pub use peer::*;
pub use selection::*;
