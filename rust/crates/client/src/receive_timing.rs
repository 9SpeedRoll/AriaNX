//! Socket call and time back to the next read, measured on the video thread.
//! Both include descheduling. Neither measures time already spent in the kernel queue.
use std::fmt::Write;

/// Wall, UI, video receive, decoder worker, built-in tunnel, clock frequency.
/// Raw handles and timestamps never leave the sampler.
#[derive(Default)]
pub(crate) struct CpuSampler {
    previous: Option<[u64; 6]>,
}

impl CpuSampler {
    pub(crate) fn sample(&mut self, now: [u64; 6], line: &mut String) -> Option<String> {
        let prev = self.previous.replace(now)?;
        let wall = now[0].checked_sub(prev[0])?;
        if wall == 0 || now[5] == 0 || now[5] != prev[5] {
            return None;
        }
        let us = |ticks: u64| ticks.saturating_mul(1_000_000) / now[5];
        let _ = write!(line, " cpuWindowUs={}", us(wall));
        let mut label = String::from("CPU");
        for (i, name) in ["Main", "Receive", "Decode", "Tunnel"].iter().enumerate() {
            let (old, new) = (prev[i + 1], now[i + 1]);
            let _ = write!(line, " cpu{name}Us=");
            if new == u64::MAX || old == u64::MAX || new < old {
                line.push_str("n/a");
                continue;
            }
            let delta = new - old;
            let _ = write!(line, "{}", us(delta));
            // Kernel queries are sequential, so the boundary can differ by a few ticks.
            let pct = (delta.min(wall) as f64 * 100.0 / wall as f64).round() as u32;
            let _ = write!(label, "   {name} {pct}%");
        }
        (label.len() > 3).then_some(label)
    }
}

fn distribution(bins: &[u64]) -> String {
    let count: u64 = bins.iter().map(|v| v >> 32).sum();
    if count == 0 {
        return "n/a".into();
    }
    let sum: u64 = bins.iter().map(|v| v & 0xffff_ffff).sum();
    let mut rank = (count * 99).div_ceil(100);
    for (i, bin) in bins.iter().enumerate() {
        rank = rank.saturating_sub(bin >> 32);
        if rank == 0 {
            let mean = (sum + count / 2) / count;
            return if i == 16 {
                format!("{mean}/>524288")
            } else {
                format!("{mean}/<={}", 16 << i)
            };
        }
    }
    unreachable!()
}

pub(crate) fn summary(sample: &[u64; 37]) -> String {
    // A single stall can overflow a socket without moving the 99th percentile.
    let long = |bins: &[u64]| bins[9..].iter().map(|v| v >> 32).sum::<u64>();
    format!(
        " recvUsMeanP99={} betweenReadsUsMeanP99={} recvOver4096us={} betweenOver4096us={} recvTimeouts={} udpBytes={} rcvbufBytes={}",
        distribution(&sample[..17]),
        distribution(&sample[17..34]),
        long(&sample[..17]),
        long(&sample[17..34]),
        sample[34],
        sample[35],
        sample[36]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_uses_actual_elapsed_time_and_never_guesses_missing_threads() {
        let mut cpu = CpuSampler::default();
        let mut log = String::new();
        let hz = 19_200_000;
        assert!(cpu.sample([10, 0, 4, 2, u64::MAX, hz], &mut log).is_none());
        let text = cpu
            .sample([hz + 10, hz / 4, 3, 2, 100, hz], &mut log)
            .unwrap();
        assert_eq!(text, "CPU   Main 25%   Decode 0%");
        assert_eq!(
            log,
            " cpuWindowUs=1000000 cpuMainUs=250000 cpuReceiveUs=n/a cpuDecodeUs=0 cpuTunnelUs=n/a"
        );
        let text = cpu
            .sample([hz + 10 + hz / 2, hz / 4, 3, 2, 100 + hz / 2, hz], &mut log)
            .unwrap();
        assert!(text.ends_with("Tunnel 100%"));
        assert!(log.ends_with("cpuTunnelUs=500000"));
    }

    #[test]
    fn separates_wait_from_processing_and_handles_idle_intervals() {
        let mut sample = [0u64; 37];
        assert!(summary(&sample).contains("recvUsMeanP99=n/a betweenReadsUsMeanP99=n/a"));
        sample[0] = (99 << 32) + 990;
        sample[16] = (1 << 32) + 600010;
        sample[17 + 8] = (1 << 32) + 4000;
        sample[34..].copy_from_slice(&[2, 120000, 131072]);
        assert_eq!(summary(&sample), " recvUsMeanP99=6010/<=16 betweenReadsUsMeanP99=4000/<=4096 recvOver4096us=1 betweenOver4096us=0 recvTimeouts=2 udpBytes=120000 rcvbufBytes=131072");
        sample[0] = 0;
        assert_eq!(distribution(&sample[..17]), "600010/>524288");
    }
}
