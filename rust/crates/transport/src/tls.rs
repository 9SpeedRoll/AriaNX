use std::{fmt, sync::Arc};

use crate::rustls::{
    self,
    client::{
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        Resumption,
    },
    crypto::{self, ring, WebPkiSupportedAlgorithms},
    pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer, ServerName, UnixTime},
    server::ParsedCertificate,
    CertificateError, ClientConfig, DigitallySignedStruct, SignatureScheme,
};

use crate::Error;

/// Keep a reset, EOF, invalid TLS response or failed handshake signature
/// distinct from a changed pin or a host rejecting its former client.
pub(super) fn credential_rejected(error: &std::io::Error) -> bool {
    use rustls::{AlertDescription as Alert, Error as Tls};
    matches!(
        error
            .get_ref()
            .and_then(|cause| cause.downcast_ref::<Tls>()),
        Some(
            Tls::InvalidCertificate(CertificateError::UnknownIssuer)
                | Tls::AlertReceived(
                    Alert::BadCertificate
                        | Alert::CertificateRevoked
                        | Alert::CertificateExpired
                        | Alert::CertificateUnknown
                        | Alert::UnknownCA
                        | Alert::CertificateRequired
                )
        )
    )
}

pub(super) fn config(
    server_der: Arc<[u8]>,
    client: Option<(&[u8], &[u8])>,
) -> Result<Arc<ClientConfig>, Error> {
    ParsedCertificate::try_from(&CertificateDer::from(server_der.as_ref()))
        .map_err(|_| Error::Credentials)?;

    // GameStream needs conventional TLS 1.2/1.3. Keep ring to avoid the
    // additional native build dependencies of a post-quantum provider.
    #[allow(deprecated)]
    let provider = ring::default_provider();
    let verifier = PinnedServer {
        leaf: server_der,
        algorithms: provider.signature_verification_algorithms,
    };
    let builder = ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .map_err(|_| Error::Credentials)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier));
    let mut config = if let Some((client_pem, key_pem)) = client {
        let chain = CertificateDer::pem_slice_iter(client_pem)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| Error::Credentials)?;
        let key = PrivateKeyDer::from_pem_slice(key_pem).map_err(|_| Error::Credentials)?;
        builder
            .with_client_auth_cert(chain, key)
            .map_err(|_| Error::Credentials)?
    } else {
        builder.with_no_client_auth()
    };
    // Require a fresh certificate and handshake signature on every connection.
    config.resumption = Resumption::disabled();
    Ok(Arc::new(config))
}

struct PinnedServer {
    leaf: Arc<[u8]>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl fmt::Debug for PinnedServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PinnedServer [redacted]")
    }
}

impl ServerCertVerifier for PinnedServer {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        // GameStream pairing authenticates the exact self-signed leaf. Hosts
        // can change address and their certificates need no matching DNS SAN.
        if end_entity.as_ref() != self.leaf.as_ref() {
            return Err(rustls::Error::InvalidCertificate(
                CertificateError::UnknownIssuer,
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls12_signature(message, cert, signature, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        crypto::verify_tls13_signature(message, cert, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}
