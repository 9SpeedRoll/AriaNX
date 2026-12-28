use crate::{
    request::append_hex,
    xml::{required, response},
    Error, Request,
};
use alloc::vec::Vec;

/// Opaque payloads produced and verified by the pairing engine.
#[derive(Clone, Copy)]
pub enum PairStep<'a> {
    ServerCert {
        salt: &'a [u8; 16],
        client_cert: &'a [u8],
    },
    ClientChallenge(&'a [u8]),
    ServerChallengeResponse(&'a [u8]),
    ClientPairingSecret(&'a [u8]),
    PairChallenge,
}

impl Request {
    pub fn pair(step: PairStep<'_>, name: &str) -> Self {
        let mut req = Self::new("pair", matches!(step, PairStep::PairChallenge), 120000);
        req.path.push_str("&devicename=");
        for b in name.bytes() {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                req.path.push(char::from(b));
            } else {
                req.path.push('%');
                append_hex(&mut req.path, &[b]);
            }
        }
        req.path.push_str("&updateState=1&");
        let (field, payload) = match step {
            PairStep::ServerCert { salt, client_cert } => {
                req.path.push_str("phrase=getservercert&salt=");
                append_hex(&mut req.path, salt);
                ("&clientcert=", client_cert)
            }
            PairStep::ClientChallenge(data) => ("clientchallenge=", data),
            PairStep::ServerChallengeResponse(data) => ("serverchallengeresp=", data),
            PairStep::ClientPairingSecret(data) => ("clientpairingsecret=", data),
            PairStep::PairChallenge => {
                req.path.push_str("phrase=pairchallenge");
                return req;
            }
        };
        req.path.push_str(field);
        append_hex(&mut req.path, payload);
        req
    }
}

/// Validate the host acknowledgement and return the field required by this step.
/// The pairing engine must check lengths and signatures before using the decoded data.
pub fn parse_pair(xml: &str, step: PairStep<'_>) -> Result<Vec<u8>, Error> {
    let doc = response(xml)?;
    let root = doc.root_element();
    if required(root, "paired")?.trim() != "1" {
        return Err(Error::Rejected("Pairing failed"));
    }
    let field = match step {
        PairStep::ServerCert { .. } => "plaincert",
        PairStep::ClientChallenge(_) => "challengeresponse",
        PairStep::ServerChallengeResponse(_) => "pairingsecret",
        PairStep::ClientPairingSecret(_) | PairStep::PairChallenge => return Ok(Vec::new()),
    };
    let value = required(root, field)?;
    let hex = value.trim();
    if hex.len() % 2 != 0 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::InvalidField(field));
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).map_err(|_| Error::InvalidField(field)))
        .collect()
}
