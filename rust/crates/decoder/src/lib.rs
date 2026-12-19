//! Stream decoder policy, software NV12 upload and CPU presentation.
//! Enable the ffmpeg feature for the native decoder. See README.md for linking.
#![deny(unsafe_op_in_unsafe_fn)]
#![no_std]

extern crate alloc;

mod frame;
mod policy;
pub use frame::*;
pub use policy::*;

#[cfg(feature = "ffmpeg")]
pub mod ffmpeg;
