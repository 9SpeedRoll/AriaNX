//! Per-frame transport clock samples. Only the Switch video receiver produces
//! these. Each benchmark owns a bounded vector, frozen with the other traces.

pub(super) const COLUMNS: [&str; 16] = [
    "frame",
    "rtp_timestamp",
    "host_latency_us",
    "first_packet_us",
    "last_packet_us",
    "assembled_us",
    "data_packets",
    "repaired_packets",
    "fec_recovery_us",
    "rx_call_us_at_first",
    "rx_call_us_at_last",
    "rx_calls",
    "rx_timeouts",
    "rx_peak_us",
    "packet_size",
    "rx_inbox",
];

#[derive(Default)]
pub(super) struct Capture {
    id: u32,
    pub available: bool,
    pub rows: Vec<[u64; COLUMNS.len()]>,
    pub dropped: u32,
}

#[cfg(all(target_os = "horizon", feature = "switch-media"))]
mod receiver {
    unsafe extern "C" {
        pub fn ariaNetworkStartV2(fields: u32) -> u32;
        pub fn ariaNetworkDrain(
            id: u32,
            out: *mut u64,
            capacity: u32,
            lost: *mut u32,
            stop: u32,
        ) -> u32;
    }
}

impl Capture {
    pub fn start(capacity: usize) -> Self {
        let mut capture = Self::default();
        if capture.rows.try_reserve_exact(capacity).is_err() {
            return capture;
        }
        #[cfg(all(target_os = "horizon", feature = "switch-media"))]
        {
            // SAFETY: single stream owner, no pointers retained by the producer.
            capture.id = unsafe { receiver::ariaNetworkStartV2(COLUMNS.len() as u32) };
        }
        #[cfg(all(test, not(target_os = "horizon")))]
        {
            capture.id = 1;
        }
        capture.available = capture.id != 0;
        capture
    }

    pub fn drain(&mut self, stop: bool) {
        if self.id == 0 {
            return;
        }
        #[cfg(all(target_os = "horizon", feature = "switch-media"))]
        {
            let rows = &mut self.rows;
            let len = rows.len();
            let spare = rows.spare_capacity_mut();
            // SAFETY: the native start checked the u64 count per row. The reader
            // writes at most spare.len() complete rows and retains no pointers.
            let n = unsafe {
                receiver::ariaNetworkDrain(
                    self.id,
                    spare.as_mut_ptr().cast(),
                    spare.len() as u32,
                    &mut self.dropped,
                    u32::from(stop),
                )
            } as usize;
            assert!(n <= spare.len());
            // SAFETY: the native call initialized exactly these n additional rows.
            unsafe { rows.set_len(len + n) };
        }
        if stop {
            self.id = 0;
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.drain(true);
    }
}
