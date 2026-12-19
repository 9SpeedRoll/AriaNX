// getrandom 0.4's custom provider uses the Rust ABI. Only the libnx call crosses C.
extern "C" {
    fn artemis_csrng(dest: *mut u8, len: usize) -> bool;
}

/// # Safety
/// `dest` must be writable for `len` bytes. It may point to uninitialized memory.
#[unsafe(no_mangle)]
unsafe extern "Rust" fn __getrandom_v03_custom(
    dest: *mut u8,
    len: usize,
) -> Result<(), getrandom::Error> {
    // SAFETY: getrandom supplies a writable buffer. libnx writes it synchronously,
    // retains no pointer and reports failure if it cannot fill the entire slice.
    if len == 0 || unsafe { artemis_csrng(dest, len) } {
        Ok(())
    } else {
        Err(getrandom::Error::new_custom(1))
    }
}
