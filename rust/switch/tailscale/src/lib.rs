//! Artemis integration of the pinned tailscale-nx Rust engine.
pub use tsnx_core::engine::Engine;
#[cfg(feature = "live")]
mod login;
#[cfg(feature = "live")]
pub use login::{
    change_protection, forget_login, saved_protection, Launch, LoginHandle, LoginStatus, Protection,
};
#[cfg(feature = "live")]
mod runtime;
#[cfg(feature = "live")]
pub use runtime::{probe, Config, Control, Monitor, Report, RustProvider, Transport};
#[cfg(all(feature = "probe", feature = "live", target_os = "horizon"))]
#[no_mangle]
pub extern "C" fn artemis_main(_: i32, _: *const *const std::ffi::c_char) -> i32 {
    i32::from(!probe())
}
#[cfg(all(feature = "probe", target_os = "horizon"))]
#[path = "../../entropy.rs"]
mod entropy;
#[cfg(feature = "live")]
mod lane;
#[cfg(feature = "live")]
mod relay;
#[cfg(feature = "live")]
pub use relay::take_tcp_trace;
#[cfg(feature = "live")]
mod udp;
#[cfg(feature = "live")]
pub use udp::UdpReport;
#[cfg(feature = "live")]
mod transport;
#[cfg(all(feature = "live", target_os = "horizon"))]
use artemis_tailscale::{Key, Result};
#[cfg(all(feature = "live", target_os = "horizon"))]
#[path = "../../../crates/tailscale/src/state.rs"]
pub mod state;
#[cfg(all(feature = "live", not(target_os = "horizon")))]
use artemis_tailscale::state;
