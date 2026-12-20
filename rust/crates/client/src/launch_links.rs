//! GameStream launch entry points from main_args.cpp and forwarder_maker.cpp.
//! This layer never saves a host, initiates pairing or sends a request. Use
//! Pending::host only for a pinned connection and consume the request once.
#[cfg(any(test, target_os = "horizon"))]
mod relay;
mod shortcut;
pub(crate) use shortcut::ShortcutSource;
pub use shortcut::{create_forwarder, from_forwarder};

use crate::address::Address;
use artemis_discovery::wol::normalize_mac_address as mac;
use artemis_host::{App, ServerInfo};
use artemis_host_ui::LaunchAction;
use artemis_library::{forwarder_args, HostLibrary, LaunchRequest, DEEP_LINK_SCHEME};
use std::{
    fmt::Write,
    path::{Path, PathBuf},
};

pub const RUST_NRO: &str = "sdmc:/switch/AriaNX-Rust/AriaNX-Rust.nro";
const SHORTCUT_PREFIX: &str = "AriaNX-Rust-";
const COPY_SUFFIX: &str = "-copy";
const SHORTCUT_ARG: &str = "--aria-shortcut=";

fn checked_stem(stem: &str) -> Option<&str> {
    // Explicit standalone copies have their own slot next to a compact link.
    let base = stem.strip_suffix(COPY_SUFFIX).unwrap_or(stem);
    if base.len() > SHORTCUT_PREFIX.len() + 16 + 1 + 10 {
        return None;
    }
    let (host, id) = base.strip_prefix(SHORTCUT_PREFIX)?.split_once('-')?;
    (host.len() == 16
        && host.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        && id.bytes().all(|b| b.is_ascii_digit())
        && !id.starts_with('0')
        && id.parse::<i32>().is_ok())
    .then_some(stem)
}

/// Accept the two argv[0] forms used by libnx launchers. Do not turn a
/// different NRO, alias or path traversal into a shortcut source.
pub(crate) fn switch_executable(name: &str) -> Option<PathBuf> {
    let relative = name.strip_prefix("sdmc:").unwrap_or(name);
    if relative == RUST_NRO.strip_prefix("sdmc:")? {
        return Some(RUST_NRO.into());
    }
    let (stem, file) = relative.strip_prefix("/switch/")?.split_once('/')?;
    if file.strip_suffix(".nro")? != checked_stem(stem)? {
        return None;
    }
    Some(format!("sdmc:{relative}").into())
}

pub const MAX_ARGV: usize = 8192;
const INPUT_ONLY: &str = "8CB5C136-DA67-4F99-B4A1-F9CD35005CF4";

/// The parser in artemis-library handles aliases and decoding. Reject competing
/// selectors before its last-value-wins compatibility behavior can mask them.
fn fields<'a>(pairs: impl Iterator<Item = &'a str>) -> Option<()> {
    let mut seen = 0u8;
    for pair in pairs {
        let (key, value) = pair.split_once('=')?;
        let bit = match key.replace(['-', '_'], "").to_ascii_lowercase().as_str() {
            "mac" | "host" => 1,
            "ip" | "address" => 2,
            "appid" => 4,
            "name" | "appname" => 8,
            _ => return None,
        };
        if seen & bit != 0 || (value.is_empty() && bit != 8) {
            return None;
        }
        seen |= bit;
    }
    (seen & 4 != 0).then_some(())
}

fn decode(input: &str, plus: bool) -> Option<String> {
    let mut bytes = input.bytes();
    let mut raw = Vec::with_capacity(input.len());
    while let Some(b) = bytes.next() {
        raw.push(match b {
            b'%' => {
                let hi = char::from(bytes.next()?).to_digit(16)?;
                let lo = char::from(bytes.next()?).to_digit(16)?;
                (hi * 16 + lo) as u8
            }
            b'+' if plus => b' ',
            _ => b,
        });
    }
    let text = String::from_utf8(raw).ok()?;
    (!text.chars().any(char::is_control)).then_some(text)
}

fn parse_url(url: &str) -> Option<LaunchRequest> {
    if url.len() > MAX_ARGV || url.chars().any(char::is_control) {
        return None;
    }
    let request = LaunchRequest::from_url(url)?;
    let path = url.split_once(':')?.1.split('#').next()?;
    if let Some((authority, query)) = path.split_once('?') {
        fields(query.split(['&', ';']).filter(|p| !p.is_empty()))?;
        let authority = decode(
            authority
                .strip_prefix("//")
                .unwrap_or(authority)
                .trim_end_matches('/'),
            false,
        )?;
        if !authority.is_empty() && authority != "launch" && authority != request.ip {
            return None;
        }
    } else {
        // Old Shortcuts payloads use percent-encoded quoted argv. Check the
        // decoded argument keys as well, without ever invoking a shell.
        let payload = decode(path, true)?
            .replace('&', " ")
            .replace(['"', '\''], "");
        fields(
            payload
                .split_ascii_whitespace()
                .filter_map(|t| t.strip_prefix("--")),
        )?;
    }
    Some(request)
}

fn unpack(packed: &[u8]) -> Option<Vec<&str>> {
    if packed.len() > MAX_ARGV {
        return None;
    }
    let text = std::str::from_utf8(packed.strip_suffix(&[0])?).ok()?;
    Some(text.split('\0').take(9).collect())
}

fn parse_args(args: &[&str]) -> Option<LaunchRequest> {
    if args.len() < 2
        || args.len() > 8
        || args
            .iter()
            .any(|s| s.is_empty() || s.chars().any(char::is_control))
    {
        return None;
    }
    if args.len() == 2 && !args[1].starts_with("--") {
        return parse_url(args[1]);
    }
    fields(args[1..].iter().map(|s| s.strip_prefix("--").unwrap_or("")))?;
    LaunchRequest::from_args(args)
}

fn only<T>(mut matches: impl Iterator<Item = T>) -> Option<T> {
    let value = matches.next()?;
    matches.next().is_none().then_some(value)
}

fn resolve(request: &LaunchRequest, hosts: &HostLibrary) -> Option<usize> {
    if request.app_id <= 0 {
        return None;
    }
    let mut selected = None;
    if !request.mac.is_empty() {
        let identity = mac(&request.mac)?;
        selected = Some(only(hosts.list().iter().enumerate().filter_map(
            |(index, h)| (mac(&h.mac).as_ref() == Some(&identity)).then_some(index),
        ))?);
    }
    if !request.ip.is_empty() {
        if request.ip.trim() != request.ip {
            return None;
        }
        request.ip.parse::<Address>().ok()?;
        let index = only(hosts.list().iter().enumerate().filter_map(|(index, h)| {
            h.connection_addresses()
                .contains(&request.ip.as_str())
                .then_some(index)
        }))?;
        if selected.is_some_and(|i| i != index) {
            return None;
        }
        selected = Some(index);
    }
    selected
}

#[derive(Debug)]
pub struct Pending {
    request: LaunchRequest,
    index: usize,
    credential: String,
    // Legacy argv, C++ favorites and version-one shortcuts carry no UUID.
    // New selections also remember when the original app had no UUID.
    expected_uuid: Option<String>,
    // A saved favorite is stronger than an argv link. Ensure the selected
    // record, including its endpoints, is unchanged through authentication.
    favorite: Option<Box<artemis_library::Host>>,
}

impl Pending {
    /// Concatenated UTF-8 argv including the executable at argv[0]. Terminate
    /// every argument with one NUL. A missing terminator indicates truncation.
    pub fn parse(packed: &[u8], hosts: &HostLibrary) -> Option<Self> {
        Self::new(parse_args(&unpack(packed)?)?, hosts)
    }

    /// A launcher can start the updated primary NRO and use the hbmenu copy
    /// only as a bounded host/app record. Never load or execute its program.
    pub(crate) fn primary(packed: &[u8], hosts: &HostLibrary, switch_dir: &Path) -> Option<Self> {
        let args = unpack(packed)?;
        let (name, options) = args.split_first()?;
        if switch_executable(name)? != Path::new(RUST_NRO) {
            return None;
        }
        if options.iter().any(|arg| arg.starts_with(SHORTCUT_ARG)) {
            let [arg] = options else {
                return None;
            };
            let stem = checked_stem(arg.strip_prefix(SHORTCUT_ARG)?)?;
            let source = switch_dir.join(stem).join(format!("{stem}.nro"));
            return from_forwarder(&source, hosts);
        }
        Self::new(parse_args(&args)?, hosts)
    }
    pub fn from_url(url: &str, hosts: &HostLibrary) -> Option<Self> {
        Self::new(parse_url(url)?, hosts)
    }
    fn new(request: LaunchRequest, hosts: &HostLibrary) -> Option<Self> {
        let index = resolve(&request, hosts)?;
        Some(Self {
            request,
            index,
            credential: hosts.list().get(index)?.credential_id(),
            expected_uuid: None,
            favorite: None,
        })
    }
    /// Re-resolve the saved selection against a fresh, pinned server response.
    pub(crate) fn favorite(hosts: &HostLibrary, index: usize, app: &App) -> Option<Self> {
        let host = hosts.list().get(index)?;
        let favorite = only(host.favorites.iter().filter(|f| f.id == app.id))?;
        if app.name.trim().is_empty() || favorite.selection() != *app {
            return None;
        }
        let mut request = LaunchRequest {
            app_id: app.id,
            app_name: app.name.clone(),
            mac: String::new(),
            ip: String::new(),
        };
        if mac(&host.mac).is_some() {
            request.mac = host.mac.clone();
        } else {
            request.ip = host.preferred_address().to_owned();
        }
        let mut pending = Self::new(request, hosts)?;
        if pending.index != index {
            return None;
        }
        pending.expected_uuid = favorite.uuid.clone();
        pending.favorite = Some(Box::new(host.clone()));
        Some(pending)
    }

    pub(crate) fn is_favorite(&self) -> bool {
        self.favorite.is_some()
    }

    pub(crate) fn current(&self, hosts: &HostLibrary) -> bool {
        hosts.list().get(self.index).is_some_and(|h| {
            h.credential_id() == self.credential
                && self.favorite.as_deref().is_none_or(|saved| saved == h)
                && resolve(&self.request, hosts) == Some(self.index)
        })
    }

    pub fn host(&self) -> usize {
        self.index
    }

    /// Supply the server info and application list from the same pinned TLS
    /// connection. Never construct an app out of the forwarder's display name.
    pub fn launch(
        self,
        hosts: &HostLibrary,
        index: usize,
        info: &ServerInfo,
        apps: &[App],
    ) -> Option<LaunchAction> {
        let host = hosts.list().get(index)?;
        if !info.paired
            || self.index != index
            || !self.current(hosts)
            || (info.current_game != 0 && info.current_game != self.request.app_id)
        {
            return None;
        }
        if let (Some(saved), Some(reported)) = (mac(&host.mac), mac(&info.mac)) {
            if saved != reported {
                return None;
            }
        }
        let app = App::unique(apps, self.request.app_id)?;
        if (!self.request.app_name.is_empty() && app.name != self.request.app_name)
            || self
                .expected_uuid
                .as_ref()
                .is_some_and(|id| *id != app.uuid)
            || (info.current_game == app.id
                && !info.current_game_uuid.is_empty()
                && !app.uuid.is_empty()
                && app.uuid != info.current_game_uuid)
        {
            return None;
        }
        Some(LaunchAction {
            host: index,
            app: app.clone(),
            resume: info.current_game == app.id,
            input_only: app.uuid == INPUT_ONLY,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Forwarder {
    /// Space-delimited libnx arguments. Do not invoke a system shell.
    pub args: String,
    pub url: String,
}

fn encode(value: &str) -> String {
    let mut output = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            output.push(byte as char)
        } else {
            let _ = write!(output, "%{byte:02X}");
        }
    }
    output
}

fn launch_url(host: &artemis_library::Host, id: i32) -> String {
    let (key, value) = if mac(&host.mac).is_some() {
        ("host", host.mac.as_str())
    } else {
        ("ip", host.preferred_address())
    };
    format!(
        "{DEEP_LINK_SCHEME}://launch?{key}={}&appid={id}",
        encode(value)
    )
}

/// Create a portable link and the corresponding Switch arguments from the
/// selected app. Installation of native forwarder titles is platform-owned.
pub fn forwarder(hosts: &HostLibrary, index: usize, app: &App) -> Option<Forwarder> {
    let host = hosts.list().get(index)?;
    if app.name.len() >= MAX_ARGV {
        return None;
    }
    let args = forwarder_args(host, app)?;
    if args.len() >= MAX_ARGV || args.contains('"') {
        return None;
    }
    let url = format!("{}&appname={}", launch_url(host, app.id), encode(&app.name));
    let argv = std::iter::once(RUST_NRO)
        .chain(args.split_ascii_whitespace())
        .collect::<Vec<_>>();
    let parsed = parse_args(&argv)?;
    if parsed.app_name != app.name
        || parsed != parse_url(&url)?
        || resolve(&parsed, hosts) != Some(index)
    {
        return None;
    }
    Some(Forwarder { args, url })
}

impl Forwarder {
    /// A libnx argument string for an existing launcher targeting the primary
    /// Rust NRO. Never pass this string through a command shell.
    pub fn switch_target(&self, nro: &str) -> Option<String> {
        if switch_executable(nro)?.to_str()? != RUST_NRO
            || self.args.len() > MAX_ARGV - RUST_NRO.len() - 2
            || self.args.contains('"')
        {
            return None;
        }
        // The fields are public. Recheck that argv and the URL describe the
        // same selection before handing either to a launcher.
        let target = format!("{RUST_NRO} {}", self.args);
        let args = target.split(' ').take(9).collect::<Vec<_>>();
        let request = parse_args(&args)?;
        (request.app_id > 0 && request == parse_url(&self.url)?).then_some(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_host::parse_server_info;
    use artemis_library::Host;
    use artemis_settings::Settings;
    fn hosts() -> HostLibrary {
        let mut hosts = HostLibrary::default();
        hosts
            .upsert(Host {
                address: "handheld".into(),
                ..Host::default()
            })
            .unwrap();
        hosts
            .upsert(Host {
                address: "studio:50000".into(),
                mac: "01:02:03:04:05:06".into(),
                ..Host::default()
            })
            .unwrap();
        hosts
    }
    fn app() -> App {
        App {
            id: 7,
            name: "Game & Café 日本".into(),
            uuid: INPUT_ONLY.into(),
            server_order: 2,
        }
    }
    fn info() -> ServerInfo {
        let mut info = parse_server_info(include_str!("../../host/tests/server.xml")).unwrap();
        info.mac = "01:02:03:04:05:06".into();
        info
    }

    #[test]
    fn favorite_needs_the_same_host_route_and_current_authenticated_app() {
        let mut hosts = hosts();
        let host = hosts.list()[1].clone();
        let game = app();
        hosts.set_favorite(&host, &game, true);
        let saved = hosts.list()[1].favorites[0].selection();
        let link = || Pending::favorite(&hosts, 1, &saved).unwrap();
        let launch = |server: &ServerInfo, apps: &[App]| link().launch(&hosts, 1, server, apps);
        let current = std::slice::from_ref(&game);
        let mut server = info();
        assert_eq!(
            launch(&server, current).unwrap().app.server_order,
            game.server_order
        );
        assert!(launch(&server, &[]).is_none());
        assert!(launch(&server, &[game.clone(), game.clone()]).is_none());
        for stale in [
            App {
                name: "Replaced".into(),
                ..game.clone()
            },
            App {
                uuid: "other".into(),
                ..game.clone()
            },
        ] {
            assert!(launch(&server, &[stale]).is_none());
        }
        server.paired = false;
        assert!(launch(&server, current).is_none());
        server.paired = true;
        server.current_game = 77;
        assert!(launch(&server, current).is_none());
        server.current_game = game.id;
        server.current_game_uuid = "old".into();
        assert!(launch(&server, current).is_none());
        server.current_game_uuid = game.uuid.clone();
        assert!(launch(&server, current).unwrap().resume);
        let pending = link();
        let mut changed = hosts.list()[1].clone();
        changed.endpoints[0].address = "192.0.2.44".into();
        assert_eq!(hosts.upsert(changed), Some(1));
        assert!(hosts.list()[1]
            .connection_addresses()
            .contains(&"192.0.2.44"));
        assert_eq!(host.credential_id(), hosts.list()[1].credential_id());
        assert!(!pending.current(&hosts));
        assert!(pending.launch(&hosts, 1, &server, current).is_none());
    }

    #[test]
    fn forwarder_arguments_and_urls_round_trip_against_a_paired_host() {
        let hosts = hosts();
        let app = app();
        for index in 0..2 {
            let target = forwarder(&hosts, index, &app).unwrap();
            assert!(target
                .args
                .ends_with("--appid=7 --appname=Game&#160;&&#160;Café&#160;日本"));
            assert!(target.url.contains("Game%20%26%20Caf%C3%A9"));
            let line = target
                .switch_target("/switch/AriaNX-Rust/AriaNX-Rust.nro")
                .unwrap();
            assert_eq!(line, format!("{RUST_NRO} {}", target.args));
            assert_eq!(target.switch_target(RUST_NRO).unwrap(), line);
            // argvSetup splits this exact unquoted libnx format on spaces.
            let packed = format!("{}\0", line.replace(' ', "\0"));
            for request in [
                Pending::parse(packed.as_bytes(), &hosts),
                Pending::from_url(&target.url, &hosts),
            ] {
                let p = request.unwrap();
                assert_eq!(p.host(), index);
                let action = p
                    .launch(&hosts, index, &info(), std::slice::from_ref(&app))
                    .unwrap();
                assert_eq!(action.app, app);
                assert!(action.input_only && !action.resume);
            }
        }
    }

    #[test]
    fn only_canonical_rust_executables_can_be_shortcut_sources() {
        let mut target = forwarder(&hosts(), 0, &app()).unwrap();
        let stem = "AriaNX-Rust-0123456789abcdef-7";
        let shortcut = format!("/switch/{stem}/{stem}.nro");
        let sd = format!("sdmc:{shortcut}");
        for path in [shortcut.as_str(), &sd] {
            assert_eq!(switch_executable(path), Some(PathBuf::from(&sd)));
            // Existing shortcuts already bind a host/app. Don't override it.
            assert!(target.switch_target(path).is_none());
        }
        for path in [
            "sdmc:/switch/Artemis-Switch/Artemis-Switch.nro",
            "sdmc:/switch/Artemis-Rust/Artemis-Rust.nro",
            "sdmc:/switch/Aria-Rust/Aria-Rust.nro",
            "/switch/Artemis-Switch.nro",
            "sdmc:/switch/AriaNX-Rust/../Artemis-Switch.nro",
            "sdmc:/switch//AriaNX-Rust/AriaNX-Rust.nro",
            "/switch/AriaNX-Rust/AriaNX-Rust.nro --appid=8",
            "/switch/AriaNX-Rust/AriaNX-Rust.nro\0",
            &format!("/switch/{stem}/AriaNX-Rust.nro"),
            &shortcut.replace("abcdef", "abc/ef"),
            &shortcut.replace("-7", "-2147483648"),
            &shortcut.replace("-7", "-07"),
            &shortcut.replace("-7", "-0"),
            &shortcut.replace("-7", "-7-copy-copy"),
            &shortcut.replace("-7", "-07-copy"),
            &shortcut.replace("-7", "-7-COPY"),
            &format!("/switch/{stem}-copy/{stem}.nro"),
        ] {
            assert_eq!(switch_executable(path), None, "{path:?}");
            assert!(target.switch_target(path).is_none());
        }
        let original = target.args.clone();
        for args in [
            original.replace("appid=7", "appid=8"),
            format!("{original} --appid=7"),
            format!("{original}\0"),
            "x".repeat(MAX_ARGV),
        ] {
            target.args = args;
            assert!(target.switch_target(RUST_NRO).is_none());
        }
    }

    #[test]
    fn malformed_inputs_never_select_a_fallback_host() {
        let h = hosts();
        for bad in [
            &b""[..],
            b"exe\0",
            b"exe\0--ip=handheld\0--appid=7",
            b"exe\0--ip=handheld\0--appid=7\0\0",
            b"exe\0--ip=handheld\0--appid=7\0--appid=3\0",
            b"exe\0--ip=handheld\0--appid=7\0--appId=1\0",
            b"exe\0--ip=handheld\0--host=01:02:03:04:05:06\0--appid=7\0",
            b"exe\0--ip=handheld\0--host=invalid\0--appid=7\0",
            b"exe\0--ip=handheld\0--appid=7\0--name=\xff\0",
            b"exe\0--ip=handheld\0--appid=0\0",
            b"exe\0--ip=handheld\0--appid=-1\0",
            b"exe\0--ip=handheld\0--appid=7\0--pair=1\0",
            b"exe\0--ip=missing\0--appid=7\0",
            &[0; MAX_ARGV + 1],
        ] {
            assert!(Pending::parse(bad, &h).is_none());
        }
        for bad in [
            "moonlightswitch://missing?ip=handheld&appid=7",
            "moonlightswitch://launch?ip=handheld&address=studio:50000&appid=7",
            "moonlightswitch://launch?ip=handheld&appid=7&app-id=8",
            "moonlightswitch://launch?ip=handheld&appid=7&name=%00",
            "moonlightswitch:--ip=handheld+--appid=7+%22--app_id=8%22",
            "moonlightswitch:--ip=handheld+--appid=7+--name=%00",
            "https://handheld?appid=7",
        ] {
            assert!(Pending::from_url(bad, &h).is_none(), "{bad}");
        }
        assert_eq!(h, hosts());
    }

    #[test]
    fn legacy_shortcuts_duplicates_and_host_rebinding() {
        let hosts = hosts();
        let url = "moonlightswitch:--ip%3Dhandheld%20--appid%3D7%20--appname%3D%22Game+Night%22";
        assert_eq!(Pending::from_url(url, &hosts).unwrap().host(), 0);
        let packed = b"exe\0MoonlightSwitch://studio:50000?app-id=7\0";
        let p = Pending::parse(packed, &hosts).unwrap();
        let mut other = info();
        other.mac = "AA:BB:CC:DD:EE:FF".into();
        assert!(Pending::parse(packed, &hosts)
            .unwrap()
            .launch(&hosts, 1, &other, &[app()])
            .is_none());
        let mut settings = Settings::default();
        hosts.write_to(&mut settings).unwrap();
        settings.hosts[0]["endpoints"][0]["address"] = "studio:50000".into();
        let ambiguous = HostLibrary::from_settings(&settings).unwrap();
        assert!(Pending::parse(packed, &ambiguous).is_none());
        assert!(p.launch(&ambiguous, 1, &info(), &[app()]).is_none());
        hosts.write_to(&mut settings).unwrap();
        settings.hosts[0]["mac"] = "01-02-03-04-05-06".into();
        let duplicate = HostLibrary::from_settings(&settings).unwrap();
        assert!(Pending::parse(b"exe\0--host=010203040506\0--appid=7\0", &duplicate).is_none());
        hosts.write_to(&mut settings).unwrap();
        settings.hosts[1]["artemis_credential_id"] = "f".repeat(64).into();
        let replaced = HostLibrary::from_settings(&settings).unwrap();
        assert!(Pending::parse(packed, &hosts)
            .unwrap()
            .launch(&replaced, 1, &info(), &[app()])
            .is_none());
    }

    #[test]
    fn only_the_matching_current_app_may_resume() {
        let hosts = hosts();
        let pending = || Pending::parse(b"exe\0--ip=handheld\0--appid=7\0", &hosts).unwrap();
        let mut info = info();
        assert!(pending().launch(&hosts, 1, &info, &[app()]).is_none());
        assert!(pending()
            .launch(&hosts, 0, &info, &[app(), app()])
            .is_none());
        assert!(pending().launch(&hosts, 0, &info, &[]).is_none());
        let stale =
            Pending::from_url("moonlightswitch://handheld?appid=7&name=Deleted", &hosts).unwrap();
        assert!(stale.launch(&hosts, 0, &info, &[app()]).is_none());
        info.current_game = 8;
        assert!(pending().launch(&hosts, 0, &info, &[app()]).is_none());
        info.current_game = 7;
        assert!(pending().launch(&hosts, 0, &info, &[app()]).unwrap().resume);
        info.paired = false;
        assert!(pending().launch(&hosts, 0, &info, &[app()]).is_none());
    }
}
