//! Five-stage GameStream pairing. The UI owns a clone of the cancellation token.
//! The worker publishes the authenticated pin only if it wins the completion race.
use crate::control::{Endpoint, Interruptible, Result, Transport};
use artemis_host::{parse_pair, PairStep, Request};
use artemis_pairing::{Identity, Pairing};
use std::sync::{Arc, OnceLock};

/// A new generation is installed on every observed network transition. A
/// reconnect to the same address cannot make an older token current again.
#[derive(Clone, Default)]
pub(crate) struct Link(Arc<OnceLock<()>>);

impl Link {
    pub(crate) fn invalidate(&self) {
        let _ = self.0.set(());
    }

    pub(crate) fn retire(&mut self) {
        self.invalidate();
        *self = Self::default();
    }

    pub(crate) fn token(&self) -> Cancellation {
        Cancellation {
            link: self.clone(),
            ..Default::default()
        }
    }
}

#[derive(Clone, Default)]
pub struct Cancellation {
    link: Link,
    pub(crate) interrupt: artemis_transport::SocketInterrupt,
    claimed: Arc<OnceLock<()>>,
    pub(crate) progress: Arc<Progress>,
    outcome: Arc<OnceLock<bool>>,
}

/// A one-way record for the app thread. No request data or host text.
#[derive(Default)]
pub(crate) struct Progress {
    // Only a new address or bounded slow operation extends the browser watchdog.
    read_deadline: std::sync::Mutex<Option<std::time::Instant>>,
    pub(crate) retry_probe: OnceLock<()>,
    pub(crate) alternate: OnceLock<()>,
    pub(crate) acquiring: OnceLock<()>,
    pub(crate) leased: OnceLock<()>,
    pub(crate) sending: OnceLock<()>,
    requested: OnceLock<()>,
    certificate: OnceLock<()>,
    accepted: OnceLock<()>,
    verified: OnceLock<()>,
    lost_reply: OnceLock<()>,
    cleanup: OnceLock<()>,
}

impl Progress {
    pub(crate) fn allow_read(&self, seconds: u64) {
        *self.read_deadline.lock().unwrap() =
            Some(std::time::Instant::now() + std::time::Duration::from_secs(seconds));
    }

    pub(crate) fn read_in_budget(&self, now: std::time::Instant) -> bool {
        // A concurrent update is progress. Check again on the next UI tick.
        self.read_deadline
            .try_lock()
            .map_or(true, |deadline| deadline.is_some_and(|end| now < end))
    }

    pub(crate) fn host_stage(&self) -> &'static str {
        if self.alternate.get().is_some() {
            "pinned HTTPS by name"
        } else if self.retry_probe.get().is_some() {
            "HTTP retry"
        } else if self.sending.get().is_some() {
            "HTTP transport"
        } else if self.leased.get().is_some() {
            "VPN mapping"
        } else if self.acquiring.get().is_some() {
            "VPN lease"
        } else {
            "selecting route"
        }
    }

    pub(crate) fn summary(&self) -> String {
        let step = if self.verified.get().is_some() {
            "verified"
        } else if self.accepted.get().is_some() {
            "awaiting HTTPS confirmation"
        } else if self.certificate.get().is_some() {
            "checking proof"
        } else if self.requested.get().is_some() {
            "requesting certificate"
        } else {
            "checking PC"
        };
        format!(
            "stage={step} reply_lost={} cleanup_requested={}",
            self.lost_reply.get().is_some(),
            self.cleanup.get().is_some()
        )
    }
}

impl Cancellation {
    pub(crate) fn requesting_pin(&self) -> bool {
        self.progress.requested.get().is_some()
    }

    /// Progress only. This is not proof of a successful pairing.
    pub(crate) fn verifying(&self) -> bool {
        self.progress.certificate.get().is_some()
    }

    // The UI may retire a read-only quit check only if it wins this race.
    // Once committed, /cancel must finish and its result must be reconciled.
    pub(crate) fn commit_quit(&self) -> Result<()> {
        self.check()?;
        self.outcome.set(false).map_err(|_| "Quit cancelled")?;
        self.check()
    }

    pub(crate) fn committed(&self) -> bool {
        self.outcome.get() == Some(&false)
    }

    pub fn cancel(&self) -> bool {
        if self.outcome.set(true).is_err() {
            return false;
        }
        self.interrupt.shutdown();
        true
    }
    pub(crate) fn stale_link(&self) -> bool {
        self.link.0.get().is_some()
    }
    pub fn cancelled(&self) -> bool {
        self.stale_link() || self.outcome.get() == Some(&true)
    }
    fn claim(&self) -> Result<()> {
        self.claimed
            .set(())
            .map_err(|_| "Pairing token already used")?;
        self.check()
    }
    pub(crate) fn check(&self) -> Result<()> {
        if self.cancelled() {
            Err("Pairing cancelled".into())
        } else {
            Ok(())
        }
    }
}

/// Return a four-digit code without modulo bias. Display only in the pairing UI.
pub fn generate_pin() -> Result<String> {
    loop {
        let mut random = [0; 2];
        getrandom::fill(&mut random).map_err(|_| "PIN generation failed")?;
        let value = u16::from_le_bytes(random);
        if value < 60000 {
            return Ok(format!("{:04}", value % 10000));
        }
    }
}

/// Repair needs evidence from the previous pinned connection. Network
/// errors, including an interrupted TLS handshake, are never that evidence.
pub(crate) fn can_review(error: &(dyn std::error::Error + 'static)) -> bool {
    error.is::<crate::control::PairingRequired>()
        || matches!(
            error.downcast_ref::<artemis_transport::Error>(),
            Some(artemis_transport::Error::CertificateRejected)
        )
}

// The TLS leaf and client certificate are verified separately. Treat any
// conflicting metadata as a veto, including identifiers hidden on one side.
fn same_host(before: &artemis_host::ServerInfo, after: &artemis_host::ServerInfo) -> bool {
    use artemis_discovery::wol::normalize_mac_address as mac;
    after.pairing_fields_unambiguous
        && !before.hostname.trim().is_empty()
        && before.hostname == after.hostname
        && before.unique_id == after.unique_id
        && before.app_version == after.app_version
        && before.https_port == after.https_port
        && match mac(&before.mac) {
            Some(address) => mac(&after.mac) == Some(address),
            None => matches!(
                before.mac.trim(),
                "" | "00:00:00:00:00:00" | "000000000000" | "00-00-00-00-00-00"
            ),
        }
}

// Creating settings.json on first boot would disable legacy import. Keep the
// random seed stable until the user saves settings or adds their first host.
pub(crate) fn default_pairing_name(home: &std::path::Path) -> Result<String> {
    use std::io::Read;
    let path = home.join("pairing-name.seed");
    let mut seed = [0; 8];
    if let Ok(Some(mut file)) = artemis_settings::open_saved(&path) {
        if file.read_exact(&mut seed).is_ok() {
            return Ok(pairing_name(u64::from_le_bytes(seed)));
        }
    }
    getrandom::fill(&mut seed).map_err(|_| "Cannot generate pairing name")?;
    // A read-only card must still be able to open existing hosts.
    if std::fs::create_dir_all(home).is_ok() {
        let _ = artemis_settings::replace_file(&path, &seed);
    }
    Ok(pairing_name(u64::from_le_bytes(seed)))
}

fn pairing_name(mut seed: u64) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut name = String::from("AriaNX-");
    for _ in 0..7 {
        name.push(char::from(ALPHABET[(seed & 31) as usize]));
        seed >>= 5;
    }
    name
}

impl Endpoint {
    pub fn pair<T: Transport>(
        &self,
        plain: &impl Transport,
        identity: &Identity,
        pin: &str,
        cancel: Cancellation,
        authenticated: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<Vec<u8>> {
        self.pair_checked(plain, identity, pin, cancel, None, authenticated)
    }

    pub(crate) fn pair_checked<T: Transport>(
        &self,
        plain: &impl Transport,
        identity: &Identity,
        pin: &str,
        cancel: Cancellation,
        previous: Option<T>,
        authenticated: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<Vec<u8>> {
        self.pair_with_probe(
            plain,
            identity,
            pin,
            cancel,
            previous,
            authenticated,
            None,
            "",
        )
    }

    /// Only a fresh Add operation passes its immediately preceding discovery
    /// result, together with the original endpoint and live route lease.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn pair_with_probe<T: Transport>(
        &self,
        plain: &impl Transport,
        identity: &Identity,
        pin: &str,
        cancel: Cancellation,
        previous: Option<T>,
        authenticated: impl FnOnce(&[u8]) -> Result<T>,
        probe: Option<artemis_host::ServerInfo>,
        name: &str,
    ) -> Result<Vec<u8>> {
        cancel.claim()?;
        // Bind all five steps and failure cleanup to this exact identity. An
        // unauthenticated /unpair must never target the original Switch client.
        let id = crate::credentials::client_id(identity.cert_pem());
        // Standalone callers without a settings library reuse their random identity.
        let fallback;
        let name = if name.is_empty() {
            fallback = pairing_name(id);
            &fallback
        } else {
            name
        };
        let repair = previous.is_some();
        let mut started = false;
        let mut lost_reply = false;
        let result = (|| -> Result<Vec<u8>> {
            let backend = Interruptible(plain, &cancel);
            let info = match probe {
                Some(info) => info,
                None => self.probe(&backend)?,
            };
            if info.current_game != 0 {
                return Err("Close the running game before pairing".into());
            }
            if let Some(pinned) = previous {
                // gs_pair refuses an already-paired host. HTTP deliberately
                // hides PairStatus, so check the final port over pinned TLS
                // before any step that can trigger failure cleanup.
                match self.connect_probed(pinned, info.https_port, &cancel) {
                    Ok(_) => return Err("This host is already paired. Choose Connect.".into()),
                    Err(error) if can_review(error.as_ref()) => cancel.check()?,
                    Err(error) => return Err(error),
                }
            }
            let mut pairing = Pairing::new(identity, pin, info.major_version)?;
            let mut exchange = |step: PairStep<'_>| -> Result<Vec<u8>> {
                cancel.check()?;
                started = true;
                let xml =
                    self.text(&backend, None, Request::pair(step, name).with_client_id(id))?;
                cancel.check()?;
                Ok(parse_pair(&xml, step)?)
            };
            let _ = cancel.progress.requested.set(());
            let cert = exchange(PairStep::ServerCert {
                salt: pairing.salt(),
                client_cert: identity.cert_pem(),
            })?;
            // The host has answered the PIN request. Retire the prompt while
            // we check its proof and wait for the authenticated final reply.
            let _ = cancel.progress.certificate.set(());
            let challenge = pairing.challenge(&cert)?;
            let response = exchange(PairStep::ClientChallenge(&challenge))?;
            let proof = pairing.respond(&response)?;
            let secret = exchange(PairStep::ServerChallengeResponse(&proof))?;
            let client_secret = pairing.finish(&secret)?;
            exchange(PairStep::ClientPairingSecret(&client_secret))?;
            let _ = cancel.progress.accepted.set(());
            let der = pairing.server_der()?;
            let tls = authenticated(der)?;
            cancel.check()?;
            match self.text(
                &Interruptible(&tls, &cancel),
                Some(info.https_port),
                Request::pair(PairStep::PairChallenge, name).with_client_id(id),
            ) {
                Ok(xml) => {
                    parse_pair(&xml, PairStep::PairChallenge)?;
                }
                Err(error)
                    if !repair
                        && matches!(
                            error.downcast_ref(),
                            Some(artemis_transport::Error::PairReplyLost)
                        ) =>
                {
                    // The proof and client secret were already accepted. Query
                    // only the original pinned HTTPS endpoint, never replay PIN
                    // steps, inspect plain HTTP status, or try another route.
                    lost_reply = true;
                    let _ = cancel.progress.lost_reply.set(());
                    cancel.check()?;
                    let verified = info.pairing_fields_unambiguous
                        && tls.client_id() == Some(id)
                        && self
                            .connect_probed(tls, info.https_port, &cancel)
                            .is_ok_and(|host| same_host(&info, host.info()));
                    cancel.check()?;
                    if !verified {
                        return Err(
                            "Final host confirmation was inconclusive. Check pairing on the host."
                                .into(),
                        );
                    }
                }
                Err(error) => return Err(error),
            }
            Ok(der.to_vec())
        })();
        let completed = cancel.outcome.set(false).is_ok();
        if result.is_ok() {
            let _ = cancel.progress.verified.set(());
        }
        // A lost final response alone must not undo a possible success.
        // Explicit cancellation still releases the pending exchange.
        // During repair, ambiguous errors also leave the old pairing intact.
        let release = !lost_reply
            && result.as_ref().is_err_and(|error| {
                !repair
                    || error.is::<artemis_pairing::Error>()
                    || matches!(error.downcast_ref(), Some(artemis_host::Error::Rejected(_)))
            });
        if started && (!completed || release) && !cancel.stale_link() {
            // An ordinary Back should release the exchange. Never send cleanup
            // to the same local address on a replacement network.
            let cleanup = cancel.link.token();
            let _ = cancel.progress.cleanup.set(());
            let _ = self.text(
                &Interruptible(plain, &cleanup),
                None,
                Request::unpair().with_client_id(id),
            );
        }
        if !completed || cancel.stale_link() {
            return Err("Pairing cancelled".into());
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Server {
        paths: RefCell<Vec<String>>,
        cancel: Option<Cancellation>,
    }
    impl Transport for Server {
        fn send(&self, _: &str, r: &Request) -> Result<Vec<u8>> {
            let path = r.path.split('?').next().unwrap();
            self.paths.borrow_mut().push(path.to_owned());
            Ok(match path {
                "/serverinfo" => include_bytes!("../../host/tests/server.xml").to_vec(),
                "/pair" => {
                    if let Some(token) = &self.cancel {
                        token.cancel();
                    }
                    br#"<root status_code="200"><paired>0</paired></root>"#.to_vec()
                }
                "/unpair" => vec![],
                _ => panic!("unexpected request"),
            })
        }
    }

    #[test]
    fn recovery_requires_an_unambiguous_host_after_verifying_the_certificates() {
        let xml = include_str!("../../host/tests/server.xml");
        let parse = |s: &str| artemis_host::parse_server_info(s).unwrap();
        let original = parse(xml);
        let masked = parse(&xml.replace("00:01:02:03:04:05", "00:00:00:00:00:00"));
        assert!(same_host(&masked, &original));
        assert!(!same_host(&original, &masked));
        let unnamed = parse(&xml.replace("Studio PC", " "));
        assert!(!same_host(&unnamed, &unnamed));
        for other in [
            xml.replace("Studio PC", "Other PC"),
            xml.replace("00:01:02:03:04:05", "00:01:02:03:04:06"),
            xml.replace("47984", "50000"),
            xml.replace("7.1.431.-1", "7.1.412.-1"),
            xml.replace("</root>", "<uniqueid>new</uniqueid></root>"),
        ] {
            assert!(!same_host(&original, &parse(&other)));
        }
    }

    #[test]
    fn link_change_suppresses_cleanup_on_the_new_lan() {
        struct Switch(RefCell<Link>);
        impl Transport for Switch {
            fn send(&self, _: &str, req: &Request) -> Result<Vec<u8>> {
                if req.path.starts_with("/serverinfo") {
                    return Ok(include_bytes!("../../host/tests/server.xml").to_vec());
                }
                assert!(
                    req.path.starts_with("/pair?"),
                    "unexpected cleanup on a replacement LAN"
                );
                self.0.borrow_mut().retire();
                Ok(Vec::new())
            }
        }
        let server = Switch(RefCell::new(Link::default()));
        let token = server.0.borrow().token();
        let identity = Identity::generate().unwrap();
        let endpoint = Endpoint::direct("test".parse().unwrap());
        assert!(endpoint
            .pair(
                &server,
                &identity,
                "0472",
                token.clone(),
                |_| -> Result<Switch> { panic!() }
            )
            .is_err());
        assert!(token.stale_link() && token.cancelled());
        assert!(!server.0.borrow().token().cancelled());
    }

    #[test]
    fn rejection_and_mid_exchange_cancellation_release_host() {
        let id = Identity::generate().unwrap();
        for mid in [false, true] {
            let token = Cancellation::default();
            let server = Server {
                paths: RefCell::default(),
                cancel: mid.then(|| token.clone()),
            };
            let endpoint = Endpoint::direct("test".parse().unwrap());
            let err = endpoint
                .pair(&server, &id, "0123", token.clone(), |_| -> Result<Server> {
                    panic!("no pin accepted")
                })
                .unwrap_err();
            assert_eq!(token.cancelled(), mid);
            assert!(!token.cancel());
            assert_eq!(
                err.to_string(),
                if mid {
                    "Pairing cancelled"
                } else {
                    "Pairing failed"
                }
            );
            assert_eq!(*server.paths.borrow(), ["/serverinfo", "/pair", "/unpair"]);
        }
    }
    #[test]
    fn repair_does_not_send_unpair_after_a_lost_reply() {
        struct LostReply;
        impl Transport for LostReply {
            fn send(&self, _: &str, request: &Request) -> Result<Vec<u8>> {
                if request.path.starts_with("/serverinfo") {
                    return Ok(include_str!("../../host/tests/server.xml")
                        .replace("PairStatus>1", "PairStatus>0")
                        .into_bytes());
                }
                assert!(request.path.starts_with("/pair?"), "unexpected cleanup");
                Err(artemis_transport::Error::Timeout.into())
            }
        }
        let endpoint = Endpoint::direct("test".parse().unwrap());
        let error = endpoint
            .pair_checked(
                &LostReply,
                &Identity::generate().unwrap(),
                "0123",
                Cancellation::default(),
                Some(LostReply),
                |_| panic!("no certificate received"),
            )
            .unwrap_err();
        assert_eq!(
            error.downcast_ref(),
            Some(&artemis_transport::Error::Timeout)
        );
    }

    #[test]
    fn ui_and_worker_share_one_outcome() {
        let token = Cancellation::default();
        let ui = token.clone();
        assert!(std::thread::spawn(move || ui.cancel()).join().unwrap());
        assert!(token.check().is_err());
        assert!(token.outcome.set(false).is_err());
        let pin = generate_pin().unwrap();
        assert!(pin.len() == 4 && pin.bytes().all(|b| b.is_ascii_digit()));
    }

    #[test]
    fn a_token_can_only_be_claimed_once() {
        let token = Cancellation::default();
        let other = token.clone();
        let worker = std::thread::spawn(move || other.claim().is_ok());
        let claimed = token.claim().is_ok();
        assert_ne!(claimed, worker.join().unwrap());
        token.outcome.set(false).unwrap();
        assert!(token.claim().is_err());
        assert!(!token.cancel());
    }
}
