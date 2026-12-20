use std::time::Duration;

use rsa::{
    pkcs1::{DecodeRsaPrivateKey, EncodeRsaPrivateKey},
    pkcs1v15::SigningKey,
    pkcs8::DecodePrivateKey,
    traits::PublicKeyParts,
    PrivateKey, PublicKey,
};
use sha2::Sha256;
use x509_cert::{
    builder::{self, profile::BuilderProfile, Builder, CertificateBuilder},
    der::{
        pem::{LineEnding, PemLabel},
        referenced::OwnedToRef,
        Document, EncodePem,
    },
    ext::{pkix::BasicConstraints, Extension},
    name::Name,
    spki::SubjectPublicKeyInfoRef,
    time::Validity,
    Certificate, SubjectPublicKeyInfo, TbsCertificate,
};
use zeroize::Zeroizing;

use crate::Error;

const RSA_BITS: usize = 2048;

// The PEM decoder permits arbitrary preambles. Pairing transmits the entire
// original certificate file over HTTP, and TLS parses the saved key again.
// Require one unambiguous block per file before either parser sees it.
fn single_pem(input: &[u8]) -> Result<&str, Error> {
    const BEGIN: &str = "-----BEGIN ";
    let text = std::str::from_utf8(input).map_err(|_| Error::Identity)?;
    let block = text.strip_prefix(BEGIN).ok_or(Error::Identity)?;
    if block.contains(BEGIN) {
        return Err(Error::Identity);
    }
    // The typed decoders validate the label, contents and closing boundary.
    Ok(text)
}

/// A client signing key and its matching certificate. Keep the key PEM private.
pub struct Identity {
    cert_pem: Vec<u8>,
    key_pem: Zeroizing<String>,
    pub(crate) signature: Vec<u8>,
    pub(crate) key: PrivateKey,
}

impl Identity {
    /// Create a self-signed GameStream client identity, valid for ten years.
    pub fn generate() -> Result<Self, Error> {
        let signer = SigningKey::<Sha256>::random(&mut getrandom::SysRng, RSA_BITS)
            .map_err(|_| Error::Generation)?;
        let cert = client_certificate(&signer).map_err(|_| Error::Generation)?;
        let cert_pem = cert.to_pem(LineEnding::LF).map_err(|_| Error::Generation)?;
        let key_pem = signer
            .as_ref()
            .to_pkcs1_pem(LineEnding::LF)
            .map_err(|_| Error::Generation)?;
        Ok(Self {
            cert_pem: cert_pem.into_bytes(),
            key_pem,
            signature: cert.signature().raw_bytes().to_vec(),
            key: signer.into(),
        })
    }

    /// Load a PEM certificate and unencrypted PKCS#1 or PKCS#8 RSA private key.
    pub fn from_pem(cert: &[u8], key: &[u8]) -> Result<Self, Error> {
        single_pem(cert)?;
        let key_pem = single_pem(key)?;
        let key = PrivateKey::from_pkcs1_pem(key_pem)
            .or_else(|_| PrivateKey::from_pkcs8_pem(key_pem))
            .map_err(|_| Error::Identity)?;
        let certificate = parse_certificate(cert).ok_or(Error::Identity)?;
        if certificate.public != key.to_public_key() {
            return Err(Error::Identity);
        }
        Ok(Self {
            cert_pem: cert.to_vec(),
            key_pem: Zeroizing::new(key_pem.to_owned()),
            signature: certificate.signature,
            key,
        })
    }

    pub fn cert_pem(&self) -> &[u8] {
        &self.cert_pem
    }

    pub fn key_pem(&self) -> &[u8] {
        self.key_pem.as_bytes()
    }
}

pub(crate) struct PeerCertificate {
    pub der: Vec<u8>,
    pub public: PublicKey,
    pub signature: Vec<u8>,
}

pub(crate) fn parse_certificate(pem: &[u8]) -> Option<PeerCertificate> {
    // Preserve the original DER for TLS pinning. Re-encoding may normalize dates.
    let (label, der) = Document::from_pem(std::str::from_utf8(pem).ok()?).ok()?;
    if label != Certificate::PEM_LABEL {
        return None;
    }
    let cert: Certificate = der.decode_msg().ok()?;
    let spki = cert.tbs_certificate().subject_public_key_info();
    let public = PublicKey::try_from(spki.owned_to_ref()).ok()?;
    // The pairing wire format uses a 256-byte RSA signature.
    if public.n().bit_width() as usize != RSA_BITS || cert.signature().as_bytes()?.is_empty() {
        return None;
    }
    Some(PeerCertificate {
        der: der.into_vec(),
        public,
        signature: cert.signature().raw_bytes().to_vec(),
    })
}

fn client_certificate(signer: &SigningKey<Sha256>) -> builder::Result<Certificate> {
    let subject = "CN=NVIDIA GameStream Client".parse()?;
    let validity = Validity::from_now(Duration::from_secs(3650 * 86400))?;
    let public = SubjectPublicKeyInfo::from_key(&signer.as_ref().to_public_key())?;
    let mut builder =
        CertificateBuilder::new(ClientProfile(subject), 1u32.into(), validity, public)?;
    // The builder otherwise downgrades extension-free certificates to X.509 v1.
    builder.add_extension(&BasicConstraints {
        ca: false,
        path_len_constraint: None,
    })?;
    builder.build(signer)
}

// As in both C++ backends, the client is its own issuer.
struct ClientProfile(Name);

impl BuilderProfile for ClientProfile {
    fn get_subject(&self) -> Name {
        self.0.clone()
    }

    fn get_issuer(&self, subject: &Name) -> Name {
        subject.clone()
    }

    fn build_extensions(
        &self,
        _: SubjectPublicKeyInfoRef<'_>,
        _: SubjectPublicKeyInfoRef<'_>,
        _: &TbsCertificate,
    ) -> builder::Result<Vec<Extension>> {
        Ok(Vec::new())
    }
}
