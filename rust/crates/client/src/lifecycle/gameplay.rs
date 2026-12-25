//! A scoped loan of the gameplay sampler during video work. The UI holds
//! the guard for every other operation, including applet and rumble calls.
use crate::playing_input::{Capture, PlayingInput};
use artemis_input::Gesture;
use artemis_pad::{Backend, LocalEvent};
use artemis_stream::Input;
use artemis_video::presentation::Size;
use std::{
    sync::{Condvar, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
pub(crate) struct Window {
    pub features: u32,
    pub frame: Size,
    pub screen: Size,
}

#[derive(Default)]
pub(crate) struct Report {
    pub capture: Option<Capture>,
    pub submitted: bool,
    pub gesture: Option<Gesture>,
    pub touch: bool,
    pub motion: bool,
    pub button: bool,
    pub first: Duration,
    pub last: Duration,
    pub max_gap: Duration,
    pub count: u64,
}

pub(crate) struct State<'a, B: Backend> {
    pub pads: &'a mut PlayingInput<B>,
    pub clock: super::GameplayClock,
    window: Option<Window>,
    pub report: Report,
    waiting: bool,
    stop: bool,
}

pub(crate) struct Lane<'a, B: Backend> {
    state: Mutex<State<'a, B>>,
    wake: Condvar,
}

impl<'a, B: Backend> Lane<'a, B> {
    pub fn claim(&self) -> MutexGuard<'_, State<'a, B>> {
        let mut state = self.state.lock().unwrap();
        state.window = None;
        state
    }

    // libnx updates the cached operation mode while pumping applet events.
    // The fallback gyro reads that value. Serialize the two and revoke the
    // loan before unlocking on focus loss or exit.
    pub fn applet(&self, poll: impl FnOnce() -> super::Action) -> super::Action {
        let mut state = self.state.lock().unwrap();
        let action = poll();
        if action != super::Action::Continue {
            state.window = None;
        }
        action
    }

    pub fn lend(&self, mut state: MutexGuard<'_, State<'a, B>>, window: Option<Window>) {
        state.window = window;
        // One monotonic deadline. Re-lending cannot advance it, so a
        // timed waiter needs no wakeup on each video pump.
        if window.is_some() && state.waiting {
            self.wake.notify_one();
        }
    }

    fn poll(&self, epoch: Instant, live: impl Fn() -> bool, send: impl Fn(Input) -> bool) {
        let mut state = self.state.lock().unwrap();
        while !state.stop {
            let Some(window) = state.window else {
                state.waiting = true;
                state = self.wake.wait(state).unwrap();
                state.waiting = false;
                continue;
            };
            let at = epoch.elapsed();
            // Uncapped, and the mouse that bounded it has gone. This thread
            // runs ahead of the others, so it must never loop without sleeping.
            let Some(due) = state.clock.deadline() else {
                state.window = None;
                continue;
            };
            if let Some(wait) = due.checked_sub(at).filter(|d| !d.is_zero()) {
                state = self.wake.wait_timeout(state, wait).unwrap().0;
                continue;
            }
            if !live() {
                state.window = None;
                continue;
            }
            let mouse = state.pads.mouse_captured();
            state.clock.follow_mouse(mouse);
            state.clock.due(at);
            let ms = at.as_millis() as u64;
            let State { pads, report, .. } = &mut *state;
            let capture = pads.sample(ms);
            if report.count == 0 {
                report.first = at;
            } else {
                report.max_gap = report.max_gap.max(at - report.last);
            }
            report.last = at;
            report.count += 1;
            report.capture = Some(capture);
            // Leave local shortcuts and their exact sample for the UI. Never
            // run another read over an unconsumed chord or touch gesture.
            report.submitted = false;
            if capture.quit || capture.overlay || capture.mouse || !live() {
                state.window = None;
                continue;
            }
            report.touch |= pads.peripherals().touch_count != 0;
            pads.submit(
                ms,
                window.features,
                window.frame,
                window.screen,
                |packet| {
                    let motion = matches!(packet, Input::MouseMove(..));
                    let button = matches!(packet, Input::MouseButton { .. });
                    let accepted = send(packet);
                    report.motion |= motion && accepted;
                    report.button |= button && accepted;
                    accepted
                },
                |event| match event {
                    LocalEvent::Gesture(Gesture::OpenOverlay) => {
                        report.gesture = Some(Gesture::OpenOverlay)
                    }
                    LocalEvent::Gesture(Gesture::ShowKeyboard) if report.gesture.is_none() => {
                        report.gesture = Some(Gesture::ShowKeyboard)
                    }
                    _ => {}
                },
            );
            report.submitted = true;
            if report.gesture.is_some() {
                state.window = None;
            }
            // Reclaim is never blocked behind a second scheduled wait.
            drop(state);
            state = self.state.lock().unwrap();
        }
    }
}

// Drop before scope joins, including on an early error or UI unwind.
struct Stop<'s, 'a, B: Backend>(&'s Lane<'a, B>);
impl<B: Backend> Drop for Stop<'_, '_, B> {
    fn drop(&mut self) {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner()).stop = true;
        self.0.wake.notify_one();
    }
}

pub(crate) fn run<B: Backend + Send, R>(
    pads: &mut PlayingInput<B>,
    epoch: Instant,
    hz: u16,
    enabled: bool,
    live: impl Fn() -> bool + Send,
    send: impl Fn(Input) -> bool + Send,
    play: impl FnOnce(&Lane<'_, B>, bool) -> R,
) -> R {
    let lane = Lane {
        state: Mutex::new(State {
            pads,
            window: None,
            report: Report::default(),
            clock: super::GameplayClock::new(hz),
            waiting: false,
            stop: false,
        }),
        wake: Condvar::new(),
    };
    thread::scope(|scope| {
        let active = enabled
            && thread::Builder::new()
                .name("gameplay-hid".into())
                .stack_size(512 * 1024)
                .spawn_scoped(scope, || {
                    super::schedule_input();
                    lane.poll(epoch, live, send)
                })
                .is_ok();
        let _stop = Stop(&lane);
        play(&lane, active)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_input::{Button, Motors, MAX_CONTROLLERS};
    use artemis_pad::{Pads, Sample};
    use artemis_settings::Settings;
    use std::sync::mpsc;

    struct Device {
        reads: mpsc::Sender<thread::ThreadId>,
        quit: bool,
        mouse: bool,
    }

    impl Backend for Device {
        fn mouse_captured(&self) -> bool {
            self.mouse
        }
        fn sample(&mut self, out: &mut [Sample; MAX_CONTROLLERS]) -> usize {
            self.reads.send(thread::current().id()).unwrap();
            out[0].device = 1;
            out[0].pad.buttons = if self.quit {
                [Button::Lb, Button::Rb, Button::Start, Button::Back].into()
            } else {
                [Button::A].into()
            };
            1
        }
        fn rumble(&mut self, _: u32, _: Motors) -> bool {
            true
        }
        fn suspend(&mut self) -> bool {
            true
        }
    }

    fn fixture(quit: bool) -> (PlayingInput<Device>, mpsc::Receiver<thread::ThreadId>) {
        let (reads, rx) = mpsc::channel();
        let settings = Settings::default();
        (
            PlayingInput::new(
                Pads::new(Device {
                    reads,
                    quit,
                    mouse: false,
                }),
                &settings,
                &settings.stream,
            ),
            rx,
        )
    }

    fn window() -> Option<Window> {
        Some(Window {
            features: 0,
            screen: Size::new(1280, 720),
            frame: Size::new(1280, 720),
        })
    }

    const TIMEOUT: Duration = Duration::from_secs(2);

    #[test]
    fn stalled_present_sends_before_return_and_hands_back_one_clock() {
        let (mut pads, reads) = fixture(false);
        let (sent, packets) = mpsc::channel();
        let epoch = Instant::now();
        run(
            &mut pads,
            epoch,
            250,
            true,
            || true,
            |packet| {
                sent.send(packet).unwrap();
                true
            },
            |lane, active| {
                assert!(active);
                lane.lend(lane.claim(), window());
                let id = reads.recv_timeout(TIMEOUT).unwrap();
                assert_ne!(id, thread::current().id());
                assert!(packets.recv_timeout(TIMEOUT).is_ok());
                assert_eq!(reads.recv_timeout(TIMEOUT).unwrap(), id);
                let mut state = lane.claim();
                assert!(state.report.submitted);
                let last = state.report.last;
                assert_eq!(
                    state.clock.deadline(),
                    Some(last + Duration::from_millis(4))
                );
                assert!(!state.clock.due(last));
                drop(state);
                while reads.try_recv().is_ok() {}
                assert!(reads.recv_timeout(Duration::from_millis(15)).is_err());
            },
        );
        pads.sample(100);
        assert_eq!(reads.recv_timeout(TIMEOUT).unwrap(), thread::current().id());
    }

    #[test]
    fn a_captured_mouse_is_read_every_millisecond() {
        for (hz, mouse, interval) in [(250, false, 4), (250, true, 1), (0, true, 1)] {
            let (reads, rx) = mpsc::channel();
            let settings = Settings::default();
            let device = Device {
                reads,
                quit: false,
                mouse,
            };
            let mut pads = PlayingInput::new(Pads::new(device), &settings, &settings.stream);
            run(
                &mut pads,
                Instant::now(),
                hz,
                true,
                || true,
                |_| true,
                |lane, _| {
                    // The main loop reads first and learns of the mouse.
                    lane.claim().clock.follow_mouse(mouse);
                    lane.lend(lane.claim(), window());
                    rx.recv_timeout(TIMEOUT).unwrap();
                    let state = lane.claim();
                    assert_eq!(
                        state.clock.deadline(),
                        Some(state.report.last + Duration::from_millis(interval))
                    );
                },
            );
        }
    }

    #[test]
    fn an_unplugged_mouse_stops_the_uncapped_thread() {
        let (reads, rx) = mpsc::channel();
        let settings = Settings::default();
        let device = Device {
            reads,
            quit: false,
            mouse: false,
        };
        let mut pads = PlayingInput::new(Pads::new(device), &settings, &settings.stream);
        run(
            &mut pads,
            Instant::now(),
            0,
            true,
            || true,
            |_| true,
            |lane, _| {
                // The clock still follows a mouse the next read finds gone.
                lane.claim().clock.follow_mouse(true);
                lane.lend(lane.claim(), window());
                rx.recv_timeout(TIMEOUT).unwrap();
                assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
            },
        );
    }

    #[test]
    fn quit_freezes_sample_without_sending_or_overwriting_it() {
        let (mut pads, reads) = fixture(true);
        run(
            &mut pads,
            Instant::now(),
            500,
            true,
            || true,
            |_| panic!("quit leaked"),
            |lane, active| {
                assert!(active);
                lane.lend(lane.claim(), window());
                reads.recv_timeout(TIMEOUT).unwrap();
                assert!(reads.recv_timeout(Duration::from_millis(15)).is_err());
                let state = lane.claim();
                assert!(state.report.capture.unwrap().quit);
                assert!(!state.report.submitted);
            },
        );
    }

    #[test]
    fn disabled_uncapped_and_disconnected_sessions_do_not_sample() {
        for (hz, enabled) in [(250, false), (0, true), (125, true)] {
            let (mut pads, reads) = fixture(false);
            run(
                &mut pads,
                Instant::now(),
                hz,
                enabled,
                || false,
                |_| unreachable!(),
                |lane, active| {
                    assert_eq!(active, enabled);
                    lane.lend(lane.claim(), window());
                    assert!(reads.recv_timeout(Duration::from_millis(12)).is_err());
                },
            );
        }
    }

    #[test]
    fn applet_disconnect_revokes_loan_before_unlock() {
        let (mut pads, reads) = fixture(false);
        run(
            &mut pads,
            Instant::now(),
            250,
            true,
            || true,
            |_| true,
            |lane, _| {
                lane.lend(lane.claim(), window());
                reads.recv_timeout(TIMEOUT).unwrap();
                lane.applet(|| {
                    while reads.try_recv().is_ok() {}
                    assert!(reads.recv_timeout(Duration::from_millis(12)).is_err());
                    super::super::Action::Disconnect
                });
                assert!(reads.recv_timeout(Duration::from_millis(12)).is_err());
            },
        );
    }

    #[test]
    fn early_error_joins_before_final_release() {
        let (mut pads, reads) = fixture(false);
        let outcome = run(
            &mut pads,
            Instant::now(),
            250,
            true,
            || true,
            |_| true,
            |lane, _| {
                lane.lend(lane.claim(), window());
                reads.recv_timeout(TIMEOUT).unwrap();
                Err::<(), _>("display lost")
            },
        );
        assert_eq!(outcome, Err("display lost"));
        while reads.try_recv().is_ok() {}
        assert!(pads.disconnect(|_| true));
        assert!(reads.recv_timeout(Duration::from_millis(12)).is_err());
    }
}

// Real-clock smoke test. Capture per-read timestamps and per-frame intervals
// separately so a fast average cannot hide a missed poll during a stall.
#[test]
#[ignore = "wall-clock comparison, run alone with --ignored --nocapture"]
fn gameplay_timing_replay() {
    use artemis_input::{Motors, MAX_CONTROLLERS};
    use artemis_pad::{Pads, Sample};
    use artemis_settings::Settings;
    struct Timer<'a>(&'a mut Vec<Instant>, bool);
    impl Backend for Timer<'_> {
        fn mouse_captured(&self) -> bool {
            self.1
        }
        fn sample(&mut self, _: &mut [Sample; MAX_CONTROLLERS]) -> usize {
            self.0.push(Instant::now());
            0
        }
        fn rumble(&mut self, _: u32, _: Motors) -> bool {
            true
        }
        fn suspend(&mut self) -> bool {
            true
        }
    }
    fn stats(mut gaps: Vec<f64>) -> (f64, f64) {
        gaps.sort_by(f64::total_cmp);
        (
            gaps.iter().sum::<f64>() / gaps.len() as f64,
            gaps[(gaps.len() * 99).div_ceil(100) - 1],
        )
    }
    // Uniform virtual input arrivals every 100 us over the same complete
    // draw cycles. One read per draw models StreamingView::draw on Switch.
    fn wait(times: &[Instant], draws: &[Instant]) -> (f64, f64) {
        let mut arrivals = Vec::new();
        let mut t = draws[1];
        let mut i = 0;
        while t < draws[draws.len() - 2] {
            while times[i] < t {
                i += 1;
            }
            arrivals.push((times[i] - t).as_secs_f64() * 1e3);
            t += Duration::from_micros(100);
        }
        stats(arrivals)
    }
    for (base, stall) in [(2, false), (12, false), (12, true)] {
        for (enabled, mouse) in [(false, false), (true, false), (true, true)] {
            let mut reads = Vec::with_capacity(1000);
            let mut frames = Vec::with_capacity(121);
            let mut draws = Vec::with_capacity(121);
            let s = Settings::default();
            let mut pads = PlayingInput::new(Pads::new(Timer(&mut reads, mouse)), &s, &s.stream);
            let epoch = Instant::now();
            run(
                &mut pads,
                epoch,
                250,
                enabled,
                || true,
                |_| true,
                |lane, active| {
                    assert_eq!(active, enabled);
                    let size = Size::new(1280, 720);
                    let mut next = Instant::now();
                    while frames.len() < 121 {
                        let mut ui = lane.claim();
                        let now = epoch.elapsed();
                        let returned = std::mem::take(&mut ui.report).count > 0;
                        ui.clock.follow_mouse(mouse);
                        if !returned && ui.clock.due(now) {
                            let ms = now.as_millis() as u64;
                            ui.pads.sample(ms);
                            ui.pads.submit(ms, 0, size, size, |_| true, |_| {});
                        }
                        let due = epoch + ui.clock.deadline().unwrap();
                        if Instant::now() < next {
                            drop(ui);
                            thread::sleep(next.min(due).saturating_duration_since(Instant::now()));
                            continue;
                        }
                        draws.push(Instant::now());
                        lane.lend(
                            ui,
                            active.then_some(Window {
                                features: 0,
                                frame: size,
                                screen: size,
                            }),
                        );
                        let work = if stall && frames.len() % 8 == 7 {
                            32
                        } else {
                            base
                        };
                        let until = Instant::now() + Duration::from_millis(2);
                        while Instant::now() < until {
                            std::hint::spin_loop();
                        }
                        if work > 2 {
                            thread::sleep(Duration::from_millis(work - 2));
                        }
                        drop(lane.claim());
                        frames.push(Instant::now());
                        next = (next + Duration::from_nanos(16_666_667)).max(Instant::now());
                    }
                },
            );
            drop(pads);
            let gaps = |times: &[Instant]| {
                stats(
                    times
                        .windows(2)
                        .map(|p| (p[1] - p[0]).as_secs_f64() * 1e3)
                        .collect(),
                )
            };
            println!("work={base} stall={stall} worker={enabled} mouse={mouse} avg/p99 ms draw-only wait {:.3?} Rust wait {:.3?} read gap {:.3?} frame {:.3?}",
                wait(&draws, &draws), wait(&reads, &draws), gaps(&reads), gaps(&frames));
        }
    }
}
