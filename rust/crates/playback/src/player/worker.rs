//! Decode away from HID and presentation. Neither Moonlight callbacks nor
//! the presentation thread wait for FFmpeg or a free output slot.
use super::{Backend, Error, Options, Player, Receiver};
use crate::telemetry::Decoded;
use crate::Mutex;
use alloc::{collections::VecDeque, sync::Arc, vec::Vec};
use artemis_decoder::{ffmpeg::TransferFrame, Config};
use core::{
    marker::PhantomData,
    sync::atomic::{AtomicBool, Ordering},
};
use std::{sync::mpsc, thread};

// One picture to present plus the maximum two-picture adaptive target.
// Bound retained GPU surfaces independently of the compressed burst queue.
pub(crate) const SLOTS: usize = 3;

struct Output {
    limit: usize,
    ready: VecDeque<Batch>,
    skipped: u64,
}

pub(crate) struct Batch {
    pub generation: u64,
    pub config: Config,
    pub result: Result<(Backend, Vec<TransferFrame>, Vec<Decoded>), Error>,
}

pub(crate) struct Worker {
    output: Arc<Mutex<Output>>,
    stop: Arc<AtomicBool>,
    wake: mpsc::SyncSender<()>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Player {
    /// Scheduled playback only. Construct, drive and destroy the decoder on
    /// the worker. The calling thread retains display and pacing ownership.
    pub fn threaded(receiver: Receiver, options: Options) -> std::io::Result<Self> {
        Self::threaded_with_setup(receiver, options, || {})
    }

    /// Apply platform scheduling hints on the new thread before opening FFmpeg.
    pub fn threaded_with_setup(
        receiver: Receiver,
        options: Options,
        setup: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<Self> {
        let mut player = Self::new(receiver, options);
        let state = player.receiver.state.clone();
        let (wake, ready) = mpsc::sync_channel(1);
        let output = Arc::new(Mutex::new(Output {
            limit: SLOTS,
            ready: VecDeque::with_capacity(SLOTS),
            skipped: 0,
        }));
        let results = output.clone();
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
                        if ready.recv().is_err() {
                            break;
                        }
                        continue;
                    };
                    let generation = packet.generation;
                    let config = packet.config;
                    let frames = decoder.decode_packet(packet, |frames, _| {
                        frames.into_iter().map(TransferFrame::new).collect()
                    });
                    let batch = match frames {
                        Ok(frames) if frames.is_empty() => continue,
                        Ok(frames) => {
                            let Some(backend) = decoder.backend() else {
                                continue;
                            };
                            Batch {
                                generation,
                                config,
                                result: Ok((
                                    backend,
                                    frames,
                                    core::mem::take(&mut decoder.owner.batch),
                                )),
                            }
                        }
                        // complete() already invalidated the failing generation.
                        Err(error) => Batch {
                            generation: generation.wrapping_add(1),
                            config,
                            result: Err(error),
                        },
                    };
                    // Never stall decode behind presentation. Drop an old
                    // decoded picture instead of breaking the prediction
                    // chain by filling the compressed queue. Keep a current
                    // error until the owner observes it or a reset supersedes it.
                    let mut output = results.lock();
                    let limit = output.limit;
                    let ready = &mut output.ready;
                    let retired = if ready.len() >= limit {
                        let keep_first =
                            ready[0].result.is_err() && ready[0].generation == batch.generation;
                        ready.remove(usize::from(keep_first))
                    } else {
                        None
                    };
                    ready.push_back(batch);
                    if let Some(Batch {
                        result: Ok((_, frames, _)),
                        ..
                    }) = &retired
                    {
                        output.skipped += frames.len() as u64;
                    }
                    drop(output);
                    // AVFrame unref can run native cleanup.
                    drop(retired);
                }
            })?;
        player.worker = Some(Worker {
            output,
            stop,
            wake,
            thread: Some(thread),
        });
        Ok(player)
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
    pub(crate) fn set_limit(&self, limit: usize) {
        // Keep already published frames on mode changes. The next poll
        // drains the snapshot and low-latency pacing selects the newest.
        self.output.lock().limit = limit;
    }

    pub(crate) fn poll(&self) -> Result<[Option<Batch>; SLOTS], Error> {
        if self.thread.as_ref().is_some_and(|t| t.is_finished()) {
            return Err(Error::DecoderUnavailable);
        }
        // Never block the HID loop if the worker is publishing a picture.
        // Take a single snapshot so a second lock attempt cannot strand
        // the newest picture for a whole refresh. Stop at a decoder error.
        let mut output = self.output.0.try_lock().ok();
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
    pub(crate) fn skipped(&self) -> u64 {
        self.output.lock().skipped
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
