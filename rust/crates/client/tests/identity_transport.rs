#![cfg(not(target_os = "horizon"))]

use artemis_client::{control::Transport, desktop::Desktop, pair::Cancellation};
use artemis_host::IdentityProbe;
use artemis_pairing::Identity;
use artemis_transport::Error;
use rustls::pki_types::{pem::PemObject, CertificateDer};

#[test]
fn identity_transport_needs_a_pairing_and_cannot_fall_back_to_discovery() {
    assert!(Desktop::plain().identity_transport().is_err());
    let client = Identity::generate().unwrap();
    let pin = CertificateDer::from_pem_slice(client.cert_pem()).unwrap();
    let paired = Desktop::paired(client.cert_pem(), client.key_pem(), pin.as_ref()).unwrap();
    let probe = paired.identity_transport().unwrap();
    assert!(probe.identity_transport().is_err());

    let mut request = IdentityProbe::VibeshineWeb.request();
    let http = "http://127.0.0.1:0/";
    let https = "https://127.0.0.1:0/";
    let cancelled = Cancellation::default();
    let ip = "127.0.0.1".parse().unwrap();
    let invalid = |result: artemis_client::control::Result<Vec<u8>>| {
        assert_eq!(
            result.unwrap_err().downcast_ref(),
            Some(&Error::InvalidRequest)
        );
    };
    invalid(probe.send(http, &request));
    request.https = false;
    invalid(probe.send(http, &request));
    invalid(probe.send_cancellable(https, &request, &cancelled));
    invalid(probe.send_resolved(http, &request, ip, Some(&cancelled)));
    request.https = true;
    request.body = Some(String::new());
    invalid(probe.send_resolved(https, &request, ip, None));
}
