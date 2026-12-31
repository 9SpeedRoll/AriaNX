//! Decode away from HID and presentation. Neither Moonlight callbacks nor
//! the presentation thread wait for FFmpeg or a free output slot.
use super::{Backend, Error, Options, Player, Receiver};
use crate::telemetry::Decoded;
use crate::Mutex;
use alloc::{collections::VecDeque, sync::Arc, vec::Vec};
use artemis_decoder::{
    ffmpeg::{Frame, TransferFrame},
    Config,
};
use core::{
    cell::Cell,
    marker::PhantomData,
    sync::atomic::{AtomicBool, Ordering},
};
use std::{
    sync::{mpsc, Condvar},
    thread,
    time::{Duration, Instant},
};

// One picture to present plus the maximum two-picture adaptive target.
// Bound retained GPU surfaces independently of the compressed burst queue.
pub(crate) const SLOTS: usize = 3;

struct Output {
    limit: usize,
    // Single-use hint, never an output picture. Cleared on mode changes.
    starting: Option<u64>,
    ready: VecDeque<Batch>,
    #[cfg(any(windows, target_os = "linux"))]
    frame_ready: Option<Arc<dyn Fn() + Send + Sync>>,
    skipped: u64,
    skip_timing: artemis_video::pacing::SkipTiming,
}

pub(crate) struct Batch {
    pub generation: u64,
    pub config: Config,
    // Validate a single successor without consuming its transfer handle.
    pub single_size: Option<(usize, usize)>,
    pub result: Result<(Backend, Vec<TransferFrame>, Vec<Decoded>), Error>,
}

pub(crate) struct Worker {
    overlap: Arc<AtomicBool>,
    output: Arc<Mutex<Output>>,
    published: Arc<Condvar>,
    late_waits: Cell<u8>,
    stop: Arc<AtomicBool>,
    wake: mpsc::SyncSender<()>,
    thread: Option<thread::JoinHandle<()>>,
}

pub(crate) enum Successor {
    Published,
    Timeout,
    Unavailable,
}

/// Pictures the renderer can draw stay in GPU memory. Copy others to system
/// memory here, so the readback never delays input or presentation.
fn transfer(frame: Frame) -> Result<TransferFrame, Error> {
    if cfg!(not(target_os = "horizon")) && frame.hardware() && frame.d3d11().is_none() {
        return TransferFrame::new(frame.download()?);
    }
    TransferFrame::new(frame)
}

impl Player {
    /// Request stop before waiting for foreground. The player still owns
    /// the join handle and every output until normal shutdown. No FFI or
    /// blocking locks on the applet thread.
    pub fn stop_request(&self) -> impl Fn() + 'static {
        let worker = self
            .worker
            .as_ref()
            .map(|w| (w.stop.clone(), w.wake.clone()));
        move || {
            if let Some((stop, wake)) = &worker {
                stop.store(true, Ordering::Release);
                let _ = wake.try_send(());
            }
        }
    }

    /// Scheduled playback only. Construct, drive and destroy the decoder on
    /// the worker. The calling thread retains display and pacing ownership.
    pub fn threaded(receiver: Receiver, options: Options) -> std::io::Result<Self> {
        Self::threaded_with_setup(receiver, options, || {})
    }

    /// Desktop owner with the same publication and selection policy as Switch.
    pub fn interactive(receiver: Receiver, options: Options) -> std::io::Result<Self> {
        let mut player = Self::threaded(receiver, options)?;
        player.owner.interactive = true;
        Ok(player)
    }

    /// Apply platform scheduling hints on the new thread before opening FFmpeg.
    pub fn threaded_with_setup(
        receiver: Receiver,
        options: Options,
        setup: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        let mut player = Self::new(receiver, options);
        let state = player.receiver.state.clone();
        let (wake, ready_wake) = mpsc::sync_channel(1);
        let output = Arc::new(Mutex::new(Output {
            limit: SLOTS,
            starting: None,
            ready: VecDeque::with_capacity(SLOTS),
            #[cfg(any(windows, target_os = "linux"))]
            frame_ready: None,
            skipped: 0,
            skip_timing: Default::default(),
        }));
        let results = output.clone();
        let overlap = Arc::new(AtomicBool::new(false));
        let announce = overlap.clone();
        let published = Arc::new(Condvar::new());
        let signal = published.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        state.lock().wake = Some(wake.clone());
        let thread = thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                setup();
                let receiver = Receiver {
                    state,
                    _owner: PhantomData,
                };
                let mut decoder = Player::new(receiver, options);
                while !stopping.load(Ordering::Acquire) {
                    let Some(packet) = decoder.receiver.pop() else {
                        if ready_wake.recv().is_err() {
                            break;
                        }
                        continue;
                    };
                    let generation = packet.generation;
                    let config = packet.config;
                    // Signal early preparation on Switch across all pacing modes.
                    // Skip the hint if the owner is busy or already has work.
                    let hinted = announce.load(Ordering::Relaxed)
                        && results.0.try_lock().is_ok_and(|mut out| {
                            if !out.ready.is_empty() || !announce.load(Ordering::Relaxed) {
                                return false;
                            }
                            out.starting = Some(generation);
                            true
                        });
                    if hinted {
                        signal.notify_one();
                    }
                    let mut single_size = None;
                    let frames = decoder.decode_packet(packet, |frames, _| {
                        if let [one] = frames.as_slice() {
                            single_size = Some((one.width(), one.height()));
                        }
                        frames.into_iter().map(transfer).collect()
                    });
                    if hinted && frames.as_ref().is_ok_and(|frames| frames.is_empty()) {
                        results.lock().starting = None;
                    }
                    let batch = match frames {
                        Ok(frames) if frames.is_empty() => continue,
                        Ok(frames) => {
                            let Some(backend) = decoder.backend() else {
                                continue;
                            };
                            Batch {
                                generation,
                                config,
                                single_size,
                                result: Ok((
                                    backend,
                                    frames,
                                    core::mem::take(&mut decoder.owner.batch),
                                )),
                            }
                        }
                        // complete() already invalidated the failing generation.
                        Err(error) => Batch {
                            generation,
                            config,
                            single_size: None,
                            result: Err(error),
                        },
                    };
                    // Once published, a terminal error must survive queue resets.
                    let terminal = batch.result.is_err();
                    let mut output = results.lock();
                    output.starting = None;
                    let limit = output.limit;
                    let ready = &mut output.ready;
                    let retired = if ready.len() >= limit {
                        ready.pop_front()
                    } else {
                        None
                    };
                    ready.push_back(batch);
                    if let Some(Batch {
                        result: Ok((_, frames, timings)),
                        ..
                    }) = &retired
                    {
                        output.skipped += frames.len() as u64;
                        for decoded in timings {
                            output
                                .skip_timing
                                .record(decoded.transport.map(|t| t.arrival).unwrap_or_default());
                        }
                    }
                    #[cfg(any(windows, target_os = "linux"))]
                    let notify = output
                        .frame_ready
                        .as_ref()
                        .filter(|_| output.ready.len() == 1)
                        .cloned();
                    drop(output);
                    signal.notify_one();
                    #[cfg(any(windows, target_os = "linux"))]
                    if let Some(notify) = notify {
                        notify();
                    }
                    // AVFrame unref can run native cleanup.
                    drop(retired);
                    if terminal {
                        // Keep native resources alive until the owner retires the GPU.
                        while !stopping.load(Ordering::Acquire) && ready_wake.recv().is_ok() {}
                        break;
                    }
                }
            })?;
        player.worker = Some(Worker {
            overlap,
            output,
            published,
            late_waits: Cell::new(0),
            stop,
            wake,
            thread: Some(thread),
        });
        Ok(player)
    }

    /// Install before connecting. Signal only the empty-to-nonempty transition,
    /// outside the producer lock. The callback must return without waiting for
    /// the owner. The regular decoder notification remains available as well.
    #[cfg(any(windows, target_os = "linux"))]
    pub fn set_event_waker(&mut self, wake: impl Fn() + Send + Sync + 'static) {
        self.owner.event_wake = true;
        if let Some(worker) = &self.worker {
            worker.output.lock().frame_ready = Some(Arc::new(wake));
        } else {
            self.receiver.state.lock().packet_ready = Some(Arc::new(wake));
        }
    }

    /// A producer may already have published when the owner drains its event
    /// queue. Never wait on a busy publication lock or strand queued work.
    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) fn has_work(&self) -> bool {
        match &self.worker {
            Some(worker) => !worker.output.0.try_lock().is_ok_and(|o| o.ready.is_empty()),
            None => !self
                .receiver
                .state
                .0
                .try_lock()
                .is_ok_and(|s| s.pending.is_empty()),
        }
    }

    /// Stop after the producer and presentation surface have retired. Keep
    /// servicing platform events during any in-flight codec call.
    pub fn shutdown_with_pump(mut self, mut pump: impl FnMut()) {
        self.owner.clear();
        if let Some(mut worker) = self.worker.take() {
            worker.stop();
            while worker.thread.as_ref().is_some_and(|t| !t.is_finished()) {
                pump();
                thread::sleep(std::time::Duration::from_millis(2));
            }
        }
    }
}

impl Worker {
    #[cfg(test)]
    pub(crate) fn simulate_start(&self, generation: u64) {
        self.output.lock().starting = Some(generation);
    }

    /// A publication between poll and wait must never cost a whole HID tick.
    /// Check under the publisher's lock, and return immediately on contention.
    pub(crate) fn wait_for_output(&self, timeout: Duration) {
        let Ok(output) = self.output.0.try_lock() else {
            return;
        };
        if !output.ready.is_empty() || output.starting.is_some() || timeout.is_zero() {
            return;
        }
        // Some Windows condition variables round a 4 ms timeout up to
        // a system tick (~16 ms). Keep using notifications on precise
        // timers, but stop missing HID deadlines on coarse ones.
        if self.coarse_timer() {
            drop(output);
            thread::sleep(timeout.min(Duration::from_millis(1)));
            return;
        }
        let start = Instant::now();
        drop(self.published.wait_timeout(output, timeout));
        if start.elapsed().saturating_sub(timeout) > Duration::from_millis(2) {
            self.late_waits.set(self.late_waits.get() + 1);
        } else {
            self.late_waits.set(0);
        }
    }

    pub(crate) fn coarse_timer(&self) -> bool {
        self.late_waits.get() >= 2
    }

    /// An early-prepare hint cannot satisfy a recovery request. Wait at most
    /// once, releasing the publication mutex, and never retry on contention.
    pub(crate) fn wait_for_successor(&self, deadline: Instant) -> Successor {
        let Ok(output) = self.output.0.try_lock() else {
            return Successor::Unavailable;
        };
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return Successor::Timeout;
        };
        if !output.ready.is_empty() {
            return Successor::Published;
        }
        if self.coarse_timer() {
            return Successor::Unavailable;
        }
        let Ok((output, result)) = self.published.wait_timeout(output, left) else {
            return Successor::Unavailable;
        };
        if result.timed_out() || Instant::now() > deadline {
            Successor::Timeout
        } else if output.ready.is_empty() {
            Successor::Unavailable
        } else {
            Successor::Published
        }
    }

    /// The longer diagnostic hold may begin before the decode-start hint.
    /// Only a completed, validated publication can spend the retained slot.
    /// Keep bursts and mismatches for the next normal owner snapshot.
    pub(crate) fn hold_for_successor(
        &self,
        deadline: Instant,
        valid: impl FnOnce(&Batch) -> bool,
    ) -> Result<Batch, Successor> {
        let Ok(mut output) = self.output.0.try_lock() else {
            return Err(Successor::Unavailable);
        };
        while output.ready.is_empty() {
            let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                return Err(Successor::Timeout);
            };
            if self.coarse_timer() {
                return Err(Successor::Unavailable);
            }
            // This releases the producer mutex. A hint or spurious wake
            // cannot restart the budget or stand in for a completed decode.
            let Ok((guard, wake)) = self.published.wait_timeout(output, left) else {
                return Err(Successor::Unavailable);
            };
            if wake.timed_out() {
                return Err(Successor::Timeout);
            }
            output = guard;
        }
        if output.ready.len() != 1 || !valid(&output.ready[0]) {
            return Err(Successor::Unavailable);
        }
        if Instant::now() >= deadline {
            return Err(Successor::Timeout);
        }
        Ok(output.ready.pop_front().unwrap())
    }

    pub(crate) fn set_limit(&self, limit: usize, overlap: bool) {
        // Keep already published frames on mode changes. The next poll
        // drains the snapshot and the active policy selects a picture.
        let mut output = self.output.lock();
        output.limit = limit;
        output.starting = None;
        self.overlap.store(overlap, Ordering::Relaxed);
    }

    pub(crate) fn poll(&self, starting: &mut Option<u64>) -> Result<[Option<Batch>; SLOTS], Error> {
        if self.thread.as_ref().is_some_and(|t| t.is_finished()) {
            return Err(Error::DecoderUnavailable);
        }
        // Never block the HID loop if the worker is publishing a picture.
        // Take a single snapshot so a second lock attempt cannot strand
        // the newest picture for a whole refresh. Stop at a decoder error.
        let mut output = self.output.0.try_lock().ok();
        *starting = output.as_mut().and_then(|o| o.starting.take());
        let mut failed = false;
        Ok(core::array::from_fn(|_| {
            if failed {
                return None;
            }
            let batch = output.as_mut()?.ready.pop_front()?;
            failed = batch.result.is_err();
            Some(batch)
        }))
    }
    pub(crate) fn skipped(&self) -> (u64, artemis_video::pacing::SkipTiming) {
        let out = self.output.lock();
        (out.skipped, out.skip_timing)
    }
    fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wake a decoder waiting for the next packet.
        let _ = self.wake.try_send(());
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(all(test, not(target_os = "horizon")))]
mod tests {
    use super::*;

    #[test]
    fn suspend_stops_an_idle_decoder_before_join_and_does_not_stop_its_successor() {
        let (_tx, rx) = crate::switch_channel(3).unwrap();
        let player = Player::threaded(rx, Options::default()).unwrap();
        let stop = player.stop_request();
        stop();
        stop();
        let worker = player.worker.as_ref().unwrap();
        assert!(worker.stop.load(Ordering::Acquire));
        player.shutdown_with_pump(|| {});
        let (_next_tx, rx) = crate::switch_channel(3).unwrap();
        let next = Player::threaded(rx, Options::default()).unwrap();
        stop();
        assert!(!next.worker.as_ref().unwrap().stop.load(Ordering::Acquire));
        next.shutdown_with_pump(|| {});
    }

    #[test]
    fn extreme_selects_the_new_picture_published_during_display_wait() {
        let bytes = include_bytes!("../../../decoder/tests/data/test.h264");
        let (tx, rx) = crate::switch_channel(3).unwrap();
        let mut player = Player::threaded(
            rx,
            Options {
                threads: 1,
                low_delay: false,
                ..Options::default()
            },
        )
        .unwrap();
        player.set_pacing(crate::telemetry::Pacing::Extreme, 60);
        assert!(tx.configure(artemis_stream::H264, 32, 24, 60));
        tx.begin();
        let worker = player.worker.as_ref().unwrap();
        let output = worker.output.clone();
        let signal = worker.published.clone();
        let published = || {
            let (guard, _) = signal
                .wait_timeout_while(output.lock(), Duration::from_secs(5), |o| {
                    o.ready.is_empty()
                })
                .unwrap();
            assert!(!guard.ready.is_empty());
        };
        assert!(tx.enqueue(1, true, 100, [&bytes[..486]].into_iter()));
        assert!(tx.enqueue(2, false, 300, [&bytes[486..575]].into_iter()));
        published();
        let newest = player
            .pump_prepared(|frame| {
                assert_eq!(frame.pts(), Some(100));
                assert!(tx.enqueue(3, false, 200, [&bytes[575..]].into_iter()));
                published();
                true
            })
            .unwrap()
            .unwrap();
        assert_eq!(newest.frame.pts(), Some(200));
        let q = player.metrics().snapshot.queue;
        assert_eq!((q.selected, q.skipped), (1, 1));
    }
}
