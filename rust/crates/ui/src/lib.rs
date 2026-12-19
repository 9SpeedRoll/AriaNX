//! Switch settings tabs and the host stream profile editor.
//!
//! A renderer can cache the screen until an edit or platform status change.
//! Apply edits by field, never by row position. Visibility and permissions
//! are rechecked against the current model. Persistence belongs to the caller.
#![forbid(unsafe_code)]
mod controls;
mod global;
mod mesh;
mod profile;
mod stream;
pub use controls::*;
pub use global::*;
pub use mesh::*;
pub use profile::*;
pub use stream::{bitrate_from_progress, bitrate_progress};
