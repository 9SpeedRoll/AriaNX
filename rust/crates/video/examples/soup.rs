//! Deterministic 60 Hz replay. Times end at selection, before display.
use artemis_video::pacing::{FrameQueue, FrameTuning, Pacing};
use std::time::Duration;
fn stats(mut v: Vec<u64>) -> (f64, f64) {
    v.sort_unstable();
    (
        v.iter().sum::<u64>() as f64 / v.len() as f64 / 1000.,
        v[(99 * v.len() - 1) / 100] as f64 / 1000.,
    )
}
fn main() {
    for stall in [0, 12_000, 50_000] {
        for soup in [false, true] {
            let mut q = FrameQueue::new(3, 60, Pacing::Adaptive).with_tuning(if soup {
                FrameTuning {
                    jitter_buffer: true,
                    spike_buffer: true,
                    gradual_release: true,
                    preallocate_frames: true,
                }
            } else {
                FrameTuning::default()
            });
            let mut delay = vec![];
            let mut intervals = vec![];
            let mut last = None;
            let mut frame = 0u64;
            let mut complete = 0;
            for tick in 0..3610 {
                let now = tick * 1_000_000 / 60 + 8000;
                while frame < 3600 {
                    let spike = if frame % 47 == 23 { stall } else { 0 };
                    let arrival = (frame * 1_000_000 / 60 + 1000 + spike).max(complete + 1);
                    if arrival + 2000 > now {
                        break;
                    }
                    complete = arrival;
                    q.observe_transport(Some((frame as i32, frame as u32 * 1500, arrival)));
                    q.push(arrival, Duration::from_micros(arrival + 2000), None);
                    frame += 1;
                }
                if let Some((arrival, _)) = q.draw(Duration::from_micros(now), None) {
                    delay.push(now - arrival);
                    if let Some(prev) = last.replace(now) {
                        intervals.push(now - prev);
                    }
                }
            }
            println!("spike {stall} us soup {soup} selected {} gaps>25ms {} interval mean/p99 ms {:.2?} delay mean/p99 ms {:.2?}",delay.len(),intervals.iter().filter(|&&v|v>25000).count(),stats(intervals),stats(delay));
        }
    }
}
