use crate::{
    stream::index,
    Capabilities, Control, Edit, Effect, Error,
    Field::{self, *},
    Label::{self, Key as K, Literal as L, Value as V},
    Row, Screen,
};
use artemis_settings::GlobalSettings;

// ID 3 is reserved; Tailscale occupies slot 3 but persists as 4.
const PROVIDERS: [i32; 4] = [0, 1, 2, 4];

/// A snapshot of runtime information. The selected provider can be disconnected.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MeshStatus {
    pub active_provider: Option<i32>,
    pub status: Option<Label>,
    pub address: String,
    pub online: usize,
    pub peers: usize,
    pub last_error: Option<Label>,
    pub direct_udp: bool,
    pub rtt_ms: Option<u32>,
    pub default_wireguard_path: String,
    pub default_tailscale_path: String,
}

pub fn setup_key_actions(configured: bool) -> Vec<Label> {
    let mut actions = vec![
        K("settings/netbird_setup_key_from_file"),
        K("settings/netbird_setup_key_type"),
    ];
    if configured {
        actions.push(K("settings/netbird_setup_key_clear"))
    }
    actions
}

/// Parse an already bounded UTF-8 selection. Never include key data in the
/// screen model or the returned effects.
pub fn setup_key_from_file(text: &str) -> Option<&str> {
    fn trim(s: &str) -> &str {
        s.trim_matches([' ', '\t', '\r', '\n', '"', '\''])
    }
    for line in text.lines().map(trim) {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let key = if let Some((name, value)) = line.split_once(['=', ':']) {
            if !["setup_key", "setupkey", "key"]
                .iter()
                .any(|candidate| trim(name).eq_ignore_ascii_case(candidate))
            {
                continue;
            }
            trim(value)
        } else {
            line
        };
        return (!key.is_empty() && key.len() <= 4096 && !key.contains('\0')).then_some(key);
    }
    None
}

fn file_path(path: &str, default: &str, side: usize) -> Label {
    let path = if path.is_empty() { default } else { path };
    let n = path.chars().count();
    if n <= side * 2 + 4 {
        return V(path.to_owned());
    }
    let mut short: String = path.chars().take(side).collect();
    short.push('…');
    short.extend(path.chars().skip(n - side));
    V(short)
}

pub(crate) fn screen(g: &GlobalSettings, caps: Capabilities, m: &MeshStatus) -> Screen {
    let mut screen = Screen::new(L(crate::Page::Mesh.title()));
    if caps.wireguard.is_none() && !caps.netbird && !caps.tailscale {
        return screen;
    }
    let rows = screen.section(Some(K("settings/remote_access")));
    let provider = g.remote_access_provider;
    rows.push(Row::choice(
        Provider,
        "settings/remote_access_provider",
        index(&PROVIDERS, provider, 0),
        [
            K("settings/remote_access_off"),
            K("settings/wireguard"),
            K("settings/netbird"),
            K("settings/tailscale_experimental"),
        ],
    ));
    match provider {
        1 => rows.push(Row::new(
            WireGuardPath,
            K("settings/wireguard_config_path"),
            Control::Action(Some(file_path(
                &g.wireguard_config_path,
                &m.default_wireguard_path,
                18,
            ))),
        )),
        2 => rows.extend([
            Row::new(
                NetBirdServer,
                K("settings/netbird_server"),
                Control::Text {
                    current: g.netbird_server.clone(),
                    limit: 120,
                    hint: Some(L("https://api.netbird.io:443")),
                },
            ),
            Row::new(
                NetBirdKey,
                K("settings/netbird_setup_key"),
                Control::Action(Some(K(if g.netbird_setup_key.is_empty() {
                    "settings/netbird_setup_key_unset"
                } else {
                    "settings/netbird_setup_key_set"
                }))),
            ),
            Row::new(
                NetBirdDirect,
                L("NetBird Direct UDP (ICE)"),
                Control::Toggle(g.netbird_direct_udp),
            ),
        ]),
        4 => rows.extend([
            Row::new(
                TailscalePath,
                K("settings/tailscale_auth_key_file"),
                Control::Action(Some(file_path(
                    &g.tailscale_auth_key_path,
                    &m.default_tailscale_path,
                    20,
                ))),
            ),
            Row::toggle(
                TailscaleDirect,
                "settings/tailscale_direct_connections",
                g.tailscale_direct_connections,
            ),
        ]),
        _ => return screen,
    }
    rows.extend([
        Row::toggle(
            PreferLan,
            "settings/remote_access_prefer_lan",
            g.remote_access_prefer_lan,
        ),
        Row::toggle(
            AutoConnect,
            "settings/remote_access_auto_connect",
            g.remote_access_auto_connect,
        ),
        Row::action(
            Connect,
            K(if m.active_provider.is_some() {
                "settings/remote_access_disconnect"
            } else {
                "settings/remote_access_connect"
            }),
        ),
    ]);

    let rows = screen.section(Some(K("settings/remote_access_status")));
    let mut info =
        |field, title, value| rows.push(Row::new(field, title, Control::ReadOnly(Some(value))));
    info(
        Status,
        K("settings/wireguard_status"),
        m.status.clone().unwrap_or(K("settings/remote_access_off")),
    );
    info(
        Address,
        K("settings/remote_access_vpn_address"),
        if m.address.is_empty() {
            K("settings/remote_access_unassigned")
        } else {
            V(m.address.clone())
        },
    );
    if provider != 1 {
        info(
            Peers,
            K("settings/remote_access_peers"),
            V(format!("{} / {}", m.online, m.peers)),
        )
    }
    if let Some(err) = &m.last_error {
        info(
            LastError,
            K("settings/remote_access_last_error"),
            err.clone(),
        )
    }
    if let Some(real) = caps.wireguard {
        info(
            WireGuardBackend,
            K("settings/remote_access_backend_wireguard"),
            K(if real {
                "settings/remote_access_backend_isolated_real"
            } else {
                "settings/remote_access_backend_stub"
            }),
        )
    }
    if caps.netbird {
        info(
            NetBirdBackend,
            K("settings/remote_access_backend_netbird"),
            K("settings/remote_access_backend_isolated_real"),
        );
        if provider == 2 {
            let text = match (g.netbird_direct_udp, m.direct_udp, m.rtt_ms) {
                (false, _, _) => L("Off (Relay only)"),
                (_, false, _) => L("On - Relay fallback / waiting"),
                (_, _, None) => L("On - Direct UDP (active)"),
                (_, _, Some(ms)) => V(format!("On - Direct UDP ({ms} ms)")),
            };
            info(Ice, L("NetBird ICE Mode"), text);
        }
    }
    if caps.tailscale {
        info(
            TailscaleBackend,
            K("settings/remote_access_backend_tailscale"),
            K("settings/remote_access_backend_experimental"),
        )
    }
    screen
}

pub(crate) fn apply(
    g: &mut GlobalSettings,
    m: &MeshStatus,
    f: Field,
    e: Edit,
) -> Result<Effect, Error> {
    use Edit::*;
    match (f, e) {
        (Provider, Select(i)) => {
            let id = PROVIDERS[i];
            if id == g.remote_access_provider && m.active_provider.is_some() {
                return Ok(Effect::None);
            }
            g.remote_access_provider = id;
            g.wireguard_enabled = false;
            return Ok(if id == 0 {
                Effect::Disconnect
            } else {
                Effect::Connect(id)
            });
        }
        (Connect, Activate) => {
            g.wireguard_enabled = false;
            return Ok(if m.active_provider.is_some() {
                Effect::Disconnect
            } else {
                Effect::Connect(g.remote_access_provider)
            });
        }
        (WireGuardPath | TailscalePath | NetBirdKey, Activate) => return Ok(Effect::Action(f)),
        (WireGuardPath, VerifiedPath(path)) => {
            g.wireguard_config_path = path;
            g.wireguard_enabled = false;
            return Ok(Effect::Connect(1));
        }
        (TailscalePath, VerifiedPath(path)) => g.tailscale_auth_key_path = path,
        (NetBirdKey, SetupKey(key)) => {
            g.netbird_setup_key = key;
            return Ok(Effect::Connect(2));
        }
        (NetBirdServer, Text(text)) => g.netbird_server = text,
        (NetBirdDirect, Toggle(v)) => {
            g.netbird_direct_udp = v;
            if m.active_provider == Some(2) {
                return Ok(Effect::ReconnectNetBird);
            }
        }
        (TailscaleDirect, Toggle(v)) => g.tailscale_direct_connections = v,
        (PreferLan, Toggle(v)) => g.remote_access_prefer_lan = v,
        (AutoConnect, Toggle(v)) => g.remote_access_auto_connect = v,
        _ => return Err(Error::Invalid),
    }
    Ok(Effect::None)
}
