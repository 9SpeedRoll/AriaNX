use artemis_benchmark::*;

const PERIOD: i64 = 16_667;

/// A 60 FPS stream that takes 8 ms on this console.
struct Stream {
    arrivals: Vec<Arrived>,
    samples: Vec<LinkSample>,
    shown: Vec<Shown>,
}

/// How picture 300 differs from its neighbours. Times are microseconds.
#[derive(Default)]
struct Late {
    /// Every picture from 300 on is sent this much later.
    pause: i64,
    /// Arrives late although it was captured on time.
    transit: i64,
    host: i64,
    local: i64,
    skipped: i64,
}

impl Stream {
    fn new(late: Late) -> Self {
        let mut s = Self {
            arrivals: vec![],
            samples: vec![],
            shown: vec![],
        };
        for i in 0..600 {
            let event = i == 300;
            let number = 1000 + i + if i >= 300 { late.skipped } else { 0 };
            let pause = if i >= 300 { late.pause } else { 0 };
            let sent = 5_000_000 + i * PERIOD + pause;
            let host = 3000 + if event { late.host } else { 0 };
            let transit = if event { late.transit } else { 0 };
            let ready_us = sent + host + transit;
            s.arrivals.push(Arrived {
                number,
                // The transport clock has another origin.
                ready_us: ready_us + 77_000_000,
                // Wraps during the run.
                rtp: ((sent * 9 / 100) as u32).wrapping_add(u32::MAX - 700_000),
                host_us: host,
                repaired: false,
            });
            s.shown.push(Shown {
                number,
                ready_us,
                at_us: ready_us + 8000 + if event { late.local } else { 0 },
            });
        }
        let end = s.shown[599].at_us;
        for i in 1..=(end - 4_750_000) / 250_000 {
            s.samples.push(LinkSample {
                at_us: 4_750_000 + i * 250_000,
                span_us: 250_000,
                ping_ms: 4,
                ping_variance_ms: 1,
                ..Default::default()
            });
        }
        s
    }

    fn origin(&self) -> Origin {
        let [a, b] = [self.shown[299], self.shown[300]];
        assert!(b.at_us - a.at_us > PERIOD * 3 / 2, "not a hitch");
        Origin::find(PERIOD, a, b, self.arrivals.iter().copied())
    }

    fn cause(&self) -> Cause {
        self.origin().cause(self.samples.iter())
    }

    /// The sample whose packets include the late picture, plus an offset.
    fn sample(&mut self, offset: usize) -> &mut LinkSample {
        let ready = self.shown[300].ready_us;
        let i = self.samples.partition_point(|s| s.at_us < ready);
        &mut self.samples[i + offset]
    }
}

#[test]
fn a_ready_picture_shown_late_is_processing() {
    let s = Stream::new(Late {
        local: 25_000,
        ..Default::default()
    });
    assert_eq!(s.cause(), Cause::Processing);
    assert!(s.origin().settled(0));
    // Received on time but never shown, so the next one ends the interval.
    let mut s = Stream::new(Late::default());
    s.shown.remove(300);
    assert_eq!(s.cause(), Cause::Processing);
    // Packet trouble cannot move the blame off a picture that was ready.
    s.sample(0).ping_ms = 90;
    s.sample(0).missing = 5;
    assert_eq!(s.cause(), Cause::Processing);
}

#[test]
fn a_still_loading_screen_only_waits_for_video() {
    // Nothing is sent for a second. The ping and the counters stay normal.
    let mut s = Stream::new(Late {
        pause: 1_000_000,
        ..Default::default()
    });
    assert_eq!(s.cause(), Cause::Waiting);
    // Not even a ping rise or a repair blames the network for a pause that
    // the sender's own clock shows.
    s.sample(0).ping_ms = 90;
    s.sample(0).repaired = 9;
    assert_eq!(s.cause(), Cause::Waiting);

    // Apollo repeats a still picture without host timing, and stamps it with
    // the previous send time. See switch-periodic-freezes.md.
    let mut s = Stream::new(Late {
        transit: 74_000,
        ..Default::default()
    });
    s.arrivals[300].host_us = 0;
    s.sample(0).repaired = 9;
    assert_eq!(s.cause(), Cause::Waiting);
}

#[test]
fn network_delay_needs_late_arrival_and_ping_or_repair() {
    let late = || {
        Stream::new(Late {
            transit: 60_000,
            ..Default::default()
        })
    };
    assert_eq!(late().cause(), Cause::Waiting);
    for lag in [0, 3] {
        let mut s = late();
        s.sample(lag).ping_ms = 30;
        assert_eq!(s.cause(), Cause::Network);
        let mut s = late();
        s.sample(lag).ping_variance_ms = 25;
        assert_eq!(s.cause(), Cause::Network);
    }
    let mut s = late();
    s.sample(0).ping_ms = 9;
    assert_eq!(s.cause(), Cause::Waiting, "an ordinary ping");
    let mut s = late();
    s.sample(5).ping_ms = 90;
    assert_eq!(s.cause(), Cause::Waiting, "a later spike");
    let mut s = late();
    s.sample(0).ping_ms = 90;
    let ready = s.shown[300].ready_us;
    s.samples.retain(|s| s.at_us > ready - 600_000);
    assert_eq!(s.cause(), Cause::Waiting, "no usual ping to compare with");

    let mut s = late();
    s.sample(0).repaired = 3;
    assert_eq!(s.cause(), Cause::Network);
    let mut s = late();
    s.arrivals[300].repaired = true;
    assert_eq!(s.cause(), Cause::Network);
}

#[test]
fn host_delay_needs_a_longer_reported_time() {
    let slow = || {
        Stream::new(Late {
            host: 60_000,
            ..Default::default()
        })
    };
    assert_eq!(slow().cause(), Cause::Host);
    // The PC's own time is not charged to the network as well.
    let mut s = slow();
    s.sample(0).repaired = 3;
    assert_eq!(s.cause(), Cause::Host);
    for i in [299, 300] {
        let mut s = slow();
        s.arrivals[i].host_us = 0;
        assert_eq!(s.cause(), Cause::Waiting);
    }
    // A small rise does not explain a long pause.
    let s = Stream::new(Late {
        host: 6000,
        pause: 400_000,
        ..Default::default()
    });
    assert_eq!(s.cause(), Cause::Waiting);
}

#[test]
fn loss_needs_a_missing_picture_and_missing_packets() {
    let gone = || {
        Stream::new(Late {
            pause: 100_000,
            skipped: 6,
            ..Default::default()
        })
    };
    assert_eq!(gone().cause(), Cause::Unknown);
    let mut s = gone();
    s.sample(0).repaired = 4;
    s.sample(0).lost = 4;
    assert_eq!(s.cause(), Cause::Unknown, "everything was repaired");
    s.sample(0).missing = 1;
    assert_eq!(s.cause(), Cause::Loss);
    // Sequence gaps expire after the repair, so they can be a tick apart.
    let mut s = gone();
    let i = s
        .samples
        .partition_point(|l| l.at_us < s.shown[300].ready_us);
    s.samples[i - 1].repaired = 4;
    s.sample(0).lost = 4;
    assert_eq!(s.cause(), Cause::Unknown, "repaired a tick earlier");
    // A gap without repairs or missing data was only parity.
    let mut s = gone();
    s.sample(0).lost = 12;
    assert_eq!(s.cause(), Cause::Unknown, "only parity is known lost");
    let mut s = Stream::new(Late {
        pause: 100_000,
        ..Default::default()
    });
    s.sample(0).missing = 1;
    assert_eq!(s.cause(), Cause::Waiting, "no picture is missing");
}

#[test]
fn incomplete_evidence_is_unknown_unless_the_pictures_are_consecutive() {
    let paused = Stream::new(Late {
        pause: 90_000,
        ..Default::default()
    });
    let local = Stream::new(Late {
        local: 25_000,
        ..Default::default()
    });
    let find = |a, b| Origin::find(PERIOD, a, b, []).cause([].iter());
    assert_eq!(find(paused.shown[299], paused.shown[300]), Cause::Waiting);
    assert_eq!(find(local.shown[299], local.shown[300]), Cause::Processing);
    let (a, b) = (paused.shown[299], paused.shown[300]);
    for (a, b) in [
        (a, Shown { number: -1, ..b }),
        (a, Shown { ready_us: 0, ..b }),
        (
            a,
            Shown {
                number: a.number,
                ..b
            },
        ),
        (a, Shown { number: 9, ..b }),
        (
            a,
            Shown {
                ready_us: b.at_us + 1,
                ..b
            },
        ),
        (a, paused.shown[301]),
    ] {
        assert_eq!(find(a, b), Cause::Unknown);
    }
    // Hostile values must not overflow.
    let edge = |number, at_us| Shown {
        number,
        ready_us: 1,
        at_us,
    };
    let far = edge(i64::MAX, i64::MAX);
    Origin::find(PERIOD, edge(0, 1), far, paused.arrivals);
    Origin::find(PERIOD, edge(0, 1), edge(1, i64::MAX), []).cause([].iter());
    Origin::find(PERIOD, edge(i64::MAX - 1, 1), far, []).cause([].iter());
}

#[test]
fn a_recording_counts_every_cause_without_changing_its_measurements() {
    let mut s = Stream::new(Late {
        pause: 1_000_000,
        ..Default::default()
    });
    s.shown[100].at_us += 14_000;
    let rows: Vec<FrameRow> = s
        .shown
        .iter()
        .map(|p| {
            [
                p.number,
                p.ready_us,
                p.ready_us + 3000,
                p.at_us - 500,
                p.at_us,
            ]
        })
        .collect();
    let delivery = Delivery {
        arrivals: s.arrivals,
        samples: s.samples,
    };
    let a = Analysis::explained(&rows, 60, &delivery).unwrap();
    assert_eq!((a.hitches.count, a.causes), (2, [1, 1, 0, 0, 0, 0]));
    assert_eq!(a.longest.len(), 2);
    assert_eq!(a.longest[0].cause, Cause::Waiting);
    assert!((a.longest[0].gap_ms - 1016.667).abs() < 0.01);
    let count = |cause| a.slices.iter().filter(|s| s.cause == Some(cause)).count();
    assert!((10..=13).contains(&count(Cause::Waiting)));
    assert!((1..=2).contains(&count(Cause::Processing)));
    let bare = Analysis::new(&rows, 60).unwrap();
    assert_eq!((bare.hitches, bare.gaps), (a.hitches, a.gaps));
    assert_eq!(bare.fps, a.fps);
}
