//! Minimal hbmenu entry. The installed client alone resolves the shortcut,
//! reads pairing state and connects to the host.
use super::{checked_stem, switch_executable, RUST_NRO, SHORTCUT_ARG};
use std::ffi::{CStr, CString};
use std::io::{Read, Seek};

pub(super) fn handoff(
    source: &str,
    primary: &mut (impl Read + Seek),
    next: impl FnOnce(&CStr, &CStr) -> bool,
) -> bool {
    let Some(source) = switch_executable(source) else {
        return false;
    };
    let Some(stem) = source
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(checked_stem)
        .filter(|s| !s.ends_with(super::COPY_SUFFIX))
    else {
        return false;
    };
    if artemis_update::verify_rust_nro(primary).is_err() {
        return false;
    }
    // The selector contains only an ASCII prefix, hex, digits and hyphens.
    // No title, address or SD-provided command line reaches the loader.
    let path = CString::new(RUST_NRO).unwrap();
    let args = CString::new(format!("{RUST_NRO} {SHORTCUT_ARG}{stem}")).unwrap();
    next(&path, &args)
}

#[cfg(target_os = "horizon")]
extern "C" {
    fn envHasNextLoad() -> bool;
    fn envSetNextLoad(path: *const std::ffi::c_char, argv: *const std::ffi::c_char) -> u32;
}

#[cfg(target_os = "horizon")]
pub(super) fn template() -> Option<&'static [u8]> {
    extern "C" {
        static aria_relay_program: u8;
        static aria_relay_size: usize;
    }
    // SAFETY: the two symbols in relay.S describe one read-only embedded
    // program. The loader capability is fixed for the process lifetime.
    unsafe {
        envHasNextLoad().then(|| {
            std::slice::from_raw_parts(std::ptr::addr_of!(aria_relay_program), aria_relay_size)
        })
    }
}

/// # Safety
/// The relay entry point passes libnx's sole NUL-terminated argument.
#[cfg(target_os = "horizon")]
#[no_mangle]
unsafe extern "C" fn aria_relay(name: *const std::ffi::c_char) -> bool {
    if name.is_null() || !unsafe { envHasNextLoad() } {
        return false;
    }
    let Ok(source) = unsafe { CStr::from_ptr(name) }.to_str() else {
        return false;
    };
    let Ok(mut primary) = std::fs::File::open(RUST_NRO) else {
        return false;
    };
    handoff(source, &mut primary, |path, argv| {
        // SAFETY: libnx copies both strings synchronously before returning.
        unsafe { envSetNextLoad(path.as_ptr(), argv.as_ptr()) == 0 }
    })
}
