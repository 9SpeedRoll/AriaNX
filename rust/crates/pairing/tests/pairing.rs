use std::sync::OnceLock;

use aes::{
    cipher::{Block, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit},
    Aes128,
};
use artemis_pairing::{Error, Identity, Pairing};
use rsa::{
    pkcs1::DecodeRsaPrivateKey,
    pkcs8::{DecodePublicKey, EncodePrivateKey},
    PrivateKey, PublicKey,
};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use x509_cert::{
    der::{
        pem::{decode_vec, LineEnding},
        DecodePem, Encode,
    },
    Certificate,
};

const PIN: &str = "0073";
const SERVER_NONCE: [u8; 16] = [0xa5; 16];
const SERVER_SECRET: [u8; 16] = [0x59; 16];

fn client() -> &'static Identity {
    static CLIENT: OnceLock<Identity> = OnceLock::new();
    CLIENT.get_or_init(|| Identity::generate().unwrap())
}

fn server() -> &'static Identity {
    static SERVER: OnceLock<Identity> = OnceLock::new();
    SERVER.get_or_init(|| Identity::generate().unwrap())
}

fn cert(id: &Identity) -> Certificate {
    Certificate::from_pem(id.cert_pem()).unwrap()
}

fn private(id: &Identity) -> PrivateKey {
    PrivateKey::from_pkcs1_pem(std::str::from_utf8(id.key_pem()).unwrap()).unwrap()
}

fn public(cert: &Certificate) -> PublicKey {
    let spki = cert
        .tbs_certificate()
        .subject_public_key_info()
        .to_der()
        .unwrap();
    PublicKey::from_public_key_der(&spki).unwrap()
}

#[test]
fn client_identity_rejects_extra_text_and_mixed_pem_files_before_pairing() {
    let id = client();
    let cert = id.cert_pem();
    let key = id.key_pem();
    for bad in [
        [b"private note\n".as_slice(), cert].concat(),
        [cert, b"private note\n"].concat(),
        [cert, cert].concat(),
        [key, cert].concat(),
        [cert, key].concat(),
    ] {
        assert!(matches!(
            Identity::from_pem(&bad, key),
            Err(Error::Identity)
        ));
    }
    for bad in [
        [b"unrelated\n".as_slice(), key].concat(),
        [cert, key].concat(),
        [key, key].concat(),
    ] {
        assert!(matches!(
            Identity::from_pem(cert, &bad),
            Err(Error::Identity)
        ));
    }

    // Keep normal Windows PEM line endings and the exact certificate bytes.
    let windows = std::str::from_utf8(cert).unwrap().replace('\n', "\r\n");
    let restored = Identity::from_pem(windows.as_bytes(), key).unwrap();
    assert_eq!(restored.cert_pem(), windows.as_bytes());
}

#[test]
fn generated_credentials_and_both_pem_encodings() {
    let id = client();
    let certificate = cert(id);
    let tbs = certificate.tbs_certificate();
    assert_eq!(tbs.version(), x509_cert::Version::V3);
    assert_eq!(tbs.subject().to_string(), "CN=NVIDIA GameStream Client");
    assert_eq!(tbs.issuer(), tbs.subject());
    assert_eq!(certificate.signature().raw_bytes().len(), 256);
    public(&certificate)
        .pkcs1v15_verify::<Sha256>(&tbs.to_der().unwrap(), certificate.signature().raw_bytes())
        .unwrap();

    let pkcs8 = private(id).to_pkcs8_pem(LineEnding::CRLF).unwrap();
    for key in [id.key_pem(), pkcs8.as_bytes()] {
        let restored = Identity::from_pem(id.cert_pem(), key).unwrap();
        assert!(restored.key_pem() == key);
        assert_eq!(restored.cert_pem(), id.cert_pem());
    }
    assert!(Identity::from_pem(id.cert_pem(), server().key_pem()).is_err());
    assert!(Identity::from_pem(b"bad certificate", id.key_pem()).is_err());
    assert!(Identity::from_pem(id.cert_pem(), b"bad key").is_err());
}

// Simulate the host from wire bytes alone, including the legacy unaligned nonce.
fn challenge_response<D: Digest>(
    pairing: &mut Pairing<'_>,
    server_pem: &[u8],
    corrupt_digest: bool,
) -> Vec<u8> {
    let key = D::digest([pairing.salt().as_slice(), PIN.as_bytes()].concat());
    let cipher = Aes128::new_from_slice(&key[..16]).unwrap();
    let challenge = pairing.challenge(server_pem).unwrap();
    assert!(pairing.server_der().is_err());
    let mut nonce = Block::<Aes128>::try_from(challenge.as_slice()).unwrap();
    cipher.decrypt_block(&mut nonce);

    let mut response = D::digest(
        [
            nonce.as_slice(),
            Certificate::from_pem(server_pem)
                .unwrap()
                .signature()
                .raw_bytes(),
            &SERVER_SECRET,
        ]
        .concat(),
    )
    .to_vec();
    if corrupt_digest {
        response[0] ^= 1;
    }
    response.extend_from_slice(&SERVER_NONCE);
    response.resize(48, 0);
    for block in response.as_chunks_mut::<16>().0 {
        cipher.encrypt_block(block.into());
    }
    let mut answer = pairing.respond(&response).unwrap();
    assert!(pairing.server_der().is_err());
    for block in answer.as_chunks_mut::<16>().0 {
        cipher.decrypt_block(block.into());
    }
    answer
}

fn exchange<D: Digest>(pairing: &mut Pairing<'_>, corrupt_digest: bool) -> (Vec<u8>, Vec<u8>) {
    let answer = challenge_response::<D>(pairing, server().cert_pem(), corrupt_digest);
    let signed = private(server())
        .pkcs1v15_sign::<Sha256>(&SERVER_SECRET)
        .unwrap();
    (answer, [SERVER_SECRET.as_slice(), &signed].concat())
}

fn roundtrip<D: Digest>(version: u32) {
    let identity = Identity::from_pem(client().cert_pem(), client().key_pem()).unwrap();
    let mut pairing = Pairing::new(&identity, PIN, version).unwrap();
    let (answer, proof) = exchange::<D>(&mut pairing, false);
    let result = pairing.finish(&proof).unwrap();
    assert_eq!(result.len(), 272);
    let (secret, signature) = result.split_at(16);
    let client_cert = cert(&identity);
    public(&client_cert)
        .pkcs1v15_verify::<Sha256>(secret, signature)
        .unwrap();
    let mut expected = D::digest(
        [
            SERVER_NONCE.as_slice(),
            client_cert.signature().raw_bytes(),
            secret,
        ]
        .concat(),
    )
    .to_vec();
    expected.resize(32, 0);
    assert!(answer == expected);
    assert_eq!(
        pairing.server_der().unwrap(),
        cert(server()).to_der().unwrap()
    );
    assert_eq!(pairing.finish(&proof).err(), Some(Error::State));
}

#[test]
fn accepts_independent_dotnet_host_certificate_and_signature() {
    // .NET CertificateRequest.CreateSelfSigned and RSA.SignData over SERVER_SECRET
    // with RSA-2048, PKCS#1 v1.5 and SHA-256. The disposable key was discarded.
    let pem = include_bytes!("host.crt");
    let (_, der) = decode_vec(pem).unwrap();
    let (_, signature) = decode_vec(include_bytes!("host.sig")).unwrap();
    let mut pairing = Pairing::new(client(), PIN, 7).unwrap();
    challenge_response::<Sha256>(&mut pairing, pem, false);
    let proof = [SERVER_SECRET.as_slice(), &signature].concat();
    pairing.finish(&proof).unwrap();
    assert_eq!(pairing.server_der().unwrap(), der);
}

#[test]
fn modern_roundtrip() {
    roundtrip::<Sha256>(7);
}

#[test]
fn legacy_roundtrip() {
    roundtrip::<Sha1>(6);
}

#[test]
fn rejects_a_valid_signature_with_a_wrong_digest() {
    let mut pairing = Pairing::new(client(), PIN, 7).unwrap();
    let (_, proof) = exchange::<Sha256>(&mut pairing, true);
    assert_eq!(pairing.finish(&proof).err(), Some(Error::Authentication));
    assert!(pairing.server_der().is_err());
}

#[test]
fn rejects_a_wrong_signature_with_a_valid_digest_and_disallows_retry() {
    let mut pairing = Pairing::new(client(), PIN, 7).unwrap();
    let (_, mut proof) = exchange::<Sha256>(&mut pairing, false);
    proof[50] ^= 1;
    assert_eq!(pairing.finish(&proof).err(), Some(Error::Authentication));
    assert!(pairing.server_der().is_err());
    proof[50] ^= 1;
    assert_eq!(pairing.finish(&proof).err(), Some(Error::State));
}

#[test]
fn wrong_pin_never_releases_a_client_secret() {
    let mut pairing = Pairing::new(client(), "0074", 6).unwrap();
    let (_, proof) = exchange::<Sha1>(&mut pairing, false);
    assert_eq!(pairing.finish(&proof).err(), Some(Error::Authentication));
    assert!(pairing.server_der().is_err());
}

#[test]
fn repeated_challenge_blocks_respond() {
    let mut pairing = Pairing::new(client(), PIN, 7).unwrap();
    pairing.challenge(server().cert_pem()).unwrap();
    assert_eq!(
        pairing.challenge(server().cert_pem()).err(),
        Some(Error::State)
    );
    assert_eq!(pairing.respond(&[0; 48]).err(), Some(Error::State));
}

#[test]
fn repeated_challenge_blocks_an_otherwise_valid_proof() {
    let mut pairing = Pairing::new(client(), PIN, 7).unwrap();
    let (_, proof) = exchange::<Sha256>(&mut pairing, false);
    assert_eq!(
        pairing.challenge(server().cert_pem()).err(),
        Some(Error::State)
    );
    assert_eq!(pairing.finish(&proof).err(), Some(Error::State));
    assert!(pairing.server_der().is_err());
}

#[test]
fn repeated_challenge_clears_verified_certificate() {
    let mut pairing = Pairing::new(client(), PIN, 7).unwrap();
    let (_, proof) = exchange::<Sha256>(&mut pairing, false);
    pairing.finish(&proof).unwrap();
    assert!(pairing.server_der().is_ok());
    assert_eq!(
        pairing.challenge(server().cert_pem()).err(),
        Some(Error::State)
    );
    assert_eq!(pairing.server_der().err(), Some(Error::State));
}

#[test]
fn rejects_invalid_inputs_and_out_of_order_messages() {
    for pin in ["", "123", "12345", "12a4"] {
        assert!(matches!(Pairing::new(client(), pin, 7), Err(Error::Pin)));
    }
    let new = || Pairing::new(client(), PIN, 7).unwrap();
    assert_ne!(new().salt(), new().salt());
    assert_eq!(
        new().challenge(b"invalid").err(),
        Some(Error::ServerCertificate)
    );
    assert_eq!(new().respond(&[0; 48]).err(), Some(Error::State));
    assert_eq!(new().finish(&[0; 272]).err(), Some(Error::State));
    for len in [0, 32, 47, 49, 64] {
        let mut p = new();
        p.challenge(server().cert_pem()).unwrap();
        assert_eq!(p.respond(&vec![0; len]).err(), Some(Error::MessageLength));
        assert!(p.server_der().is_err());
    }
    for len in [0, 15, 271, 273] {
        let mut p = new();
        p.challenge(server().cert_pem()).unwrap();
        p.respond(&[0; 48]).unwrap();
        assert_eq!(p.finish(&vec![0; len]).err(), Some(Error::MessageLength));
        assert!(p.server_der().is_err());
    }
}
