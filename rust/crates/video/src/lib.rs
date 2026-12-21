//! Platform-independent Artemis video policies. Use one queue and set of
//! statistics per stream. All timestamps are monotonic offsets from one epoch.
//! Frame ownership, synchronization, decoding and GPU submission belong to callers.
#![forbid(unsafe_code)]

pub mod delivery;
pub mod hdr;
pub mod pacing;
pub mod presentation;
pub mod stats;
pub mod upscaling;
