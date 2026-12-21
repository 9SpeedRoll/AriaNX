//! Deterministic replay of the Switch 720p60 owner. No wall clock or device.
use super::*;
use artemis_benchmark::Distribution;

#[test]
fn sub60_delivery_replay() {
    for fps in [60., 59.94, 58., 55., 50., 30.] {
        simulate(fps, false);
    }
    simulate(58., true);
}

fn simulate(fps: f64, stalls: bool) {
    let (_tx, rx) = crate::switch_channel(3).unwrap();
    let mut owner = Owner::new(&rx);
    owner.pacing = Pacing::LowLatency;
    let mut delivery = artemis_video::delivery::Delivery::default();
    let mut frames = FrameQueue::new(3, 60, owner.pacing);
    let ms = Duration::from_millis;
    let mut ready = Vec::new();
    let mut prev = Duration::ZERO;
    let mut rng = 42u32;
    // Two seconds of warmup and 60 seconds of samples. A transport stall
    // releases a burst in order. One millisecond of decoder work per frame.
    for id in 0..(fps * 62.).ceil() as u32 {
        let sent = Duration::from_secs_f64(id as f64 / fps);
        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
        let mut received = sent + Duration::from_micros(2500 + (rng % 3001) as u64);
        if stalls && sent >= ms(2000) {
            received = received.max(ms(sent.as_secs() / 2 * 2000 + 80));
        }
        prev = prev.max(received) + ms(1);
        ready.push((id, sent, received, prev));
    }
    let mut incoming = ready.into_iter().peekable();
    let mut latency = Vec::new();
    let mut gaps = Vec::new();
    let mut queue_age = Vec::new();
    let mut last = None;
    let mut selected = Vec::new();
    // Wake at decode completion or the owner's next presentation tick.
    while incoming.peek().is_some() || frames.newest().is_some() {
        let now = incoming.peek().map_or(owner.next, |f| f.3.min(owner.next));
        while incoming.peek().is_some_and(|f| f.3 <= now) {
            let (id, sent, received, decoded) = incoming.next().unwrap();
            delivery.record(
                id,
                (sent.as_secs_f64() * 90_000.).round() as u32,
                received.as_micros() as u64,
            );
            frames.push(
                (id, sent),
                decoded,
                Some(FrameTiming {
                    network_complete: received,
                    decode_done: decoded,
                }),
            );
        }
        let regular = !owner.empty_slot;
        if !owner.draw_due(now, Platform::Switch, frames.newest().is_some()) {
            continue;
        }
        if let Some(((id, sent), timing)) = frames.draw(now, None) {
            let age = now - timing.decode_done;
            if regular {
                owner.recover_phase(now, age);
            }
            if sent >= ms(2000) {
                latency.push((now - sent).as_secs_f64() * 1000.);
                queue_age.push(age.as_secs_f64() * 1000.);
                if let Some(previous) = last {
                    let gap: Duration = now - previous;
                    gaps.push(gap.as_secs_f64() * 1000.);
                }
                selected.push((id, now.as_nanos()));
            }
            last = Some(now);
        }
    }
    let latency = Distribution::summarize(latency);
    let age = Distribution::summarize(queue_age);
    let gaps = Distribution::summarize(gaps);
    let stats = frames.stats();
    let source = delivery.stats();
    assert!((source.steady_fps.unwrap() - fps).abs() < 0.01);
    assert_eq!(source.delayed, if stalls { 30 } else { 0 });
    let recovered = stats.recoveries;
    let runs = recovered.within_2_ms + recovered.within_5_ms + recovered.later;
    assert!(recovered.quick_runs <= runs && runs <= stats.empty);
    std::println!(
        "diagnostics {fps} stalls={stalls} steady={:.3} runs={runs} quick={} delayed={}",
        source.steady_fps.unwrap(),
        recovered.quick_runs,
        source.delayed
    );
    let digest = selected.iter().fold(0u64, |h, &(id, t)| {
        h.wrapping_mul(31).wrapping_add(id as u64).rotate_left(7) ^ t as u64
    });
    std::println!(
        "replay {fps} stalls={stalls} count={} trace={digest:016x} empty={} latency={:.4}/{:.4} age={:.4}/{:.4} interval={:.4}/{:.4} max={:.4}",
        selected.len(), stats.empty, latency.mean, latency.p99, age.mean,
        age.p99, gaps.mean, gaps.p99, gaps.max
    );
    assert!(selected
        .windows(2)
        .all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1));
    assert!(selected.len() as f64 > fps * 54.);
    assert!(age.p99 < 17.);
    if fps == 58. {
        // A missed check may recover immediately. Only the injected stalls
        // cause slow recoveries here, despite thousands of empty checks.
        assert_eq!(runs - recovered.quick_runs, source.delayed);
        assert_eq!(selected.len(), if stalls { 3360 } else { 3480 });
        assert!(latency.p99 < if stalls { 11.5 } else { 6.5 });
        assert!(gaps.p99 < 20.);
    }
    if stalls {
        assert!(gaps.max >= 70.);
    }
}
