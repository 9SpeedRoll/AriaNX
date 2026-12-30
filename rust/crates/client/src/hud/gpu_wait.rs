//! Shared by the HUD and the display delay watchdog. Ports (Windows, Linux)
//! should supply the active display refresh in hundredths of Hz via the
//! profile, even when the stream runs at a different frame rate.

pub(crate) fn period_us(refresh_x100: i32) -> u64 {
    let hz100 = refresh_x100.max(1) as u64;
    (100_000_000 + hz100 / 2) / hz100
}

pub(crate) fn elevated_us(period: u64) -> u64 {
    period / 2
}

pub(crate) fn high_us(period: u64) -> u64 {
    period * 3 / 2
}
