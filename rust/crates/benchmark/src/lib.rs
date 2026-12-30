//! Stream benchmarking and performance overlay policy.
//! Feed snapshots on the stream's monotonic clock. Only export timestamps
//! use UTC. The caller supplies read-only platform measurements.
#![forbid(unsafe_code)]

mod accumulator;
mod analysis;
mod cause;
mod device;
mod export;
mod performance;
mod runtime;
mod storage;

pub use accumulator::*;
pub use analysis::*;
pub use cause::*;
pub use device::*;
pub use export::*;
pub use performance::*;
pub use runtime::*;
pub use storage::*;
