//! Device service calls run off the input path. Only Moonlight counters
//! require the connection owner. Neither read holds playback locks.
use super::{DeviceReadings, Metrics, RuntimeMetadata};
use crate::{Mutex, State};
use alloc::sync::Weak;
use core::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoundTrip {
    pub ms: u32,
    pub variance_ms: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NetworkReadings {
    pub round_trip: Option<RoundTrip>,
    pub pending_video_frames: Option<u32>,
    pub pending_audio_ms: Option<u32>,
}

/// Move one request to the connected Moonlight owner. Does not retain the
/// decoder, session, or queue. The generation prevents stale replies.
#[derive(Clone)]
pub struct Probe {
    state: Weak<Mutex<State>>,
    generation: u64,
}

/// A rendezvous channel cannot accumulate requests. If the worker is
/// starting or busy we keep the last reading and retry on the next tick.
pub struct DeviceSampler {
    requests: Option<std::sync::mpsc::SyncSender<Probe>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

// A weak charger can be attached while the battery drains under load.
// Keep a neutral label across identical readings until charge rises again.
#[derive(Default)]
struct ChargeTrend {
    previous: Option<u8>,
    falling: bool,
}

impl ChargeTrend {
    fn apply(&mut self, mut device: DeviceReadings) -> DeviceReadings {
        use artemis_benchmark::BatteryPower::{Charging, PluggedIn};
        if !matches!(device.battery_power, Charging | PluggedIn) {
            *self = Self::default();
        } else if let Some(level) = device.battery_percent {
            if let Some(old) = self.previous.replace(level) {
                if level != old {
                    self.falling = level < old;
                }
            }
            if self.falling {
                device.battery_power = PluggedIn;
            }
        }
        device
    }
}

#[test]
fn falling_charge_suppresses_stale_flag_until_recovery_or_reconnect() {
    use artemis_benchmark::BatteryPower::{Charging, OnBattery, PluggedIn};
    let mut trend = ChargeTrend::default();
    let mut read = |level, battery_power| {
        trend
            .apply(DeviceReadings {
                battery_power,
                battery_percent: Some(level),
                ..Default::default()
            })
            .battery_power
    };
    assert_eq!(read(65, Charging), Charging);
    assert_eq!(read(64, Charging), PluggedIn);
    assert_eq!(read(64, Charging), PluggedIn);
    assert_eq!(read(65, Charging), Charging);
    assert_eq!(read(64, Charging), PluggedIn);
    assert_eq!(read(63, OnBattery), OnBattery);
    assert_eq!(read(63, Charging), Charging);
}

impl DeviceSampler {
    pub fn start(read: impl Fn() -> DeviceReadings + Send + 'static) -> std::io::Result<Self> {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Probe>(0);
        let worker = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let mut trend = ChargeTrend::default();
                while let Ok(probe) = rx.recv() {
                    let device = trend.apply(read());
                    probe.update(None, Some(device));
                }
            })?;
        Ok(Self {
            requests: Some(tx),
            worker: Some(worker),
        })
    }

    pub fn request(&self, probe: &Probe) -> bool {
        self.requests
            .as_ref()
            .is_some_and(|tx| tx.try_send(probe.clone()).is_ok())
    }
}

impl DeviceSampler {
    /// Keep ownership on timeout so the platform can prevent module unload.
    pub fn finish(&mut self, deadline: std::time::Instant) -> bool {
        self.requests.take();
        while self.worker.as_ref().is_some_and(|w| !w.is_finished()) {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        true
    }
}
impl Drop for DeviceSampler {
    fn drop(&mut self) {
        drop(self.requests.take());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Probe {
    /// Also supports injected platform measurements for non-Switch clients.
    pub fn publish(self, network: NetworkReadings, device: Option<DeviceReadings>) -> bool {
        self.update(Some(network), device)
    }

    fn update(self, network: Option<NetworkReadings>, device: Option<DeviceReadings>) -> bool {
        let Some(state) = self.state.upgrade() else {
            return false;
        };
        let mut state = state.lock();
        if !state.running || state.generation != self.generation {
            return false;
        }
        let metrics = &mut state.telemetry.metrics;
        if network.is_some() {
            metrics.network = network;
        }
        if device.is_some() {
            metrics.device = device;
        }
        true
    }
}

#[cfg(feature = "ffmpeg")]
impl crate::Player {
    /// Request at most one update per second while the stream is running.
    /// Send with the same nonblocking command queue as controller input.
    pub fn diagnostic_probe(&self) -> Option<Probe> {
        let mut state = self.receiver.state.lock();
        if !state.running {
            return None;
        }
        let now = state.telemetry.epoch.elapsed();
        let previous = &mut state.telemetry.last_probe;
        if previous.is_some_and(|last| now.saturating_sub(last).as_secs() < 1) {
            return None;
        }
        *previous = Some(now);
        Some(Probe {
            state: alloc::sync::Arc::downgrade(&self.receiver.state),
            generation: state.generation,
        })
    }

    /// Forward Event::Status from the connection's event drain.
    pub fn connection_status(&self, status: i32) {
        let mut state = self.receiver.state.lock();
        state.telemetry.metrics.connection_poor = match status {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        };
    }
}

impl Metrics {
    /// Build the runtime argument to Report::new from the most recent reading.
    pub fn runtime(&self) -> RuntimeMetadata {
        self.device.map(DeviceReadings::runtime).unwrap_or_else(|| {
            #[cfg(all(target_os = "horizon", target_arch = "aarch64"))]
            {
                RuntimeMetadata::switch(artemis_benchmark::OperationMode::Unknown)
            }
            #[cfg(not(all(target_os = "horizon", target_arch = "aarch64")))]
            {
                RuntimeMetadata::default()
            }
        })
    }

    #[cfg(feature = "ffmpeg")]
    pub(super) fn annotate(&self, status: &mut super::LiteStatus) {
        use core::fmt::Write;
        if let Some(rtt) = self.network.and_then(|n| n.round_trip) {
            let _ = write!(status.network, " · {} ms", rtt.ms);
        }
        if self.connection_poor == Some(true) {
            status.healthy = false;
        }
    }

    pub(super) fn write_diagnostics(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, " loss={:.2}%", self.frame_loss_percent)?;
        if let Some(poor) = self.connection_poor {
            write!(f, " link_poor={poor}")?;
        }
        if self.queued_loss_warnings > 0 {
            write!(f, " queued_loss={}", self.queued_loss_warnings)?;
        }
        if let Some(network) = self.network {
            if let Some(rtt) = network.round_trip {
                write!(f, " rtt={}ms rttvar={}ms", rtt.ms, rtt.variance_ms)?;
            }
            if let Some(frames) = network.pending_video_frames {
                write!(f, " video_pending={frames}")?;
            }
            if let Some(ms) = network.pending_audio_ms {
                write!(f, " audio_pending={ms}ms")?;
            }
        }
        if let Some(device) = self.device {
            write!(
                f,
                " mode={} link={} cpu_hz={} gpu_hz={} mem_hz={}",
                device.operation_mode.label(),
                device.link.label(),
                device.cpu_clock_hz,
                device.gpu_clock_hz,
                device.memory_clock_hz
            )?;
            if let Some(percent) = device.battery_percent {
                write!(f, " battery={percent}%")?;
            }
            if let Some(enabled) = device.battery_charging_enabled {
                write!(f, " charging_enabled={enabled}")?;
            }
        }
        Ok(())
    }
}

#[cfg(any(test, all(target_os = "horizon", target_arch = "aarch64")))]
mod native;

#[cfg(all(target_os = "horizon", target_arch = "aarch64"))]
pub use native::capture_device;
