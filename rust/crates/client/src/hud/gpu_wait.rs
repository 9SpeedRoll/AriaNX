//! Shared by the HUD and the display delay watchdog. Use the output clock,
//! independent of the stream FPS. Windows/Linux ports should likewise use
//! the active monitor mode when supplying the display rate.

#[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
pub(crate) const SWITCH_NOMINAL_X100: i32 = 6000;

// The Switch VI observer accepts only pulses near a 60 Hz fixed cadence.
// Never infer the panel rate from the requested video mode (e.g. 30 fps).
#[cfg(any(test, all(target_os = "horizon", feature = "switch-display-clock")))]
pub(crate) fn switch_refresh_x100(period_ns: u64) -> i32 {
    if !(16_000_000..=17_000_000).contains(&period_ns) {
        return SWITCH_NOMINAL_X100;
    }
    let rate = ((100_000_000_000 + period_ns / 2) / period_ns) as i32;
    if (5990..=6010).contains(&rate) {
        rate
    } else {
        SWITCH_NOMINAL_X100
    }
}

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
