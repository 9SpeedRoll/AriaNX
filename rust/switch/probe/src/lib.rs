#[cfg(not(all(target_os = "horizon", target_arch = "aarch64", target_env = "newlib")))]
compile_error!("Use rust/switch/archive.sh --probe to test Switch std");

#[path = "../../entropy.rs"]
mod entropy;

use std::ffi::c_char;
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::time::Duration;

// The build never executes this callback. A refused loopback connection is expected.
#[no_mangle]
pub extern "C" fn artemis_main(_argc: i32, _argv: *const *const c_char) -> i32 {
    if getrandom::fill(&mut [0u8; 32]).is_err() {
        return 1;
    }
    let address = SocketAddr::from(([127, 0, 0, 1], 47989));
    let _ = TcpStream::connect_timeout(&address, Duration::from_secs(1));
    i32::from(UdpSocket::bind("0.0.0.0:0").is_err() || std::fs::metadata("sdmc:/").is_err())
}
