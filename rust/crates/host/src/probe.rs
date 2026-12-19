//! Optional identification for generic GameStream endpoints. These requests
//! never require a client certificate and must not carry pairing credentials.
use crate::{HostKind, Request, Route, ServerInfo};
use alloc::string::String;

const MAX_PROBE_BYTES: usize = 64 * 1024;

pub const PUNKTFUNK_GAMESTREAM_REQUIRED: &str =
    "Punktfunk detected, but its Moonlight/GameStream compatibility plane is disabled. Enable GameStream on the host, then reconnect.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostIdentity {
    pub kind: HostKind,
    pub version: String,
}

impl HostKind {
    pub fn product(self) -> &'static str {
        match self {
            Self::Sunshine => "Sunshine-compatible",
            Self::Apollo => "Apollo",
            Self::Vibeshine => "Vibeshine",
            Self::Punktfunk => "Punktfunk",
            Self::Vibepollo => "Vibepollo",
            Self::Polaris => "Polaris",
            Self::SolarFlare => "Solar Flare",
            Self::FoundationSunshine => "Foundation Sunshine",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityProbe {
    VibeshineWeb,
    PunktfunkHealth,
}

impl ServerInfo {
    /// Try in order, stopping on the first positive identification. Do not
    /// replace explicit version branding with weaker web UI hints. Permission
    /// inference alone is weaker than a positive web identity.
    pub fn identity_probes(&self, route: Route) -> &'static [IdentityProbe] {
        use IdentityProbe::*;
        if route != Route::Direct
            || !matches!(self.kind, HostKind::Sunshine | HostKind::Apollo)
            || HostKind::from_versions([&self.app_version, &self.gfe_version, &self.gs_version])
                != HostKind::Sunshine
        {
            return &[];
        }
        if self.virtual_display_capable {
            &[VibeshineWeb, PunktfunkHealth]
        } else {
            &[PunktfunkHealth]
        }
    }
}

impl IdentityProbe {
    pub fn port(self) -> u16 {
        match self {
            Self::VibeshineWeb => HostKind::Vibeshine,
            Self::PunktfunkHealth => HostKind::Punktfunk,
        }
        .web_console_port()
    }

    pub fn request(self) -> Request {
        Request {
            https: true,
            path: match self {
                Self::VibeshineWeb => "/",
                Self::PunktfunkHealth => "/api/v1/health",
            }
            .into(),
            timeout_ms: 750,
            connect_timeout_ms: Some(350),
            max_response_bytes: MAX_PROBE_BYTES,
            body: None,
        }
    }

    /// Probes are best effort. A timeout, non-200 status, or unrelated page
    /// must not prevent GameStream discovery or pairing.
    pub fn parse(self, status: u16, body: &[u8]) -> Option<HostIdentity> {
        if status != 200 || body.len() > MAX_PROBE_BYTES {
            return None;
        }
        match self {
            Self::VibeshineWeb => {
                let html = core::str::from_utf8(body).ok()?.to_ascii_lowercase();
                [
                    "<title>vibeshine</title>",
                    r#"content="vibeshine""#,
                    "content='vibeshine'",
                ]
                .iter()
                .any(|marker| html.contains(marker))
                .then(|| HostIdentity {
                    kind: HostKind::Vibeshine,
                    version: String::new(),
                })
            }
            Self::PunktfunkHealth => {
                let object: serde_json::Value = serde_json::from_slice(body).ok()?;
                let status = object.get("status")?.as_str()?;
                let version = object.get("version")?.as_str()?;
                object.get("abi_version")?.as_u64()?;
                if !status.eq_ignore_ascii_case("ok")
                    || version.trim().is_empty()
                    || version.chars().any(char::is_control)
                {
                    return None;
                }
                Some(HostIdentity {
                    kind: HostKind::Punktfunk,
                    version: version.into(),
                })
            }
        }
    }
}
