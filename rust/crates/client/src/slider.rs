//! One held-direction repeat timing for every menu and slider. A late frame
//! gets one step, never a catch-up burst.
pub(crate) const DELAY_MS: u64 = 350;

pub(crate) fn interval_ms(held_ms: u64) -> u64 {
    match held_ms {
        0..1500 => 100,
        _ => 60,
    }
}
