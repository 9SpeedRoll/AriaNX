//! Windows replay with software FFmpeg. Loss is simulated before enqueue:
//! one missing fragment discards the picture and its dependents until an IDR.
//! No transport repair, hardware surfaces or display driver are involved.
use super::*;
use crate::Renderer;

const MTU: usize = 1200;
const PERIOD: Duration = Duration::from_nanos(16_666_667);

struct Clip {
    size: (usize, usize),
    pictures: Vec<Vec<u8>>,
}

impl Clip {
    fn load(dir: &Path, codec: &str, (w, h): (usize, usize)) -> Self {
        Self {
            size: (w, h),
            pictures: packets(dir, &format!("{w}x{h}"), codec),
        }
    }
}

struct Replay {
    tx: Renderer,
    player: Player,
    retained: Option<ScheduledFrame>,
    number: i32,
    last: i32,
}

impl Replay {
    fn start(format: u32, clip: &Clip, threaded: bool) -> Self {
        let (tx, rx) = switch_channel(3).unwrap();
        let options = Options {
            threads: 1,
            ..Options::default()
        };
        let mut player = if threaded {
            Player::threaded(rx, options).unwrap()
        } else {
            Player::new(rx, options)
        };
        player.set_pacing(Pacing::Adaptive, 60);
        assert!(tx.configure(format, clip.size.0 as i32, clip.size.1 as i32, 60));
        tx.begin();
        let mut replay = Self {
            tx,
            player,
            retained: None,
            number: 0,
            last: 0,
        };
        replay.burst(clip, 3);
        replay.drain(clip);
        replay
    }

    fn send(&mut self, clip: &Clip, index: usize) -> bool {
        self.number += 1;
        self.tx.enqueue(
            self.number,
            index == 0,
            self.number as u64 * 1_000_000 / 60,
            clip.pictures[index].chunks(MTU),
        )
    }

    fn burst(&mut self, clip: &Clip, count: usize) {
        for i in 0..count {
            assert!(self.send(clip, i), "rejected picture {}", self.number);
        }
    }

    fn select(&mut self, clip: &Clip) -> Option<ScheduledFrame> {
        let next = self.player.schedule(Platform::Switch, None).unwrap()?;
        let id = next.decoded.transport.unwrap().number;
        assert!(id > self.last && id <= self.number);
        assert_eq!(next.frame.pts(), Some(i64::from(id) * 1_000_000 / 60));
        assert_eq!((next.frame.width(), next.frame.height()), clip.size);
        assert!(self.player.can_redraw(&next));
        Some(next)
    }

    fn pump(&mut self, clip: &Clip) {
        if let Some(next) = self.select(clip) {
            assert!(self
                .player
                .record_presentation(&next, false, PassTimes::default(), None));
            self.last = next.decoded.transport.unwrap().number;
            self.retained = Some(next);
        }
    }

    // Wait for the actual tail, not just any picture following a transition.
    fn drain(&mut self, clip: &Clip) {
        let until = Instant::now() + Duration::from_secs(3);
        while self.last != self.number {
            assert!(
                Instant::now() < until,
                "stuck at {} waiting for {}",
                self.last,
                self.number
            );
            self.pump(clip);
            self.player.wait_for_video(Duration::from_millis(2));
        }
        let m = self.player.metrics();
        assert_eq!((m.pending_packets, m.snapshot.queue.depth), (0, 0));
        assert!(!m.need_idr);
    }

    fn check_stale(&mut self) {
        let old = self.retained.as_ref().unwrap();
        assert!(!self.player.can_redraw(old));
        assert!(!self
            .player
            .record_presentation(old, false, PassTimes::default(), None));
    }

    fn finish(mut self) {
        assert_eq!(
            self.player.metrics().last_presented.unwrap().number,
            Some(self.number)
        );
        self.tx.halt();
        self.check_stale();
        drop(self.retained);
        self.player.shutdown_with_pump(|| {});
    }
}

fn run(mut test: impl FnMut(&mut Replay, &Clip, &Clip, u32)) {
    let dir = env::var_os("ARTEMIS_STRESS_DIR").expect("run pipeline-fixtures.ps1 -RecoveryOnly");
    for (codec, format) in [("h264", H264), ("hevc", HEVC)] {
        let small = Clip::load(Path::new(&dir), codec, (1280, 720));
        let large = Clip::load(Path::new(&dir), codec, (2048, 1536));
        let mut r = Replay::start(format, &small, true);
        test(&mut r, &small, &large, format);
        let m = r.player.metrics();
        let q = m.snapshot.queue;
        println!(
            "{codec} accepted={} decoded={} presented={} skipped={} overflow={} generation={}",
            m.accepted, m.decoded, m.presented, q.skipped, q.overflow, m.generation
        );
        r.finish();
    }
}

#[test]
#[ignore = "requires pipeline-fixtures.ps1 -RecoveryOnly"]
fn random_packet_loss() {
    run(|r, clip, _, _| {
        for percent in [1, 5, 10] {
            let mut seed = 12987_u64;
            let mut lost = 0;
            let mut total = 0;
            let mut incomplete = 0;
            // Fixed seed and source timestamps. Keep the same packet positions
            // across rates, including fragments already missing a dependency.
            for _ in 0..10 {
                let mut waiting = false;
                for (i, picture) in clip.pictures.iter().enumerate() {
                    let mut damaged = false;
                    for _ in picture.chunks(MTU) {
                        seed = seed
                            .wrapping_mul(6364136223846793005)
                            .wrapping_add(1442695040888963407);
                        total += 1;
                        if (seed >> 32) % 100 < percent {
                            lost += 1;
                            damaged = true;
                        }
                    }
                    if damaged {
                        incomplete += 1;
                        waiting = true;
                    }
                    if waiting {
                        r.number += 1;
                    } else {
                        assert!(r.send(clip, i));
                    }
                    r.pump(clip);
                    thread::sleep(PERIOD);
                }
                // A clean recovery burst also guarantees progress when every
                // large keyframe in the impaired window lost a fragment.
                r.burst(clip, 3);
                r.drain(clip);
                let m = r.player.metrics();
                assert_eq!(m.decoded, m.accepted);
                assert_eq!(m.decode_errors, 0);
            }
            assert!(lost > 0 && lost < total && incomplete > 0);
            println!("loss={percent}% packets={lost}/{total} damaged_pictures={incomplete}");
        }
    });
}

#[test]
#[ignore = "requires pipeline-fixtures.ps1 -RecoveryOnly"]
fn consecutive_loss_and_recovery_bursts() {
    run(|r, clip, _, _| {
        let generation = r.player.metrics().generation;
        for missing in [2, 4, 8, 12] {
            // Lose consecutive complete pictures. The sender resumes with a
            // fresh closed GOP, delivered together after the network pause.
            r.number += missing;
            thread::sleep(PERIOD * missing as u32);
            assert!(r.player.can_redraw(r.retained.as_ref().unwrap()));
            let before = r.player.metrics().decoded;
            r.burst(clip, 6);
            r.drain(clip);
            let m = r.player.metrics();
            assert_eq!(m.decoded, before + 6);
            assert_eq!(m.generation, generation);
        }
    });
}

#[test]
#[ignore = "requires pipeline-fixtures.ps1 -RecoveryOnly"]
fn resize_during_recovery() {
    run(|r, small, large, _| {
        // Compare an in-band resize on a live decoder with a resize arriving
        // immediately after a decoder reset. Neither sends another SETUP.
        for reset in [false, true] {
            for next in [large, small, large, small] {
                let generation = r.player.metrics().generation;
                if reset {
                    r.player.receiver.request_idr(generation);
                    r.check_stale();
                    assert!(!r.send(next, 1));
                }
                r.burst(next, 4);
                r.drain(next);
                assert_eq!(r.player.metrics().generation, generation + u64::from(reset));
            }
        }
    });
}

#[test]
#[ignore = "requires pipeline-fixtures.ps1 -RecoveryOnly"]
fn overflow_with_retained_picture() {
    run(|r, clip, _, format| {
        // Keep the worker publishing and the owner collecting decoded frames,
        // but withhold draws so the real decoded queue must overflow.
        let until = Instant::now() + Duration::from_secs(3);
        for i in 0..clip.pictures.len() {
            let before = r.player.metrics().snapshot.queue;
            assert!(r.send(clip, i));
            loop {
                assert!(Instant::now() < until);
                r.player.drain_ready().unwrap();
                let q = r.player.metrics().snapshot.queue;
                if q.depth > before.depth || q.overflow > before.overflow {
                    break;
                }
                r.player.wait_for_video(Duration::from_millis(2));
            }
            assert!(r.player.can_redraw(r.retained.as_ref().unwrap()));
        }
        assert!(r.player.metrics().snapshot.queue.overflow > 0);
        r.drain(clip);

        // Pause the synchronous consumer to fill the compressed queue
        // deterministically, without racing the host's decoder thread.
        let mut sync = Replay::start(format, clip, false);
        let before = sync.player.metrics();
        let capacity = sync.player.receiver.state.lock().capacity;
        sync.burst(clip, capacity);
        assert!(sync.player.can_redraw(sync.retained.as_ref().unwrap()));
        assert!(!sync.send(clip, capacity));
        let full = sync.player.metrics();
        assert_eq!(
            full.discarded_packets - before.discarded_packets,
            capacity as u64
        );
        assert_eq!(full.generation, before.generation + 1);
        assert!(full.need_idr);
        sync.check_stale();
        assert!(!sync.send(clip, 1));
        sync.burst(clip, 3);
        sync.drain(clip);
        sync.finish();
    });
}

#[test]
#[ignore = "requires pipeline-fixtures.ps1 -RecoveryOnly"]
fn reconnect_during_presentation_stall() {
    run(|r, clip, _, format| {
        for ms in [38, 75, 150, 38] {
            r.burst(clip, 4);
            let until = Instant::now() + Duration::from_secs(3);
            let pending = loop {
                assert!(Instant::now() < until);
                if let Some(frame) = r.select(clip) {
                    break frame;
                }
                r.player.wait_for_video(Duration::from_millis(2));
            };
            let tx = &r.tx;
            thread::scope(|scope| {
                scope.spawn(|| {
                    tx.halt();
                    assert!(tx.configure(format, 1280, 720, 60));
                    tx.begin();
                });
                thread::sleep(Duration::from_millis(ms));
            });
            r.check_stale();
            assert!(!r
                .player
                .record_presentation(&pending, false, PassTimes::default(), None));
            assert!(!r.send(clip, 1));
            r.burst(clip, 4);
            r.drain(clip);
        }
    });
}
