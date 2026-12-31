//! GameStream control plane. Only a pinned TLS connection may supply
//! permissions, report pairing success or issue application commands.
use crate::address::Address;
use artemis_host::{self as host, App, Request, Route, ServerInfo};
use std::sync::Arc;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug)]
pub(crate) struct PairingRequired;
impl std::fmt::Display for PairingRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Pairing required")
    }
}
impl std::error::Error for PairingRequired {}

/// A backend must reject untrusted TLS peers, all non-2xx statuses, redirects, oversized bodies
/// and timeouts. Neither request URLs nor response contents should be logged.
pub trait Transport {
    /// Only authenticated GameStream requests may inherit a stored client ID.
    fn client_id(&self) -> Option<u64> {
        None
    }
    fn send(&self, url: &str, request: &Request) -> Result<Vec<u8>>;
    /// Optional HTTPS-only guest with the exact paired leaf pin, no client
    /// identity, and strict 200-only response handling. Never use a fallback
    /// transport for diagnostics when the pin is unavailable.
    fn identity_guest(&self) -> Option<Self>
    where
        Self: Sized,
    {
        None
    }
    /// A checked DNS answer must never fall back to another resolution.
    fn send_resolved(
        &self,
        _url: &str,
        _request: &Request,
        _ip: std::net::IpAddr,
        _cancel: Option<&crate::pair::Cancellation>,
    ) -> Result<Vec<u8>> {
        Err("Transport cannot dial a verified address".into())
    }
    fn send_cancellable(
        &self,
        url: &str,
        request: &Request,
        cancel: &crate::pair::Cancellation,
    ) -> Result<Vec<u8>> {
        cancel.check()?;
        self.send(url, request)
    }
    /// Paired HTTPS GET that validates the content type and times the body
    /// without retaining it in memory.
    fn measure_download(
        &self,
        _url: &str,
        _request: &Request,
        _required_content_type: Option<&str>,
        _cancel: &crate::pair::Cancellation,
    ) -> Result<artemis_transport::DownloadMeasurement> {
        Err("Transport cannot measure downloads".into())
    }
    fn measure_download_resolved(
        &self,
        _url: &str,
        _request: &Request,
        _required_content_type: Option<&str>,
        _ip: std::net::IpAddr,
        _cancel: &crate::pair::Cancellation,
    ) -> Result<artemis_transport::DownloadMeasurement> {
        Err("Transport cannot dial a verified address".into())
    }
}

pub(crate) struct Interruptible<'a, T>(pub &'a T, pub &'a crate::pair::Cancellation);

impl<T> Interruptible<'_, T> {
    fn sending(&self, url: &str, request: &Request, ip: Option<std::net::IpAddr>) {
        let _ = self.1.progress.sending.set(());
        // Let a slow VPN request reach its transport timeout and advance
        // to the next saved address before the UI abandons the worker.
        // Endpoint always supplies scheme://host:port/path. A checked DNS
        // result takes precedence over the URL, just as it does on Switch.
        let host = url
            .split('/')
            .nth(2)
            .and_then(|authority| authority.rsplit_once(':'))
            .map_or("", |(host, _)| host.trim_matches(['[', ']']));
        let path = request.path.split('?').next().unwrap_or_default();
        let timeout_ms =
            artemis_transport::switch_probe_timeout_ms(path, ip, host, request.timeout_ms);
        if timeout_ms >= 20_000 {
            self.1
                .progress
                .allow_read(u64::from(timeout_ms).div_ceil(1000) + 5);
        }
    }
}

impl<T: Transport> Transport for Interruptible<'_, T> {
    fn client_id(&self) -> Option<u64> {
        self.0.client_id()
    }

    fn send(&self, url: &str, request: &Request) -> Result<Vec<u8>> {
        self.sending(url, request, None);
        self.0.send_cancellable(url, request, self.1)
    }

    fn send_resolved(
        &self,
        url: &str,
        request: &Request,
        ip: std::net::IpAddr,
        _cancel: Option<&crate::pair::Cancellation>,
    ) -> Result<Vec<u8>> {
        self.1.check()?;
        self.sending(url, request, Some(ip));
        self.0.send_resolved(url, request, ip, Some(self.1))
    }

    fn measure_download(
        &self,
        url: &str,
        request: &Request,
        required_content_type: Option<&str>,
        cancel: &crate::pair::Cancellation,
    ) -> Result<artemis_transport::DownloadMeasurement> {
        cancel.check()?;
        let _ = self.1.progress.sending.set(());
        self.0
            .measure_download(url, request, required_content_type, cancel)
    }

    fn measure_download_resolved(
        &self,
        url: &str,
        request: &Request,
        required_content_type: Option<&str>,
        ip: std::net::IpAddr,
        cancel: &crate::pair::Cancellation,
    ) -> Result<artemis_transport::DownloadMeasurement> {
        cancel.check()?;
        let _ = self.1.progress.sending.set(());
        self.0
            .measure_download_resolved(url, request, required_content_type, ip, cancel)
    }
}

/// Holds the route lease. A failed mapping must abort the request before dialing.
pub trait Relay: Send + Sync {
    #[cfg(any(feature = "switch-remote", feature = "switch-tailscale"))]
    fn stream_ports(self: Arc<Self>) -> Result<artemis_remote::StreamPorts> {
        Err("Tunnel does not support UDP mapping".into())
    }

    fn map_tcp(&self, local: u16, remote: u16) -> Result<()>;
    fn has_stream_tcp(&self, _local: u16, _remote: u16) -> bool {
        false
    }
    fn prepare_for_streaming(&self) -> Result<()> {
        Ok(())
    }
}

impl Relay for artemis_remote::Lease {
    fn has_stream_tcp(&self, local: u16, remote: u16) -> bool {
        artemis_remote::Lease::has_stream_tcp(self, local, remote)
    }

    #[cfg(any(feature = "switch-remote", feature = "switch-tailscale"))]
    fn stream_ports(self: Arc<Self>) -> Result<artemis_remote::StreamPorts> {
        artemis_remote::StreamPorts::tunnel(self).map_err(|_| "Tunnel lease expired".into())
    }

    fn map_tcp(&self, local: u16, remote: u16) -> Result<()> {
        let actual = self
            .ensure_port(artemis_remote::ports::Protocol::Tcp, local, remote)
            .map_err(|_| "Tunnel could not open the host port")?;
        if actual != local || local == 0 {
            return Err("Unexpected tunnel listener".into());
        }
        Ok(())
    }

    fn prepare_for_streaming(&self) -> Result<()> {
        artemis_remote::Lease::prepare_for_streaming(self)
            .map_err(|_| "Tunnel could not start streaming relays".into())
    }
}

#[derive(Clone)]
pub struct Endpoint {
    pub address: Address,
    route: Route,
    relay: Option<Arc<dyn Relay>>,
    pub(crate) direct_path: Option<crate::hosts::DirectPath>,
}

impl Endpoint {
    pub fn from_lease(lease: artemis_remote::Lease) -> Result<Self> {
        use artemis_remote::ProviderId;
        let route = match lease.target().provider {
            ProviderId::Off => return Err("Tunnel is disabled".into()),
            ProviderId::NetBird => Route::NetBird,
            ProviderId::WireGuard | ProviderId::Tailscale => Route::Loopback,
        };
        let address = lease.target().address.parse()?;
        lease
            .connect_address()
            .map_err(|_| "Tunnel lease expired")?;
        Self::tunneled(address, route, Arc::new(lease))
    }

    pub fn direct(address: Address) -> Self {
        Self {
            address,
            route: Route::Direct,
            relay: None,
            direct_path: None,
        }
    }

    pub fn tunneled(address: Address, route: Route, relay: Arc<dyn Relay>) -> Result<Self> {
        if route == Route::Direct {
            return Err("Expected a tunnel route".into());
        }
        Ok(Self {
            address,
            route,
            relay: Some(relay),
            direct_path: None,
        })
    }

    fn send(
        &self,
        backend: &impl Transport,
        https_port: Option<u16>,
        request: Request,
    ) -> Result<Vec<u8>> {
        self.send_request(backend, https_port, request, false)
    }

    fn prepare_request(
        &self,
        backend: &impl Transport,
        https_port: Option<u16>,
        request: Request,
        exiting: bool,
    ) -> Result<PreparedRequest> {
        let (scheme, remote, local) = if request.https {
            let port = https_port.ok_or("Missing host HTTPS port")?;
            ("https", port, self.route.https_port(port))
        } else {
            let port = self.address.http_port();
            (
                "http",
                port,
                if self.route == Route::NetBird {
                    crate::address::HTTP_PORT
                } else {
                    port
                },
            )
        };
        let authority = if let Some(relay) = &self.relay {
            if exiting {
                if !request.https || !relay.has_stream_tcp(local, remote) {
                    return Err("Stream route unavailable at exit".into());
                }
            } else {
                relay.map_tcp(local, remote)?;
            }
            format!("127.0.0.1:{local}")
        } else {
            self.address.authority(local)
        };
        let request = match (request.https, backend.client_id()) {
            (true, Some(id)) => request.with_client_id(id),
            _ => request,
        };
        #[cfg(feature = "switch-usb-probe")]
        let usb = self.direct_path.as_ref().is_some_and(|path| path.is_usb());
        #[cfg(feature = "switch-usb-probe")]
        if let Some(path) = &self.direct_path {
            use crate::usb::Service;
            path.check_usb(Some(if request.https {
                Service::Https(local)
            } else {
                Service::Http(local)
            }))?;
        }
        let url = format!("{scheme}://{authority}{}", request.path);
        let checked = self
            .direct_path
            .as_ref()
            .map(|p| if exiting { p.exit_ip() } else { p.checked_ip() })
            .transpose()?
            .flatten();
        #[cfg(target_os = "horizon")]
        if exiting
            && self.relay.is_none()
            && checked.is_none()
            && self.address.host().parse::<std::net::IpAddr>().is_err()
        {
            return Err("Exit requires an established host address".into());
        }
        #[cfg(feature = "switch-usb-probe")]
        let request = if usb
            && !exiting
            && request.path.starts_with("/serverinfo?")
            && request.timeout_ms == 1000
        {
            // The first check includes two endpoints and a USB exchange.
            // Preserve short exit deadlines and all normal network budgets.
            Request {
                timeout_ms: 4000,
                ..request
            }
        } else {
            request
        };
        Ok(PreparedRequest {
            url,
            request,
            checked,
            #[cfg(feature = "switch-usb-probe")]
            scheme,
            #[cfg(feature = "switch-usb-probe")]
            local,
            #[cfg(feature = "switch-usb-probe")]
            usb,
        })
    }

    fn send_request(
        &self,
        backend: &impl Transport,
        https_port: Option<u16>,
        request: Request,
        exiting: bool,
    ) -> Result<Vec<u8>> {
        let prepared = self.prepare_request(backend, https_port, request, exiting)?;
        #[cfg(feature = "switch-usb-probe")]
        let start = prepared.usb.then(std::time::Instant::now);
        let result = if let Some(ip) = prepared.checked {
            backend.send_resolved(&prepared.url, &prepared.request, ip, None)
        } else {
            backend.send(&prepared.url, &prepared.request)
        };
        #[cfg(feature = "switch-usb-probe")]
        if let (Some(start), Err(err)) = (start, &result) {
            if let Some(
                cause @ (artemis_transport::Error::Connection | artemis_transport::Error::Timeout),
            ) = err.downcast_ref::<artemis_transport::Error>()
            {
                return Err(format!(
                    "USB {} {} {cause} {}ms. {}",
                    prepared.scheme,
                    prepared.local,
                    start.elapsed().as_millis(),
                    crate::usb::tcp_diagnostics()
                )
                .into());
            }
        }
        let bytes = result?;
        if bytes.len() > prepared.request.max_response_bytes {
            return Err(host::Error::ResponseTooLarge.into());
        }
        Ok(bytes)
    }

    pub(crate) fn measure_download(
        &self,
        backend: &impl Transport,
        https_port: Option<u16>,
        request: Request,
        required_content_type: Option<&str>,
        cancel: &crate::pair::Cancellation,
    ) -> Result<artemis_transport::DownloadMeasurement> {
        let prepared = self.prepare_request(backend, https_port, request, false)?;
        let measurement = if let Some(ip) = prepared.checked {
            backend.measure_download_resolved(
                &prepared.url,
                &prepared.request,
                required_content_type,
                ip,
                cancel,
            )?
        } else {
            backend.measure_download(
                &prepared.url,
                &prepared.request,
                required_content_type,
                cancel,
            )?
        };
        if measurement.bytes > prepared.request.max_response_bytes {
            return Err(host::Error::ResponseTooLarge.into());
        }
        Ok(measurement)
    }

    pub(crate) fn text(
        &self,
        backend: &impl Transport,
        https_port: Option<u16>,
        request: Request,
    ) -> Result<String> {
        String::from_utf8(self.send(backend, https_port, request)?)
            .map_err(|_| "Invalid UTF-8 from host".into())
    }

    /// HTTP serverinfo is for discovery and pairing only.
    pub fn probe(&self, backend: &impl Transport) -> Result<ServerInfo> {
        let xml = self.text(backend, None, Request::server_info(false, self.route))?;
        let mut metadata = host::parse_server_info(&xml)?;
        metadata.paired = false;
        metadata.permission = Some(0);
        metadata.server_commands.clear();
        Ok(metadata)
    }

    pub fn connect<T: Transport>(&self, pinned: T) -> Result<Connected<T>> {
        self.connect_cancellable(pinned, &Default::default())
    }

    pub fn connect_cancellable<T: Transport>(
        &self,
        pinned: T,
        cancel: &crate::pair::Cancellation,
    ) -> Result<Connected<T>> {
        let probe = match self.probe(&Interruptible(&pinned, cancel)) {
            Ok(probe) => probe,
            Err(error) => {
                self.diagnose_unavailable(&pinned, cancel, error.as_ref())?;
                return Err(error);
            }
        };
        self.connect_probed(pinned, probe.https_port, cancel)
    }

    // Only translate failures at the interactive connection boundary.
    // Protocol and recovery callers still need typed transport errors.
    pub(crate) fn connect_host<T: Transport>(
        &self,
        pinned: T,
        cancel: &crate::pair::Cancellation,
    ) -> Result<Connected<T>> {
        if self.route == Route::Direct {
            return self.connect_cancellable(pinned, cancel);
        }
        let info = self
            .probe(&Interruptible(&pinned, cancel))
            .map_err(|e| self.vpn_error(e, self.address.http_port(), false))?;
        self.connect_probed(pinned, info.https_port, cancel)
            .map_err(|e| self.vpn_error(e, info.https_port, true))
    }

    fn vpn_error(
        &self,
        error: Box<dyn std::error::Error + Send + Sync>,
        port: u16,
        https: bool,
    ) -> Box<dyn std::error::Error + Send + Sync> {
        use artemis_transport::Error;
        if self.route == Route::Direct {
            return error;
        }
        match error.downcast_ref::<Error>() {
            Some(Error::Connection | Error::Timeout) if https => {
                format!("VPN reached PC. Check Sunshine HTTPS on port {port}.").into()
            }
            Some(Error::Connection | Error::Timeout) => {
                format!("VPN cannot reach PC on port {port}. Check Sunshine and Mesh Network.")
                    .into()
            }
            Some(Error::CertificateRejected) => {
                "Certificate mismatch. Check the saved IP before pairing again.".into()
            }
            _ => error,
        }
    }

    // Preserve the original error unless a previously pinned health service
    // is reachable. A fresh host has no trusted identity for this check.
    fn diagnose_unavailable<T: Transport>(
        &self,
        pinned: &T,
        cancel: &crate::pair::Cancellation,
        error: &(dyn std::error::Error + 'static),
    ) -> Result<()> {
        use artemis_transport::Error::{Connection, Status, Timeout};
        cancel.check()?;
        if self.route != Route::Direct
            || !matches!(
                error.downcast_ref(),
                Some(Connection | Timeout | Status(404 | 503))
            )
        {
            return Ok(());
        }
        let Some(guest) = pinned.identity_guest() else {
            return Ok(());
        };
        let health = host::IdentityProbe::PunktfunkHealth;
        let reply = self.send(
            &Interruptible(&guest, cancel),
            Some(health.port()),
            health.request(),
        );
        cancel.check()?;
        if reply.is_ok_and(|body| health.parse(200, &body).is_some()) {
            return Err(host::PUNKTFUNK_GAMESTREAM_REQUIRED.into());
        }
        Ok(())
    }

    pub(crate) fn connect_probed<T: Transport>(
        &self,
        pinned: T,
        https_port: u16,
        cancel: &crate::pair::Cancellation,
    ) -> Result<Connected<T>> {
        cancel.check()?;
        let xml = self.text(
            &Interruptible(&pinned, cancel),
            Some(https_port),
            Request::server_info(true, self.route),
        )?;
        // Foundation Sunshine can return HTTP 200 with a GameStream 401
        // for a revoked client. Only interpret this on pinned HTTPS.
        let info = match host::parse_server_info(&xml) {
            Err(host::Error::Host { code: 401, .. }) => return Err(PairingRequired.into()),
            other => other?,
        };
        if !info.paired {
            return Err(PairingRequired.into());
        }
        Ok(Connected {
            endpoint: self.clone(),
            transport: pinned,
            info,
            probed_kind: None,
        })
    }
}

#[derive(Clone)]
pub struct Connected<T: Transport> {
    endpoint: Endpoint,
    transport: T,
    info: ServerInfo,
    // Bound to this pinned connection and its worker/restart clones. A new
    // connection must earn its own hint, even for the same saved address.
    probed_kind: Option<host::HostKind>,
}

mod connection_test;
#[cfg(any(target_os = "horizon", test))]
mod identity;
pub use connection_test::{ConnectionTestProgress, ConnectionTestResult, ConnectionTestStage};

struct PreparedRequest {
    url: String,
    request: Request,
    checked: Option<std::net::IpAddr>,
    #[cfg(feature = "switch-usb-probe")]
    scheme: &'static str,
    #[cfg(feature = "switch-usb-probe")]
    local: u16,
    #[cfg(feature = "switch-usb-probe")]
    usb: bool,
}

impl<T: Transport> Connected<T> {
    #[cfg(all(
        feature = "native-stream",
        any(feature = "switch-remote", feature = "switch-tailscale")
    ))]
    pub(crate) fn stream_ports(&self) -> Result<artemis_remote::StreamPorts> {
        #[cfg(feature = "switch-usb-probe")]
        if let Some(path) = &self.endpoint.direct_path {
            if path.is_usb() {
                path.check_usb(None)?;
                return artemis_remote::StreamPorts::usb(self.address().http_port())
                    .map_err(|_| "Could not bind USB stream ports".into());
            }
        }
        match (&self.endpoint.relay, self.route()) {
            (None, Route::Direct) => artemis_remote::StreamPorts::direct(self.stream_address())
                .map_err(|_| "Could not bind stream address".into()),
            (Some(relay), Route::Loopback | Route::NetBird) => relay.clone().stream_ports(),
            _ => Err("Inconsistent stream route".into()),
        }
    }

    pub fn route(&self) -> Route {
        self.endpoint.route
    }
    pub fn address(&self) -> &Address {
        &self.endpoint.address
    }
    #[cfg(all(
        feature = "switch-usb-probe",
        target_os = "horizon",
        feature = "switch-media"
    ))]
    pub(crate) fn uses_usb(&self) -> bool {
        self.endpoint
            .direct_path
            .as_ref()
            .is_some_and(|p| p.is_usb())
    }

    #[cfg(all(feature = "switch-usb-probe", feature = "native-stream"))]
    pub(crate) fn usb_detached(&self) -> bool {
        self.endpoint
            .direct_path
            .as_ref()
            .is_some_and(|p| p.is_usb() && p.check_usb(None).is_err())
    }

    pub fn stream_address(&self) -> &str {
        if self.endpoint.relay.is_some() {
            "127.0.0.1"
        } else if let Some(path) = &self.endpoint.direct_path {
            path.stream_host()
        } else {
            self.address().host()
        }
    }
    pub fn info(&self) -> &ServerInfo {
        &self.info
    }

    /// Update the menu's clone from its own stream worker, retaining the
    /// pinned transport and route used for clipboard operations.
    #[cfg(any(test, all(target_os = "horizon", feature = "switch-media")))]
    pub(crate) fn install_negotiated_info(&mut self, info: &ServerInfo) {
        self.info.clone_from(info);
    }

    fn narrow_inferred_apollo(&mut self) {
        use host::HostKind::{Apollo, Punktfunk, Vibeshine};
        let Some(kind @ (Vibeshine | Punktfunk)) = self.probed_kind else {
            return;
        };
        // Probe eligibility excludes explicit GameStream branding and relays.
        // Only replace inferred Apollo, never upgrade ordinary Sunshine to
        // Vibeshine's extended launch or grant permissions from web metadata.
        if self.info.kind == Apollo && !self.info.identity_probes(self.route()).is_empty() {
            self.info.kind = kind;
        }
    }

    /// The stream worker confirmed that this app started. Mirror the running
    /// identity on the UI's pinned connection, preserving an existing session
    /// UUID. negotiate() must still revalidate both the app and session before
    /// a restart. In particular, an idle host cannot receive another /launch.
    pub fn after_stream_started(&self, app: &App) -> Result<Self>
    where
        T: Clone,
    {
        if app.id <= 0 || (self.info.current_game != 0 && self.info.current_game != app.id) {
            return Err("Unexpected running application".into());
        }
        let mut running = self.clone();
        if running.info.current_game == 0 {
            running.info.current_game = app.id;
            running.info.current_game_uuid.clone_from(&app.uuid);
        }
        Ok(running)
    }

    /// Apollo reports the running app's catalog UUID. An ID may be reused
    /// after a catalog edit. Older hosts can omit either UUID.
    pub(crate) fn running_matches(&self, app: &App) -> bool {
        app.id > 0
            && self.info.current_game == app.id
            && (self.info.current_game_uuid.is_empty()
                || app.uuid.is_empty()
                || self.info.current_game_uuid == app.uuid)
    }

    /// /cancel has no app selector. Recheck the original selection and then
    /// the pinned session on the established route within one shutdown budget.
    pub fn cancel_on_exit(&mut self, app: &App) -> Result<()> {
        use std::time::{Duration, Instant};
        if !self.running_matches(app) {
            return Err("No confirmed stream to quit".into());
        }
        let budget = Duration::from_secs(2);
        let start = Instant::now();
        let exit_request = |mut request: Request| -> Result<String> {
            let remaining = budget.saturating_sub(start.elapsed());
            request.timeout_ms = remaining.min(budget / 3).as_millis() as u32;
            if request.timeout_ms == 0 {
                return Err("Exit check timed out".into());
            }
            let bytes = self.endpoint.send_request(
                &self.transport,
                Some(self.info.https_port),
                request,
                true,
            )?;
            Ok(String::from_utf8(bytes)?)
        };
        let apps = host::parse_app_list(&exit_request(Request::app_list(self.route()))?)?;
        // A reordered catalog is harmless. A reused ID or a second entry
        // claiming the selected UUID leaves the application ambiguous.
        if app.resolve_in(&apps).is_none() {
            return Err("Application changed before exit".into());
        }
        let fresh =
            host::parse_server_info(&exit_request(Request::server_info(true, self.route()))?)?;
        if !fresh.paired
            || fresh.current_game != self.info.current_game
            || fresh.current_game_uuid != self.info.current_game_uuid
        {
            return Err("Host session changed before exit".into());
        }
        let response = exit_request(Request::cancel(self.route()))?;
        self.finish_cancel(&response)
    }

    fn text(&self, request: Request) -> Result<String> {
        self.endpoint
            .text(&self.transport, Some(self.info.https_port), request)
    }
    pub fn apps(&self) -> Result<Vec<App>> {
        self.apps_cancellable(&Default::default())
    }
    pub fn apps_cancellable(&self, cancel: &crate::pair::Cancellation) -> Result<Vec<App>> {
        Ok(host::parse_app_list(&self.endpoint.text(
            &Interruptible(&self.transport, cancel),
            Some(self.info.https_port),
            Request::app_list(self.endpoint.route),
        )?)?)
    }
    /// The native streaming engine must receive this same freshly generated key.
    pub fn launch(
        &mut self,
        options: &host::LaunchOptions,
        key: &[u8; 16],
        common_query: &str,
    ) -> Result<host::Session> {
        self.launch_cancellable(options, key, common_query, &Default::default())
    }

    pub fn launch_cancellable(
        &mut self,
        options: &host::LaunchOptions,
        key: &[u8; 16],
        common_query: &str,
        cancel: &crate::pair::Cancellation,
    ) -> Result<host::Session> {
        let uuid = options
            .apollo
            .as_ref()
            .map(|a| a.app_uuid.as_str())
            .filter(|s| !s.is_empty());
        let app_uuid = self.revalidate_launch(options.app_id, None, uuid, cancel)?;
        self.issue_launch(options, app_uuid, key, common_query, cancel, || {})
    }

    /// /resume and /cancel have no app selector. Recheck the selected entry
    /// and then the running session over the same pinned channel.
    /// In particular, a stale resume must never turn into a fresh launch.
    pub(crate) fn revalidate_launch(
        &mut self,
        id: i32,
        expected: Option<&App>,
        uuid: Option<&str>,
        cancel: &crate::pair::Cancellation,
    ) -> Result<String> {
        cancel.check()?;
        if id <= 0 || (self.info.current_game != 0 && self.info.current_game != id) {
            return Err("Invalid app or another app is running".into());
        }
        let apps = self.apps_cancellable(cancel)?;
        let app = App::unique(&apps, id).ok_or_else(|| {
            if apps.iter().any(|app| app.id == id) {
                "Application changed. Refresh and try again."
            } else {
                "Application removed. Refresh and try again."
            }
        })?;
        if expected.is_some_and(|a| a.id != id || a.name != app.name || a.uuid != app.uuid)
            || uuid.is_some_and(|v| v != app.uuid)
        {
            return Err("Application changed. Refresh and try again.".into());
        }
        cancel.check()?;
        let xml = self.endpoint.text(
            &Interruptible(&self.transport, cancel),
            Some(self.info.https_port),
            Request::server_info(true, self.endpoint.route),
        )?;
        let fresh = host::parse_server_info(&xml)?;
        cancel.check()?;
        if !fresh.paired
            || fresh.current_game != self.info.current_game
            || fresh.current_game_uuid != self.info.current_game_uuid
        {
            return Err("Host session changed. Refresh and try again.".into());
        }
        self.info = fresh;
        self.narrow_inferred_apollo();
        Ok(app.uuid.clone())
    }

    pub(crate) fn issue_launch(
        &mut self,
        options: &host::LaunchOptions,
        app_uuid: String,
        key: &[u8; 16],
        common_query: &str,
        cancel: &crate::pair::Cancellation,
        accepted: impl FnOnce(),
    ) -> Result<host::Session> {
        cancel.check()?;
        let route = self.endpoint.route;
        if self.info.current_game != 0 && self.info.current_game != options.app_id {
            return Err("Quit the current application before launching another".into());
        }
        let request = Request::launch(&self.info, options, key, common_query, route)?;
        let resuming = self.info.current_game != 0;
        let xml = self.endpoint.text(
            &Interruptible(&self.transport, cancel),
            Some(self.info.https_port),
            request,
        )?;
        let ack = host::LaunchAck::parse(&xml, resuming)?;
        // Keep the transport's direct socket binding but rewrite the RTSP
        // authority to the same local relay used for HTTPS.
        let session_route = route;
        #[cfg(feature = "switch-usb-probe")]
        let session_route = if self
            .endpoint
            .direct_path
            .as_ref()
            .is_some_and(|path| path.is_usb())
        {
            Route::Loopback
        } else {
            session_route
        };
        let session = ack.session(session_route, self.endpoint.address.http_port());
        // A new app was started even if the RTSP URL or local listener fails.
        // Do not claim an existing session on an unusable /resume response.
        if !resuming {
            self.info.current_game = options.app_id;
            self.info.current_game_uuid = app_uuid;
        }
        if !resuming || session.is_ok() {
            accepted();
        }
        let mut session = session?;
        // Connection.c falls back to 48010 without a URL. A direct host
        // or mirrored tunnel with a custom base needs the offset port even
        // when /resume omits sessionUrl0. NetBird keeps its fixed listener.
        let port = session.remote_rtsp_port;
        if session.url.is_none() && route != Route::NetBird && port != artemis_remote::ports::RTSP {
            // Match performRtspHandshake's URL scheme on older GFE builds.
            let enet = (5..=7).contains(&self.info.major_version)
                && self
                    .info
                    .app_version
                    .split('.')
                    .nth(2)
                    .and_then(|s| s.parse::<u32>().ok())
                    .is_some_and(|build| build < 404);
            let scheme = if enet { "rtspru" } else { "rtsp" };
            let host = self.stream_address();
            session.url = Some(if host.contains(':') {
                format!("{scheme}://[{host}]:{port}")
            } else {
                format!("{scheme}://{host}:{port}")
            });
        }
        if let Some(path) = &self.endpoint.direct_path {
            path.checked_ip()?;
            #[cfg(feature = "switch-usb-probe")]
            path.check_usb(Some(crate::usb::Service::Rtsp(port)))?;
        }
        if let Some(relay) = &self.endpoint.relay {
            let local = if route == Route::NetBird {
                48010
            } else {
                session.remote_rtsp_port
            };
            let remote = if session.remote_rtsp_port == 0 {
                self.endpoint
                    .address
                    .http_port()
                    .checked_add(21)
                    .ok_or("Invalid RTSP port")?
            } else {
                session.remote_rtsp_port
            };
            relay.map_tcp(local, remote)?;
            relay.prepare_for_streaming()?;
        }
        Ok(session)
    }
    pub fn box_art(&self, id: i32) -> Result<Vec<u8>> {
        self.box_art_cancellable(id, &Default::default())
    }
    pub fn box_art_cancellable(
        &self,
        id: i32,
        cancel: &crate::pair::Cancellation,
    ) -> Result<Vec<u8>> {
        self.endpoint.send(
            &Interruptible(&self.transport, cancel),
            Some(self.info.https_port),
            Request::box_art(id, self.endpoint.route),
        )
    }
    pub fn cancel(&mut self) -> Result<()> {
        let response = self.text(Request::cancel(self.endpoint.route))?;
        self.finish_cancel(&response)
    }
    fn finish_cancel(&mut self, response: &str) -> Result<()> {
        host::parse_cancel(response)?;
        self.info.current_game = 0;
        self.info.current_game_uuid.clear();
        Ok(())
    }
    pub fn clipboard(&self) -> Result<String> {
        self.clipboard_cancellable(&Default::default())
    }
    pub(crate) fn clipboard_cancellable(
        &self,
        cancel: &crate::pair::Cancellation,
    ) -> Result<String> {
        self.endpoint.text(
            &Interruptible(&self.transport, cancel),
            Some(self.info.https_port),
            Request::clipboard_get(&self.info, self.endpoint.route)?,
        )
    }
    pub fn set_clipboard(&self, text: &str) -> Result<()> {
        self.set_clipboard_cancellable(text, &Default::default())
    }
    pub(crate) fn set_clipboard_cancellable(
        &self,
        text: &str,
        cancel: &crate::pair::Cancellation,
    ) -> Result<()> {
        self.endpoint.send(
            &Interruptible(&self.transport, cancel),
            Some(self.info.https_port),
            Request::clipboard_set(&self.info, text, self.endpoint.route)?,
        )?;
        Ok(())
    }
}
