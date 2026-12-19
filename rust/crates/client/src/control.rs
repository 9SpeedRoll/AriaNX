//! GameStream control plane. Only a pinned TLS connection may supply
//! permissions, report pairing success or issue application commands.
use crate::address::Address;
use artemis_host::{self as host, App, Request, Route, ServerInfo};
use std::sync::Arc;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// A backend must reject untrusted TLS peers, all non-2xx statuses, redirects, oversized bodies
/// and timeouts. Neither request URLs nor response contents should be logged.
pub trait Transport {
    fn send(&self, url: &str, request: &Request) -> Result<Vec<u8>>;
    fn send_cancellable(
        &self,
        url: &str,
        request: &Request,
        cancel: &crate::pair::Cancellation,
    ) -> Result<Vec<u8>> {
        cancel.check()?;
        self.send(url, request)
    }
}

pub(crate) struct Interruptible<'a, T>(pub &'a T, pub &'a crate::pair::Cancellation);

impl<T: Transport> Transport for Interruptible<'_, T> {
    fn send(&self, url: &str, request: &Request) -> Result<Vec<u8>> {
        self.0.send_cancellable(url, request, self.1)
    }
}

/// Holds the route lease. A failed mapping must abort the request before dialing.
pub trait Relay: Send + Sync {
    fn map_tcp(&self, local: u16, remote: u16) -> Result<()>;
}

#[derive(Clone)]
pub struct Endpoint {
    pub address: Address,
    route: Route,
    relay: Option<Arc<dyn Relay>>,
}

impl Endpoint {
    pub fn direct(address: Address) -> Self {
        Self {
            address,
            route: Route::Direct,
            relay: None,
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
        })
    }

    fn send(
        &self,
        backend: &impl Transport,
        https_port: Option<u16>,
        request: Request,
    ) -> Result<Vec<u8>> {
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
            relay.map_tcp(local, remote)?;
            format!("127.0.0.1:{local}")
        } else {
            self.address.authority(local)
        };
        let url = format!("{scheme}://{authority}{}", request.path);
        let bytes = backend.send(&url, &request)?;
        if bytes.len() > request.max_response_bytes {
            return Err(host::Error::ResponseTooLarge.into());
        }
        Ok(bytes)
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
        let backend = Interruptible(&pinned, cancel);
        let probe = self.probe(&backend)?;
        let xml = self.text(
            &backend,
            Some(probe.https_port),
            Request::server_info(true, self.route),
        )?;
        let info = host::parse_server_info(&xml)?;
        if !info.paired {
            return Err("Pairing required".into());
        }
        Ok(Connected {
            endpoint: self.clone(),
            transport: pinned,
            info,
        })
    }
}

pub struct Connected<T: Transport> {
    endpoint: Endpoint,
    transport: T,
    info: ServerInfo,
}

impl<T: Transport> Connected<T> {
    pub fn info(&self) -> &ServerInfo {
        &self.info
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
        let route = self.endpoint.route;
        if self.info.current_game != 0 && self.info.current_game != options.app_id {
            return Err("Quit the current application before launching another".into());
        }
        let request = Request::launch(&self.info, options, key, common_query, route)?;
        let session = host::parse_launch(
            &self.text(request)?,
            route,
            self.endpoint.address.http_port(),
        )?;
        // The host accepted launch. A retry must resume that app even when
        // preparing its local RTSP listener fails below.
        self.info.current_game = options.app_id;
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
        }
        Ok(session)
    }
    pub fn box_art(&self, id: i32) -> Result<Vec<u8>> {
        self.endpoint.send(
            &self.transport,
            Some(self.info.https_port),
            Request::box_art(id, self.endpoint.route),
        )
    }
    pub fn cancel(&mut self) -> Result<()> {
        host::parse_cancel(&self.text(Request::cancel(self.endpoint.route))?)?;
        self.info.current_game = 0;
        self.info.current_game_uuid.clear();
        Ok(())
    }
    pub fn clipboard(&self) -> Result<String> {
        self.text(Request::clipboard_get(&self.info, self.endpoint.route)?)
    }
    pub fn set_clipboard(&self, text: &str) -> Result<()> {
        self.endpoint.send(
            &self.transport,
            Some(self.info.https_port),
            Request::clipboard_set(&self.info, text, self.endpoint.route)?,
        )?;
        Ok(())
    }
}
