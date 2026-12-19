//! GameStream client credentials and one-shot pairing. All messages are raw
//! bytes. The caller handles transport, hex encoding and the final TLS request.
#![forbid(unsafe_code)]

mod identity;
pub use identity::Identity;

use aes::{
    cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit},
    Aes128,
};
use ctutils::CtEq;
use rsa::traits::PublicKeyParts;
use sha1::Sha1;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Generation,
    Identity,
    Pin,
    Random,
    State,
    ServerCertificate,
    MessageLength,
    Authentication,
    Signing,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Generation => "could not generate client identity",
            Self::Identity => "invalid or mismatched client credentials",
            Self::Pin => "pairing PIN must contain four ASCII digits",
            Self::Random => "could not obtain random bytes",
            Self::State => "unexpected pairing stage",
            Self::ServerCertificate => "invalid server certificate",
            Self::MessageLength => "invalid pairing message length",
            Self::Authentication => "server pairing proof failed",
            Self::Signing => "could not sign client secret",
        })
    }
}

impl std::error::Error for Error {}

enum Hash {
    Sha1,
    Sha256,
}

impl Hash {
    fn digest(&self, parts: &[&[u8]]) -> Zeroizing<Vec<u8>> {
        fn hash<D: Digest>(parts: &[&[u8]]) -> Vec<u8> {
            let mut digest = D::new();
            for part in parts {
                digest.update(part);
            }
            digest.finalize().to_vec()
        }
        Zeroizing::new(match self {
            Self::Sha1 => hash::<Sha1>(parts),
            Self::Sha256 => hash::<Sha256>(parts),
        })
    }

    fn len(&self) -> usize {
        match self {
            Self::Sha1 => 20,
            Self::Sha256 => 32,
        }
    }
}

fn random_block() -> Result<[u8; 16], Error> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|_| Error::Random)?;
    Ok(bytes)
}

struct Challenge {
    server: identity::PeerCertificate,
    nonce: Zeroizing<[u8; 16]>,
}

enum Stage {
    Fresh,
    Sent(Challenge),
    Responded {
        challenge: Challenge,
        server_digest: Zeroizing<Vec<u8>>,
        client_secret: Zeroizing<[u8; 16]>,
    },
    Verified(Vec<u8>),
    Failed,
}

/// A single pairing attempt. Start a fresh exchange after any message error.
pub struct Pairing<'a> {
    identity: &'a Identity,
    salt: [u8; 16],
    hash: Hash,
    cipher: Aes128,
    stage: Stage,
}

impl<'a> Pairing<'a> {
    pub fn new(identity: &'a Identity, pin: &str, major_version: u32) -> Result<Self, Error> {
        if pin.len() != 4 || !pin.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::Pin);
        }
        let salt = random_block()?;
        let hash = if major_version >= 7 {
            Hash::Sha256
        } else {
            Hash::Sha1
        };
        let key = hash.digest(&[&salt, pin.as_bytes()]);
        let cipher = Aes128::new_from_slice(&key[..16]).map_err(|_| Error::Generation)?;
        Ok(Self {
            identity,
            salt,
            hash,
            cipher,
            stage: Stage::Fresh,
        })
    }

    pub fn salt(&self) -> &[u8; 16] {
        &self.salt
    }

    /// Bind the offered certificate and return the encrypted client challenge.
    pub fn challenge(&mut self, server_cert_pem: &[u8]) -> Result<Vec<u8>, Error> {
        let Stage::Fresh = std::mem::replace(&mut self.stage, Stage::Failed) else {
            return Err(Error::State);
        };
        let server =
            identity::parse_certificate(server_cert_pem).ok_or(Error::ServerCertificate)?;
        let nonce = Zeroizing::new(random_block()?);
        let mut encrypted = (*nonce).into();
        self.cipher.encrypt_block(&mut encrypted);
        self.stage = Stage::Sent(Challenge { server, nonce });
        Ok(encrypted.to_vec())
    }

    /// Process the encrypted server digest and nonce. Return our encrypted digest.
    pub fn respond(&mut self, encrypted_server_response: &[u8]) -> Result<Vec<u8>, Error> {
        let Stage::Sent(challenge) = std::mem::replace(&mut self.stage, Stage::Failed) else {
            return Err(Error::State);
        };
        // GameStream uses AES-128-ECB with zero fill to the next block.
        // For legacy peers the server nonce starts at offset 20, before padding.
        let mut clear = Zeroizing::new(
            <[u8; 48]>::try_from(encrypted_server_response).map_err(|_| Error::MessageLength)?,
        );
        for block in clear.as_chunks_mut::<16>().0 {
            self.cipher.decrypt_block(block.into());
        }
        let (server_digest, tail) = clear.split_at(self.hash.len());
        let client_secret = Zeroizing::new(random_block()?);
        let digest = self
            .hash
            .digest(&[&tail[..16], &self.identity.signature, &*client_secret]);
        let mut response = [0u8; 32];
        response[..digest.len()].copy_from_slice(&digest);
        for block in response.as_chunks_mut::<16>().0 {
            self.cipher.encrypt_block(block.into());
        }
        self.stage = Stage::Responded {
            challenge,
            server_digest: Zeroizing::new(server_digest.to_vec()),
            client_secret,
        };
        Ok(response.to_vec())
    }

    /// Authenticate the server before releasing our secret and RSA signature.
    pub fn finish(&mut self, server_pairing_secret: &[u8]) -> Result<Vec<u8>, Error> {
        let Stage::Responded {
            challenge,
            server_digest,
            client_secret,
        } = std::mem::replace(&mut self.stage, Stage::Failed)
        else {
            return Err(Error::State);
        };
        let server = challenge.server;
        if server_pairing_secret.len() != 16 + server.public.size() {
            return Err(Error::MessageLength);
        }
        let (secret, signature) = server_pairing_secret.split_at(16);
        // Both generations sign with RSA PKCS#1 v1.5 and SHA-256. RustCrypto
        // checks the encoded digest in constant time. Evaluate both proofs
        // before branching, and report a single authentication failure.
        let signature_ok = server
            .public
            .pkcs1v15_verify::<Sha256>(secret, signature)
            .is_ok();
        let expected = self
            .hash
            .digest(&[&*challenge.nonce, &server.signature, secret]);
        let digest_ok = expected.as_slice().ct_eq(server_digest.as_slice());
        if !(signature_ok & bool::from(digest_ok)) {
            return Err(Error::Authentication);
        }
        let signed = self
            .identity
            .key
            .pkcs1v15_sign::<Sha256>(&*client_secret)
            .map_err(|_| Error::Signing)?;
        self.stage = Stage::Verified(server.der);
        Ok([client_secret.as_slice(), &signed].concat())
    }

    /// The authenticated certificate to pin for the final TLS pairing request.
    pub fn server_der(&self) -> Result<&[u8], Error> {
        match &self.stage {
            Stage::Verified(der) => Ok(der),
            _ => Err(Error::State),
        }
    }
}
