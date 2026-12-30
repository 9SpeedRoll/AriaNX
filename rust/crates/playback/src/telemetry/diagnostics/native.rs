use super::{DeviceReadings, NetworkReadings, RoundTrip};
use artemis_benchmark::{BatteryPower, Link, OperationMode};

// Mirrors rust/switch/telemetry.c. Integers only, including optional booleans.
#[repr(C)]
#[derive(Default)]
struct Device {
    mode: u32,
    battery: u32,
    charging_enabled: u32,
    cpu_hz: u32,
    gpu_hz: u32,
    memory_hz: u32,
    link: u32,
    signal: u32,
    charger_type: u32,
    charging: u32,
    wifi_rssi_dbm: i32,
}

#[repr(C)]
#[derive(Default)]
struct Network {
    has_rtt: u32,
    rtt_ms: u32,
    variance_ms: u32,
    video_frames: i32,
    audio_ms: i32,
}

const _: () = assert!(core::mem::size_of::<Device>() == 44);
const _: () = assert!(core::mem::size_of::<Network>() == 20);

impl From<Device> for DeviceReadings {
    fn from(raw: Device) -> Self {
        Self {
            operation_mode: match raw.mode {
                1 => OperationMode::Handheld,
                2 => OperationMode::Docked,
                _ => OperationMode::Unknown,
            },
            battery_percent: u8::try_from(raw.battery).ok().filter(|v| *v <= 100),
            // libnx PsmChargerType. An unplugged Switch may still allow charging.
            battery_power: match (raw.charger_type, raw.charging) {
                (0, _) => BatteryPower::OnBattery,
                (1 | 2, 1) if raw.charging_enabled == 1 => BatteryPower::Charging,
                (1 | 2, _) => BatteryPower::PluggedIn,
                _ => BatteryPower::Unknown,
            },
            battery_charging_enabled: match raw.charging_enabled {
                0 => Some(false),
                1 => Some(true),
                _ => None,
            },
            cpu_clock_hz: raw.cpu_hz,
            gpu_clock_hz: raw.gpu_hz,
            memory_clock_hz: raw.memory_hz,
            wifi_rssi_dbm: i8::try_from(raw.wifi_rssi_dbm)
                .ok()
                .filter(|dbm| raw.link == 1 && (-126..=-1).contains(dbm)),
            link: match raw.link {
                1 => Link::Wifi(raw.signal.min(3) as u8),
                2 => Link::Ethernet,
                _ => Link::Unknown,
            },
        }
    }
}

impl From<Network> for NetworkReadings {
    fn from(raw: Network) -> Self {
        Self {
            round_trip: (raw.has_rtt == 1).then_some(RoundTrip {
                ms: raw.rtt_ms,
                variance_ms: raw.variance_ms,
            }),
            pending_video_frames: raw.video_frames.try_into().ok(),
            pending_audio_ms: raw.audio_ms.try_into().ok(),
        }
    }
}

#[cfg(all(target_os = "horizon", target_arch = "aarch64"))]
#[allow(unsafe_code)]
mod switch {
    use super::{Device, DeviceReadings, Network};
    use artemis_stream::Stream;

    extern "C" {
        fn artemis_network_stats(out: *mut Network);
        fn artemis_device_stats(out: *mut Device);
    }

    /// Synchronous service reads, useful for a fresh benchmark export.
    pub fn capture_device() -> DeviceReadings {
        let mut raw = Device::default();
        // SAFETY: writable repr(C) storage for the entire synchronous call.
        unsafe { artemis_device_stats(&mut raw) };
        raw.into()
    }

    impl super::super::Probe {
        /// Call only on the connection owner. Borrowing the !Send Stream
        /// keeps LiStopConnection serialized after all native reads.
        pub fn capture_network(self, _stream: &Stream) {
            let mut raw = Network::default();
            // SAFETY: the connected Stream is borrowed for this call, and
            // the native function only writes to this repr(C) value.
            unsafe { artemis_network_stats(&mut raw) };
            self.publish(raw.into(), None);
        }
    }
}

#[cfg(all(target_os = "horizon", target_arch = "aarch64"))]
pub use switch::capture_device;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rssi_requires_wifi_and_a_valid_signed_reading() {
        for (link, dbm, expected) in [
            (1, -63, Some(-63)),
            (1, 0, None),
            (1, -127, None),
            (1, 193, None),
            (2, -63, None),
            (0, -63, None),
        ] {
            let sample = DeviceReadings::from(Device {
                link,
                wifi_rssi_dbm: dbm,
                ..Device::default()
            });
            assert_eq!(sample.wifi_rssi_dbm, expected);
        }
    }

    #[test]
    fn stale_charging_flag_cannot_override_disabled_or_unknown_charging() {
        for charging_enabled in [0, u32::MAX] {
            let sample = DeviceReadings::from(Device {
                battery: 63,
                charging_enabled,
                charger_type: 2,
                charging: 1,
                ..Device::default()
            });
            assert_eq!(sample.battery_power, BatteryPower::PluggedIn);
        }
    }

    #[test]
    fn charging_requires_a_supported_attached_charger_and_active_charge() {
        for (charger_type, charging, expected) in [
            (0, 1, "63% · On battery"),
            (0, 0, "63% · On battery"),
            (1, 1, "63% · Charging"),
            (2, 1, "63% · Charging"),
            (1, 0, "63% · Plugged in"),
            (1, u32::MAX, "63% · Plugged in"),
            (3, 1, "63%"),
            (u32::MAX, 1, "63%"),
        ] {
            let sample = DeviceReadings::from(Device {
                battery: 63,
                charging_enabled: 1,
                charger_type,
                charging,
                ..Device::default()
            });
            assert_eq!(sample.battery_label(), expected);
            assert_eq!(sample.runtime().battery_charging_enabled, Some(true));
            assert_eq!(sample.runtime().battery_power, sample.battery_power);
        }
    }

    #[test]
    fn unavailable_services_are_not_zero_readings() {
        let missing: DeviceReadings = Device {
            battery: u32::MAX,
            charging_enabled: u32::MAX,
            charger_type: u32::MAX,
            charging: u32::MAX,
            ..Device::default()
        }
        .into();
        assert_eq!(missing, DeviceReadings::default());
        let actual: DeviceReadings = Device {
            mode: 1,
            link: 1,
            signal: 8,
            ..Device::default()
        }
        .into();
        assert_eq!(actual.battery_percent, Some(0));
        assert_eq!(actual.battery_charging_enabled, Some(false));
        assert_eq!(actual.link, Link::Wifi(3));
        let net: NetworkReadings = Network {
            video_frames: -1,
            audio_ms: -1,
            ..Network::default()
        }
        .into();
        assert_eq!(net, NetworkReadings::default());
        let net: NetworkReadings = Network {
            has_rtt: 1,
            ..Network::default()
        }
        .into();
        assert_eq!(net.round_trip.unwrap().ms, 0);
        assert_eq!(net.pending_audio_ms, Some(0));
    }
}
