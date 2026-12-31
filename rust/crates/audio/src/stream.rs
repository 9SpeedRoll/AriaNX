//! Session adapter for artemis_stream. One adapter and control per launch.
//! No audio device or decoder crosses a thread boundary.
use crate::{Decoder, Diagnostics, Error, OpusConfig, Renderer, Result, Sink};
use alloc::{boxed::Box, sync::Arc, vec::Vec};
use artemis_stream::{AudioRenderer, OpusConfig as Negotiated, STEREO, SURROUND_51};
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::{
    sync::{
        mpsc::{self, SyncSender, TrySendError},
        Mutex, MutexGuard,
    },
    thread::{Builder, JoinHandle},
    time::Instant,
};

const DISCONNECTED: Error = Error::Device("Audio worker disconnected");
const MAX_PACKET: usize = 65535;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioStatus {
    Waiting,
    Ready,
    Playing,
    Stopped,
    /// Terminal. The UI should ask the stream owner to end the session.
    Failed(Error),
}

struct Shared {
    volume: AtomicU16,
    stopping: AtomicBool,
    status: Mutex<AudioStatus>,
    diagnostics: Mutex<Diagnostics>,
    rejected: AtomicU64,
}

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|e| e.into_inner())
}

/// Cloneable UI handle. Keeping a handle does not keep the worker alive.
#[derive(Clone)]
pub struct AudioControl(Arc<Shared>);

impl AudioControl {
    pub fn set_volume(&self, percent: u16) {
        self.0.volume.store(percent.min(500), Ordering::Relaxed);
    }
    pub fn volume(&self) -> u16 {
        self.0.volume.load(Ordering::Relaxed)
    }
    pub fn status(&self) -> AudioStatus {
        lock(&self.0.status).clone()
    }
    /// Stop accepting audio and discard queued packets. The stream owner
    /// retains responsibility for closing the channel and joining the worker.
    pub fn request_stop(&self) {
        self.0.stopping.store(true, Ordering::Release);
    }
    pub fn shutdown_requested(&self) -> bool {
        matches!(self.status(), AudioStatus::Failed(_))
    }
    /// Cumulative counters, including packets refused by the bounded queue.
    pub fn diagnostics(&self) -> Diagnostics {
        let mut stats = *lock(&self.0.diagnostics);
        stats.drops += self.0.rejected.load(Ordering::Relaxed);
        stats
    }
    fn fail(&self, error: Error) {
        self.0.stopping.store(true, Ordering::Release);
        let mut status = lock(&self.0.status);
        if !matches!(*status, AudioStatus::Failed(_)) {
            *status = AudioStatus::Failed(error);
        }
    }
}

struct Packet {
    arrival: Instant,
    data: Vec<u8>,
}

trait Playback {
    fn play(&mut self, packet: Packet, epoch: Instant, control: &AudioControl) -> Result<()>;
}

impl<D: Decoder, S: Sink> Playback for Renderer<D, S> {
    fn play(&mut self, packet: Packet, epoch: Instant, control: &AudioControl) -> Result<()> {
        self.set_volume(control.volume());
        let now = packet.arrival.saturating_duration_since(epoch).as_millis() as u64;
        // The stream callback reports no upstream duration. Measure residence
        // in our own queue, preserving the SDL late-packet policy.
        let pending = packet.arrival.elapsed().as_millis().min(u32::MAX as u128) as u32;
        let result = self.submit_inner(&packet.data, now, pending, true);
        *lock(&control.0.diagnostics) = self.stats;
        // Bad Opus packets are recoverable. A failed device cannot be reused.
        if self.failed {
            result?;
        }
        Ok(())
    }
}

type Open = Box<dyn FnOnce(OpusConfig) -> Result<Box<dyn Playback>> + Send>;

struct Session {
    open: Option<Open>,
    sender: Option<SyncSender<Packet>>,
    worker: Option<JoinHandle<()>>,
    playing: bool,
}

/// Pass this value directly to Stream::connect or Startup::connect.
pub struct StreamAudio {
    session: Mutex<Session>,
    control: AudioControl,
}

fn negotiated(configuration: u32, opus: Negotiated) -> Result<OpusConfig> {
    let channels = match (configuration, opus.channel_count) {
        (STEREO, 2) => 2,
        (SURROUND_51, 6) => 6,
        _ => return Err(Error::InvalidConfig),
    };
    let config = OpusConfig {
        sample_rate: opus
            .sample_rate
            .try_into()
            .map_err(|_| Error::InvalidConfig)?,
        samples_per_frame: opus
            .samples_per_frame
            .try_into()
            .map_err(|_| Error::InvalidConfig)?,
        streams: opus.streams.try_into().map_err(|_| Error::InvalidConfig)?,
        coupled_streams: opus
            .coupled_streams
            .try_into()
            .map_err(|_| Error::InvalidConfig)?,
        mapping: opus.mapping[..channels].to_vec(),
    };
    config.validate()?;
    Ok(config)
}

impl StreamAudio {
    /// Create the decoder and sink on the playback thread after negotiation.
    /// Only the factory needs to be Send. The devices may be thread-affine.
    pub fn new<D, S, F>(volume: u16, open: F) -> (Self, AudioControl)
    where
        D: Decoder + 'static,
        S: Sink + 'static,
        F: FnOnce(OpusConfig) -> Result<(D, S)> + Send + 'static,
    {
        let control = AudioControl(Arc::new(Shared {
            volume: AtomicU16::new(volume.min(500)),
            stopping: AtomicBool::new(false),
            status: Mutex::new(AudioStatus::Waiting),
            diagnostics: Mutex::new(Diagnostics::default()),
            rejected: AtomicU64::new(0),
        }));
        let open: Open = Box::new(move |config| {
            let (decoder, sink) = open(config.clone())?;
            if decoder.config() != &config {
                return Err(Error::InvalidConfig);
            }
            Ok(Box::new(Renderer::new(decoder, sink)?))
        });
        let session = Mutex::new(Session {
            open: Some(open),
            sender: None,
            worker: None,
            playing: false,
        });
        (
            Self {
                session,
                control: control.clone(),
            },
            control,
        )
    }

    #[cfg(all(feature = "opus", any(feature = "sdl2", feature = "sdl3")))]
    pub fn sdl(volume: u16) -> (Self, AudioControl) {
        Self::new(volume, |config| {
            let channels = config.channels();
            let samples = config.samples_per_frame;
            Ok((
                crate::opus::OpusDecoder::new(config)?,
                crate::sdl::SdlSink::open(channels, samples)?,
            ))
        })
    }

    #[cfg(all(switch, feature = "opus", feature = "audren"))]
    pub fn audren(volume: u16) -> (Self, AudioControl) {
        Self::new(volume, |config| {
            Ok((
                crate::opus::OpusDecoder::new(config)?,
                crate::audren::AudrenSink::open()?,
            ))
        })
    }

    fn launch(&self, session: &mut Session, open: Open, config: OpusConfig) -> Result<()> {
        // Up to 30 ms at negotiated packet duration, at least one packet.
        let (sender, rx) = mpsc::sync_channel((1440 / config.samples_per_frame).max(1));
        let (ready, init) = mpsc::sync_channel(1);
        let control = self.control.clone();
        let worker = Builder::new()
            .name("artemis-audio".into())
            .spawn(move || {
                let mut playback = match open(config) {
                    Ok(value) => value,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                let epoch = Instant::now();
                if ready.send(Ok(())).is_err() {
                    return;
                }
                while let Ok(packet) = rx.recv() {
                    if control.0.stopping.load(Ordering::Acquire) {
                        break;
                    }
                    if let Err(error) = playback.play(packet, epoch, &control) {
                        control.fail(error);
                        break;
                    }
                }
            })
            .map_err(|_| Error::Device("Could not start audio worker"))?;
        if let Err(error) = init.recv().unwrap_or(Err(DISCONNECTED)) {
            drop(sender);
            let _ = worker.join();
            return Err(error);
        }
        session.sender = Some(sender);
        session.worker = Some(worker);
        *lock(&self.control.0.status) = AudioStatus::Ready;
        Ok(())
    }

    fn shutdown(&self) {
        self.control.request_stop();
        let mut session = lock(&self.session);
        session.playing = false;
        session.open.take();
        session.sender.take();
        if let Some(worker) = session.worker.take() {
            if worker.join().is_err() {
                self.control.fail(DISCONNECTED);
            }
        }
        let mut status = lock(&self.control.0.status);
        if !matches!(*status, AudioStatus::Failed(_)) {
            *status = AudioStatus::Stopped;
        }
    }
}

impl AudioRenderer for StreamAudio {
    fn capabilities(&self) -> u32 {
        // CAPABILITY_DIRECT_SUBMIT. The callback only copies and tries to queue.
        u32::from(!cfg!(switch))
    }

    fn init(&self, configuration: u32, opus: Negotiated) -> i32 {
        if self.control.0.stopping.load(Ordering::Acquire) {
            return -1;
        }
        let mut session = lock(&self.session);
        let Some(open) = session.open.take() else {
            return -1;
        };
        let result = negotiated(configuration, opus)
            .and_then(|config| self.launch(&mut session, open, config));
        match result {
            Ok(()) => 0,
            Err(error) => {
                self.control.fail(error);
                -1
            }
        }
    }

    fn start(&self) {
        let mut session = lock(&self.session);
        let mut status = lock(&self.control.0.status);
        if *status == AudioStatus::Ready && !self.control.0.stopping.load(Ordering::Acquire) {
            session.playing = true;
            *status = AudioStatus::Playing;
        }
    }

    fn play(&self, packet: Option<&[u8]>) {
        if self.control.0.stopping.load(Ordering::Acquire) {
            return;
        }
        let session = lock(&self.session);
        if !session.playing {
            return;
        }
        let Some(sender) = &session.sender else {
            return;
        };
        let data = packet.unwrap_or_default();
        if data.len() > MAX_PACKET {
            self.control.0.rejected.fetch_add(1, Ordering::Relaxed);
            return;
        }
        match sender.try_send(Packet {
            arrival: Instant::now(),
            data: data.to_vec(),
        }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.control.0.rejected.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Disconnected(_)) => self.control.fail(DISCONNECTED),
        }
    }
    fn stop(&self) {
        self.shutdown();
    }
    fn cleanup(&self) {
        self.shutdown();
    }
}
impl Drop for StreamAudio {
    fn drop(&mut self) {
        self.shutdown();
    }
}
