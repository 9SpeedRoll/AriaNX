//! Desktop-only probe. No shared metrics lock or printing during replay.
use super::*;
use std::{cell::RefCell, thread, time::Instant};

#[derive(Default)]
struct Times {
    lock: Vec<Duration>,
    copy: Vec<Duration>,
    empty: Vec<Duration>,
}

thread_local! { static TIMES: RefCell<Option<Times>> = const { RefCell::new(None) }; }

fn begin(n: usize) {
    TIMES.with(|t| {
        *t.borrow_mut() = Some(Times {
            lock: Vec::with_capacity(n),
            copy: Vec::with_capacity(n),
            empty: Vec::with_capacity(n),
        })
    });
}

fn finish() -> Times {
    TIMES.with(|t| t.take().unwrap())
}

pub(super) fn record(enter: Instant, acquired: Instant, resumed: Option<Instant>, exit: Instant) {
    TIMES.with(|t| {
        if let Some(t) = t.borrow_mut().as_mut() {
            t.lock.push(acquired - enter);
            if let Some(woke) = resumed {
                t.empty.push(woke - acquired);
            }
            t.copy.push(exit - resumed.unwrap_or(acquired));
        }
    });
}

fn report(label: &str, mut samples: Vec<Duration>) {
    if samples.is_empty() {
        return;
    }
    samples.sort_unstable();
    let n = samples.len();
    let us = |d: Duration| d.as_secs_f64() * 1e6;
    println!(
        "{label} n={n} mean/p99/max_us {:.3} {:.3} {:.3} over1ms={}",
        us(samples.iter().sum()) / n as f64,
        us(samples[(n * 99).div_ceil(100) - 1]),
        us(samples[n - 1]),
        samples
            .iter()
            .filter(|&&d| d >= Duration::from_millis(1))
            .count()
    );
}

fn until(deadline: Instant) {
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        if left > Duration::from_millis(1) {
            thread::sleep(left - Duration::from_millis(1));
        } else {
            std::hint::spin_loop();
        }
    }
}

// Positive control only. The real reader does not sleep inside the lock.
#[test]
#[ignore = "deliberately park the lock owner on a desktop"]
fn queue_lock_control() {
    let port = Port::register(3214);
    let q = Inbox::open(3214, 58).unwrap();
    let writer = q.clone();
    let (tx, rx) = std::sync::mpsc::sync_channel(0);
    let guard = q.state.lock().unwrap();
    let send = thread::spawn(move || {
        let mut stats = Stats::default();
        begin(1);
        tx.send(()).unwrap();
        writer.push(&[7; 1040], 0, &mut stats);
        finish()
    });
    rx.recv().unwrap();
    thread::sleep(Duration::from_millis(20));
    drop(guard);
    let times = send.join().unwrap();
    report("forced-push-lock", times.lock);
    report("forced-push-held", times.copy);
    let mut out = [0; SIZE];
    assert_eq!(q.receive(&mut out, Duration::ZERO), 1040);
    assert_eq!(&out[..1040], &[7; 1040]);
    drop(port);
    assert_eq!(q.receive(&mut out, Duration::ZERO), -1);
}

#[test]
#[ignore = "use scripts/replay-tsnx-scheduler.py --queue with a saved trace"]
fn queue_contention_replay() {
    let src = std::fs::read_to_string(std::env::var_os("ARIA_DIRECT_TRACE").unwrap()).unwrap();
    let turns: Vec<_> = src
        .lines()
        .map(|line| {
            let mut it = line.split_whitespace().map(|s| s.parse::<u64>().unwrap());
            (it.next().unwrap(), it.next().unwrap(), it.next().unwrap())
        })
        .collect();
    let n = turns.len() * 48;
    for (batch, stall) in [(48, false), (16, false), (16, true)] {
        let port = Port::register(3213);
        let q = Inbox::open(3213, 57).unwrap();
        let sink = q.clone();
        let start = Instant::now() + Duration::from_millis(50);
        let reader = thread::spawn(move || {
            begin(n);
            let mut buf = [0; SIZE];
            let mut frames = Vec::with_capacity(n);
            let mut delays = Vec::with_capacity(n);
            let mut last = None;
            let mut next_pause = 2048;
            loop {
                let got = sink.receive(&mut buf, Duration::from_secs(3));
                let now = Instant::now();
                if got == -1 {
                    break;
                }
                assert_eq!(got, 1040);
                let id = u64::from_le_bytes(buf[..8].try_into().unwrap()) as usize;
                assert!(last.is_none_or(|prev| id > prev));
                last = Some(id);
                assert_eq!(buf[1039], id as u8);
                delays.push(
                    now.duration_since(start)
                        - Duration::from_nanos(u64::from_le_bytes(buf[8..16].try_into().unwrap())),
                );
                if buf[16] != 0 {
                    frames.push(now);
                }
                if stall && id >= next_pause {
                    next_pause += 2048;
                    // Processing pause outside the lock. One pause exceeds capacity.
                    thread::sleep(Duration::from_millis(if next_pause == 6144 {
                        180
                    } else {
                        20
                    }));
                }
            }
            (finish(), delays, frames)
        });
        begin(n);
        let mut stats = Stats::default();
        let mut data = [0u8; 1040];
        let mut base = start;
        let mut id = 0u64;
        for &(cost, turn, mask) in &turns {
            for pos in 0..48 {
                if pos % batch == 0 {
                    until(base + Duration::from_micros(cost * ((pos + batch) / 16)));
                }
                data[..8].copy_from_slice(&id.to_le_bytes());
                data[16] = ((mask >> pos) & 1) as u8;
                data[1039] = id as u8;
                data[8..16].copy_from_slice(&(start.elapsed().as_nanos() as u64).to_le_bytes());
                q.push(&data, 0, &mut stats);
                id += 1;
            }
            base += Duration::from_micros(turn);
        }
        let writer = finish();
        let timeout = Instant::now() + Duration::from_secs(2);
        while q.state.lock().unwrap().len != 0 {
            assert!(Instant::now() < timeout);
            thread::yield_now();
        }
        drop(port);
        let (reader, delays, frames) = reader.join().unwrap();
        assert_eq!(writer.lock.len(), n);
        assert_eq!(reader.lock.len() + stats.counters.video_evicted as usize, n);
        println!(
            "batch={batch} stall={stall} evicted={} peak={}",
            stats.counters.video_evicted, stats.counters.video_peak
        );
        report("push-lock", writer.lock);
        report("push-held", writer.copy);
        report("pop-lock", reader.lock);
        report("pop-held", reader.copy);
        report("empty-incl-reacquire", reader.empty);
        report("push-to-read", delays);
        report(
            "frame-gap",
            frames.windows(2).map(|p| p[1] - p[0]).collect(),
        );
    }
}
