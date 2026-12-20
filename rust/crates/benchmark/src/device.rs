//! Switch device snapshots. Preserve unavailable readings separately from zero.
use crate::{normalize_wifi_signal, OperationMode, RuntimeMetadata};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Link {
    #[default]
    Unknown,
    Wifi(u8),
    Ethernet,
}

impl Link {
    pub fn label(self) -> String {
        match self {
            Self::Wifi(level) => format!("{} / 3", level.min(3)),
            Self::Ethernet => "LAN".into(),
            Self::Unknown => "-".into(),
        }
    }

    pub fn signal(self) -> f32 {
        match self {
            Self::Wifi(level) => normalize_wifi_signal(level.into()),
            _ => 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceReadings {
    pub operation_mode: OperationMode,
    pub battery_percent: Option<u8>,
    pub battery_charging_enabled: Option<bool>,
    pub cpu_clock_hz: u32,
    pub gpu_clock_hz: u32,
    pub memory_clock_hz: u32,
    pub link: Link,
}

impl DeviceReadings {
    /// Feed the same read-only sample to both benchmark exporters.
    pub fn runtime(self) -> RuntimeMetadata {
        RuntimeMetadata {
            battery_percent: self.battery_percent,
            battery_charging_enabled: self.battery_charging_enabled,
            cpu_clock_hz: self.cpu_clock_hz,
            gpu_clock_hz: self.gpu_clock_hz,
            memory_clock_hz: self.memory_clock_hz,
            ..RuntimeMetadata::switch(self.operation_mode)
        }
    }

    pub fn battery_label(self) -> String {
        let Some(level) = self.battery_percent else {
            return "-".into();
        };
        match self.battery_charging_enabled {
            Some(true) => format!("{level}% · Charging"),
            Some(false) => format!("{level}% · On battery"),
            None => format!("{level}%"),
        }
    }
}
