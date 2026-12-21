//! Time-based slider repeat. A late frame gets one step, never a catch-up burst.
pub(crate) fn interval_ms(held_ms: u64) -> u64 {
    match held_ms {
        0..700 => 85,
        700..1300 => 50,
        _ => 25,
    }
}
