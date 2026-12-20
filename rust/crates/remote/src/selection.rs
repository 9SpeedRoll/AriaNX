/// The on-disk ID is deliberately independent of the settings menu order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(i32)]
pub enum ProviderId {
    #[default]
    Off = 0,
    WireGuard = 1,
    NetBird = 2,
    // 3 was used by an unreleased build and must never enable a provider.
    Tailscale = 4,
}

impl ProviderId {
    pub fn from_stored(value: i32) -> Self {
        match value {
            1 => Self::WireGuard,
            2 => Self::NetBird,
            4 => Self::Tailscale,
            _ => Self::Off,
        }
    }

    /// Only use for the temporary vpn selector. Its ambiguous 2 stays off.
    pub fn from_legacy_vpn(value: i32) -> Self {
        match value {
            0 => Self::WireGuard,
            1 => Self::NetBird,
            _ => Self::Off,
        }
    }

    pub fn from_selector(index: i32) -> Self {
        match index {
            1 => Self::WireGuard,
            2 => Self::NetBird,
            3 => Self::Tailscale,
            _ => Self::Off,
        }
    }

    pub fn selector_index(self) -> i32 {
        if self == Self::Tailscale {
            3
        } else {
            self as i32
        }
    }

    pub fn runtime_id(self) -> &'static str {
        match self {
            Self::Off => "",
            Self::WireGuard => "wireguard",
            Self::NetBird => "netbird",
            Self::Tailscale => "tailscale",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::WireGuard => "WireGuard",
            Self::NetBird => "NetBird",
            Self::Tailscale => "Tailscale",
        }
    }

    pub fn settings_visible(self, section: Self) -> bool {
        self != Self::Off && self == section
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
    pub provider: ProviderId,
    pub wireguard_enabled: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum TunnelStatus {
    #[default]
    Disabled,
    Stopped,
    MissingProvider,
    Unavailable,
    Starting,
    Running,
    Error(String),
}
