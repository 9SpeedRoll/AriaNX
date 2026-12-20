//! Resolve once on the host job before route selection. The selected address
//! must be used for both GameStream control and native streaming.
use crate::Error;
use std::{
    net::IpAddr,
    time::{Duration, Instant},
};

/// Blocking. Call from a host worker. Return every address so callers can
/// reject names with conflicting VPN ownership before connecting.
pub fn resolve_for_route(
    host: &str,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<IpAddr>, Error> {
    if cancelled() {
        return Err(Error::Cancelled);
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(vec![ip.to_canonical()]);
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    #[cfg(any(target_os = "horizon", test, feature = "test-switch-transport"))]
    let ips = crate::switch::resolve(host.to_owned(), deadline, Some(cancelled))?;
    #[cfg(not(any(target_os = "horizon", test, feature = "test-switch-transport")))]
    let ips = lookup(host, deadline, cancelled)?;
    if cancelled() {
        return Err(Error::Cancelled);
    }
    if ips.is_empty() {
        return Err(Error::Connection);
    }
    Ok(ips.into_iter().map(|ip| ip.to_canonical()).collect())
}

#[cfg(not(any(target_os = "horizon", test, feature = "test-switch-transport")))]
fn lookup(
    host: &str,
    deadline: Instant,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Vec<IpAddr>, Error> {
    use tokio::{net::lookup_host, runtime, time::timeout};
    if runtime::Handle::try_current().is_ok() {
        return Err(Error::Connection);
    }
    let runtime = runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| Error::Connection)?;
    let result = runtime.block_on(async {
        let pending = lookup_host((host, 0));
        tokio::pin!(pending);
        loop {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            let wait = deadline
                .checked_duration_since(Instant::now())
                .ok_or(Error::Timeout)?;
            if let Ok(addrs) = timeout(wait.min(crate::CANCEL_POLL), pending.as_mut()).await {
                return Ok(addrs
                    .map_err(|_| Error::Connection)?
                    .map(|a| a.ip())
                    .collect());
            }
        }
    });
    runtime.shutdown_background();
    result
}
