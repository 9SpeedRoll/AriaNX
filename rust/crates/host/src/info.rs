use crate::{
    xml::{field, required, response, text},
    Error,
};
use alloc::{string::String, vec::Vec};

pub const DEFAULT_HTTPS_PORT: u16 = 47984;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    Sunshine,
    Apollo,
    Vibeshine,
    Punktfunk,
    Vibepollo,
    Polaris,
    SolarFlare,
    FoundationSunshine,
}

impl HostKind {
    pub fn apollo_family(self) -> bool {
        matches!(self, Self::Apollo | Self::Vibepollo)
    }

    pub fn web_console_port(self) -> u16 {
        if self == Self::Punktfunk {
            47992
        } else {
            47990
        }
    }

    pub(crate) fn from_versions<const N: usize>(versions: [&str; N]) -> Self {
        let versions = versions.map(str::to_ascii_lowercase);
        for (marker, kind) in [
            ("vibeshine", Self::Vibeshine),
            ("punktfunk", Self::Punktfunk),
            ("vibepollo", Self::Vibepollo),
            ("apollo", Self::Apollo),
            ("polaris", Self::Polaris),
            ("solar-flare", Self::SolarFlare),
            ("solarflare", Self::SolarFlare),
            ("foundation", Self::FoundationSunshine),
            ("alkaloid", Self::FoundationSunshine),
        ] {
            if versions.iter().any(|v| v.contains(marker)) {
                return kind;
            }
        }
        Self::Sunshine
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerInfo {
    pub kind: HostKind,
    pub hostname: String,
    /// Optional server identifier, independent of the client's uniqueid.
    pub unique_id: String,
    /// The wire fields used to recover a lost final pairing reply have no
    /// duplicates or malformed port. This alone is not proof of pairing.
    pub pairing_fields_unambiguous: bool,
    pub app_version: String,
    pub major_version: u32,
    pub gs_version: String,
    pub gfe_version: String,
    pub gpu_type: String,
    pub mac: String,
    pub paired: bool,
    /// Advertised independently of whether this client has paired.
    pub bandwidth_probe_version: Option<u32>,
    pub current_game: i32,
    pub current_game_uuid: String,
    pub codec_mask: u32,
    /// Rubylight v1 loss reports and the matching launch parameter.
    pub fec_control_v1: bool,
    /// Remote HTTPS port. Dial Route::https_port(https_port) through a relay.
    pub https_port: u16,
    pub virtual_display_capable: bool,
    pub virtual_display_driver_ready: bool,
    pub permission: Option<u32>,
    pub server_commands: Vec<String>,
}

impl ServerInfo {
    pub fn is_sunshine(&self) -> bool {
        self.app_version.split('.').nth(3).is_some_and(|n| {
            n.starts_with('-')
                && n[1..]
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .any(|ch| ch != '0')
        })
    }

    pub fn extended_launch(&self) -> bool {
        self.virtual_display_capable
            || self.kind.apollo_family()
            || self.kind == HostKind::Vibeshine
    }

    pub fn supports_bandwidth_probe(&self) -> bool {
        self.bandwidth_probe_version.is_some_and(|v| v >= 1)
    }

    pub fn supports_input_only(&self) -> bool {
        self.kind.apollo_family() && !self.current_game_uuid.is_empty()
    }

    /// Apollo crypto::PERM::input_mouse and input_touch. Treat absence
    /// as unknown and only surface an explicit restriction on a paired host.
    pub fn denies_pointer_input(&self, native_touch: bool) -> bool {
        let grant = if native_touch { 0x0200 } else { 0x0800 };
        self.paired
            && self.kind.apollo_family()
            && self.permission.is_some_and(|bits| bits & grant == 0)
    }

    pub fn can_send_commands(&self) -> bool {
        self.kind.apollo_family()
            && !self.server_commands.is_empty()
            && self.permission.is_none_or(|bits| bits & 0x0010_0000 != 0)
    }

    pub fn can_read_clipboard(&self) -> bool {
        self.kind.apollo_family() && self.permission.is_some_and(|bits| bits & 0x0002_0000 != 0)
    }

    pub fn can_write_clipboard(&self) -> bool {
        self.kind.apollo_family() && self.permission.is_some_and(|bits| bits & 0x0001_0000 != 0)
    }

    /// Advisory encode support. H.264 is always available.
    pub fn codecs(&self) -> Codecs {
        Codecs {
            hevc: self.codec_mask & 0x100 != 0,
            hevc_main10: self.codec_mask & 0x200 != 0,
            av1: self.codec_mask & 0x10000 != 0,
            av1_main10: self.codec_mask & 0x20000 != 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Codecs {
    pub hevc: bool,
    pub hevc_main10: bool,
    pub av1: bool,
    pub av1_main10: bool,
}

// Invalid optional metadata disables only the speed test.
fn bandwidth_probe_version(root: roxmltree::Node<'_, '_>) -> Option<u32> {
    let mut fields = root
        .children()
        .filter(|n| n.has_tag_name("BandwidthProbeVersion"));
    let field = fields.next()?;
    if fields.next().is_some() || field.children().any(|n| n.is_element()) {
        return None;
    }
    let value = text(field);
    let value = value.trim();
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|&version| version >= 1)
}

pub fn parse_server_info(xml: &str) -> Result<ServerInfo, Error> {
    let doc = response(xml)?;
    let root = doc.root_element();
    let read = |name| field(root, name);
    let app_version = required(root, "appversion")?;
    let major_version = app_version
        .trim()
        .split('.')
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or(Error::InvalidField("appversion"))?;
    if !(3..=7).contains(&major_version) {
        return Err(Error::Rejected("Unsupported GameStream host version"));
    }
    let current_game = required(root, "currentgame")?
        .trim()
        .parse()
        .map_err(|_| Error::InvalidField("currentgame"))?;
    let state = required(root, "state")?;
    // Only an explicit zero authorizes PIN recovery for a retained identity.
    let paired = match required(root, "PairStatus")?.trim() {
        "0" => false,
        "1" => true,
        _ => return Err(Error::InvalidField("PairStatus")),
    };
    let codec_mask = required(root, "ServerCodecModeSupport")?
        .trim()
        .parse()
        .map_err(|_| Error::InvalidField("ServerCodecModeSupport"))?;
    let permission_text = read("Permission");
    let value = permission_text.trim();
    let permission = if value.is_empty() {
        None
    } else {
        let parsed = match value
            .strip_prefix("0x")
            .or_else(|| value.strip_prefix("0X"))
        {
            Some(hex) => u32::from_str_radix(hex, 16),
            None => value.parse(),
        };
        // A malformed advertised permission must not enable any privileged actions.
        Some(parsed.unwrap_or(0))
    };
    let server_commands = root
        .descendants()
        .filter(|n| n.has_tag_name("ServerCommand"))
        .map(text)
        .collect::<Vec<_>>();
    let gs_version = read("GsVersion");
    let gfe_version = read("GfeVersion");
    let mut kind = HostKind::from_versions([&app_version, &gfe_version, &gs_version]);
    if kind == HostKind::Sunshine {
        if !read("FsCapabilityVersion").is_empty()
            || read("SunshineVersion")
                .to_ascii_lowercase()
                .contains("foundation")
        {
            kind = HostKind::FoundationSunshine;
        } else if permission.is_some() || !server_commands.is_empty() {
            kind = HostKind::Apollo;
        }
    }

    let port = read("HttpsPort");
    let https_port = port.trim().parse::<u16>().ok().filter(|&p| p != 0);
    // Discovery and existing connections retain first-value and default-port
    // compatibility. A missing ACK needs stronger evidence on both responses.
    let pairing_fields_unambiguous = [
        "hostname",
        "uniqueid",
        "appversion",
        "mac",
        "PairStatus",
        "HttpsPort",
    ]
    .into_iter()
    .all(|name| {
        let mut fields = root.children().filter(|node| node.has_tag_name(name));
        let Some(field) = fields.next() else {
            return true;
        };
        fields.next().is_none()
            && !field.children().any(|child| child.is_element())
            && (name != "HttpsPort"
                || (https_port.is_some() && port.trim().bytes().all(|b| b.is_ascii_digit())))
    });
    let mut fec = root
        .children()
        .filter(|n| n.has_tag_name("FecControlVersion"));
    let fec_control_v1 = fec
        .next()
        .is_some_and(|n| !n.children().any(|child| child.is_element()) && text(n).trim() == "1")
        && fec.next().is_none();
    Ok(ServerInfo {
        kind,
        fec_control_v1,
        pairing_fields_unambiguous,
        app_version,
        major_version,
        gs_version,
        gfe_version,
        paired,
        bandwidth_probe_version: bandwidth_probe_version(root),
        codec_mask,
        permission,
        server_commands,
        hostname: read("hostname"),
        unique_id: read("uniqueid"),
        gpu_type: read("gputype"),
        mac: read("mac"),
        current_game: if state == "_SERVER_BUSY" {
            0
        } else {
            current_game
        },
        current_game_uuid: read("currentgameuuid"),
        https_port: https_port.unwrap_or(DEFAULT_HTTPS_PORT),
        virtual_display_capable: matches!(read("VirtualDisplayCapable").trim(), "true" | "1"),
        virtual_display_driver_ready: matches!(
            read("VirtualDisplayDriverReady").trim(),
            "true" | "1"
        ),
    })
}
