//! Windows D3D11 video presentation. See README.md for device and thread ownership.
#![cfg(windows)]
#![deny(unsafe_op_in_unsafe_fn)]

mod renderer;
mod sources;

pub use artemis_video::presentation::{DisplayTransform, Rotation, ScaleMode, Size};
pub use renderer::*;
pub use sources::Image;
pub use windows;
