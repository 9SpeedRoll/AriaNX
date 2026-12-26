//! Per-frame transport clock samples. Only the Switch video receiver produces
//! these. Each benchmark owns a bounded vector, frozen by sharing it at export.
use std::sync::Arc;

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
    pub rows: Arc<Vec<[u64; COLUMNS.len()]>>,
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
    pub fn sync(&mut self, running: bool, capacity: usize) {
        if running && self.id == 0 {
            *self = Self::default();
            #[cfg(all(target_os = "horizon", feature = "switch-media"))]
            {
                let rows = Arc::get_mut(&mut self.rows).unwrap();
                if rows.try_reserve_exact(capacity).is_err() {
                    return;
                }
                // SAFETY: single stream owner, no pointers retained by the producer.
                self.id = unsafe { receiver::ariaNetworkStartV2(COLUMNS.len() as u32) };
            }
            #[cfg(not(all(target_os = "horizon", feature = "switch-media")))]
            {
                let _ = capacity;
                self.id = 1;
            }
        } else if !running && self.id != 0 {
            self.drain(true);
        }
    }

    pub fn drain(&mut self, stop: bool) {
        if self.id == 0 {
            return;
        }
        #[cfg(all(target_os = "horizon", feature = "switch-media"))]
        {
            let rows = Arc::get_mut(&mut self.rows).unwrap();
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
