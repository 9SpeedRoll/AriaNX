//! Blocking SDK adapters. Supply fresh settings on each selection. A settings
//! callback returns None when its provider is no longer selected. All calls
//! except the NetBird pump run under the manager's per-provider operation lock.
//!
//! Switch builds opt into switch-wireguard and/or switch-netbird and must link
//! the fork's wg_nx and patched netbird objects. Native factories share one
//! process-wide owner. Do not also start the C++ provider managers.
mod netbird;
mod wireguard;
pub use netbird::*;
pub use wireguard::*;

#[cfg(all(
    target_os = "horizon",
    target_arch = "aarch64",
    any(feature = "switch-wireguard", feature = "switch-netbird")
))]
#[allow(unsafe_code)]
mod native;
#[cfg(all(
    target_os = "horizon",
    target_arch = "aarch64",
    feature = "switch-netbird"
))]
pub use native::native_netbird;
#[cfg(all(
    target_os = "horizon",
    target_arch = "aarch64",
    feature = "switch-wireguard"
))]
pub use native::native_wireguard;

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

/// Share one owner across all adapters using the same SDK globals/listeners.
/// A losing start never shuts down a session owned by another manager.
#[derive(Clone, Default)]
pub struct SdkOwner(Arc<AtomicBool>);

struct Permit(Arc<AtomicBool>);

impl SdkOwner {
    fn claim(&self) -> Result<Permit, String> {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| Permit(self.0.clone()))
            .map_err(|_| "Remote access SDK already in use".into())
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
