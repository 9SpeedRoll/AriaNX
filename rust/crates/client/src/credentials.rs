//! A separate key directory per host keeps exact server certificate pins
//! independent of changes to the host's IP address.
//!
//! Existing pins use the original Switch query ID until a successful PIN
//! exchange. New pairings derive a stable ID from the saved public client PEM.
//! Explicitly importing the same identity on two installations shares that
//! identity. Hosts may also recognize the shared client certificate directly.
use crate::control::Result;
use crate::desktop::Desktop;
use artemis_pairing::Identity;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use zeroize::Zeroizing;

pub(crate) const MAX_FILE: u64 = 64 * 1024;

fn read(file: File) -> Result<Vec<u8>> {
    let mut value = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut value)?;
    if value.len() as u64 > MAX_FILE {
        return Err("Credential file too large".into());
    }
    Ok(value)
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut open = OpenOptions::new();
    open.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.mode(0o600);
    }
    let mut file = open.open(path)?;
    if let Err(err) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(err.into());
    }
    Ok(())
}

pub(crate) fn client_certificate(dir: &Path) -> Result<Vec<u8>> {
    read(File::open(dir.join("client.pem"))?)
}

pub fn load(dir: &Path) -> Result<Identity> {
    let key = Zeroizing::new(read(File::open(dir.join("key.pem"))?)?);
    Ok(Identity::from_pem(&client_certificate(dir)?, &key)?)
}

pub(crate) fn client_id(cert: &[u8]) -> u64 {
    // Keep 16 hexadecimal digits, distinct from 0123456789ABCDEF and in
    // signed 64-bit range even for peers parsing the field numerically.
    let hash = Sha256::digest(cert);
    let bits = u64::from_be_bytes(hash[..8].try_into().unwrap());
    (bits & 0x3fff_ffff_ffff_ffff) | 0x4000_0000_0000_0000
}

// Store only the protocol version, scoped to the exact server leaf. Publishing
// it before server.der cannot change an existing *different* pin, including
// during power loss or rollback. It never grants trust or substitutes for a pin.
fn marker(dir: &Path, pin: &[u8]) -> std::path::PathBuf {
    let digest = Sha256::digest(pin);
    let tag = u128::from_be_bytes(digest[..16].try_into().unwrap());
    dir.join(format!("client-id-v1-{tag:032x}"))
}

fn versioned(marker: &Path) -> Result<bool> {
    match marker.metadata() {
        Ok(meta) if meta.is_file() && meta.len() == 0 => Ok(true),
        Ok(_) => Err("Invalid pairing version marker".into()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Build the authenticated transport for a previously saved pin, including
/// hosts that still expect the original query ID.
pub fn authenticated(dir: &Path, identity: &Identity, pin: &[u8]) -> Result<Desktop> {
    let transport = Desktop::paired(identity.cert_pem(), identity.key_pem(), pin)?;
    Ok(if versioned(&marker(dir, pin))? {
        transport
    } else {
        transport.legacy_id()
    })
}

pub fn has_pin(dir: &Path) -> Result<bool> {
    Ok(artemis_settings::open_saved(&dir.join("server.der"))?.is_some())
}

/// Explicit re-pair only. Validate the existing identity without changing its
/// pin. A failed or cancelled handshake must never call save_pin.
pub fn for_pairing(dir: &Path) -> Result<Identity> {
    if has_pin(dir)? {
        load(dir)
    } else {
        load_or_create(dir)
    }
}

pub fn load_or_create(dir: &Path) -> Result<Identity> {
    if has_pin(dir)? {
        return Err("Directory already has a paired host".into());
    }
    if dir.join("client.pem").try_exists()? || dir.join("key.pem").try_exists()? {
        return load(dir);
    }
    fs::create_dir_all(dir)?;
    let identity = Identity::generate()?;
    let path = dir.join("key.pem");
    write_new(&path, identity.key_pem())?;
    if let Err(err) = write_new(&dir.join("client.pem"), identity.cert_pem()) {
        let _ = fs::remove_file(path);
        return Err(err);
    }
    Ok(identity)
}

// Serialize comparison and publication with all client pin writes, including
// a concurrent ordinary pairing. Settings' storage lock covers individual I/O.
static PIN_WRITE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Commit only the authenticated server leaf returned by successful pairing.
pub fn save_pin(dir: &Path, der: &[u8]) -> Result<()> {
    let _write = PIN_WRITE.lock().map_err(|_| "Pin store unavailable")?;
    write_pin(dir, der)
}

/// Finish an interrupted first pairing from before certificate-based IDs.
/// Never clear a conflicting marker or publish a pin with the wrong query ID.
pub(crate) fn recover_legacy_pin(dir: &Path, client: &[u8], der: &[u8]) -> Result<()> {
    let _write = PIN_WRITE.lock().map_err(|_| "Pin store unavailable")?;
    if der.is_empty()
        || der.len() as u64 > MAX_FILE
        || has_pin(dir)?
        || versioned(&marker(dir, der))?
        || client_certificate(dir)? != client
    {
        return Err("Conflicting legacy pairing record".into());
    }
    Ok(artemis_settings::replace_file(
        &dir.join("server.der"),
        der,
    )?)
}

pub(crate) fn restore_pin_if(dir: &Path, expected: &[u8], der: &[u8]) -> Result<()> {
    let _write = PIN_WRITE.lock().map_err(|_| "Pin store unavailable")?;
    if load_pin(dir)? != expected {
        return Err("Saved pin changed. Please add the host again.".into());
    }
    // Restore the previous pin without changing its protocol version.
    Ok(artemis_settings::replace_file(
        &dir.join("server.der"),
        der,
    )?)
}

pub(crate) fn install_pin_if(dir: &Path, expected: Option<&[u8]>, der: &[u8]) -> Result<()> {
    let _write = PIN_WRITE.lock().map_err(|_| "Pin store unavailable")?;
    let current = has_pin(dir)?.then(|| load_pin(dir)).transpose()?;
    if current.as_deref() != expected {
        return Err("Saved pin changed. Please add the host again.".into());
    }
    write_pin(dir, der)
}

fn write_pin(dir: &Path, der: &[u8]) -> Result<()> {
    if der.is_empty() || der.len() as u64 > MAX_FILE {
        return Err("Invalid host certificate length".into());
    }
    let version = marker(dir, der);
    if !versioned(&version)? {
        write_new(&version, &[])?;
    }
    Ok(artemis_settings::replace_file(
        &dir.join("server.der"),
        der,
    )?)
}

pub fn load_pin(dir: &Path) -> Result<Vec<u8>> {
    let file =
        artemis_settings::open_saved(&dir.join("server.der"))?.ok_or("Missing host certificate")?;
    read(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_identity_is_reused_and_oversize_files_are_rejected() {
        let dir = std::env::temp_dir().join(format!("artemis-roundtrip-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let first = load_or_create(&dir).unwrap();
        let second = load_or_create(&dir).unwrap();
        assert!(first.cert_pem() == second.cert_pem());
        assert!(first.key_pem() == second.key_pem());
        let oversized = vec![0; MAX_FILE as usize + 1];
        fs::write(dir.join("key.pem"), &oversized).unwrap();
        assert!(load(&dir).is_err());
        assert!(save_pin(&dir, &oversized).is_err());
        fs::write(dir.join("server.der"), oversized).unwrap();
        assert!(load_pin(&dir).is_err());
        for name in ["client.pem", "key.pem", "server.der"] {
            fs::remove_file(dir.join(name)).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn refuses_partial_keys_even_during_explicit_repair() {
        let dir = std::env::temp_dir().join(format!("artemis-keytest-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let key = dir.join("key.pem");
        fs::write(&key, b"existing").unwrap();
        assert!(load_or_create(&dir).is_err());
        assert_eq!(fs::read(&key).unwrap(), b"existing");
        save_pin(&dir, b"first").unwrap();
        assert!(for_pairing(&dir).is_err());
        assert!(load_or_create(&dir).is_err());
        assert_eq!(load_pin(&dir).unwrap(), b"first");
        fs::remove_file(key).unwrap();
        fs::remove_file(marker(&dir, b"first")).unwrap();
        fs::remove_file(dir.join("server.der")).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn legacy_pin_keeps_its_query_id_across_failed_publication_and_rollback() {
        let dir = std::env::temp_dir().join(format!("aria-id-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let old = b"old";
        let new = b"new";
        fs::write(dir.join("server.der"), old).unwrap();
        fs::create_dir(marker(&dir, new)).unwrap();
        assert!(install_pin_if(&dir, Some(old), new).is_err());
        assert_eq!(load_pin(&dir).unwrap(), old);
        fs::remove_dir(marker(&dir, new)).unwrap();
        install_pin_if(&dir, Some(old), new).unwrap();
        assert!(versioned(&marker(&dir, new)).unwrap());
        assert!(restore_pin_if(&dir, b"raced", old).is_err());
        assert_eq!(load_pin(&dir).unwrap(), new);
        restore_pin_if(&dir, new, old).unwrap();
        assert_eq!(load_pin(&dir).unwrap(), old);
        assert!(!versioned(&marker(&dir, old)).unwrap());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn repair_reuses_identity_and_only_commits_after_success() {
        let dir = std::env::temp_dir().join(format!("artemis-repair-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let first = for_pairing(&dir).unwrap();
        assert!(!has_pin(&dir).unwrap());
        save_pin(&dir, b"old").unwrap();
        assert!(has_pin(&dir).unwrap());
        assert!(load_or_create(&dir).is_err());
        // A cancelled attempt drops the identity without calling save_pin.
        let retry = for_pairing(&dir).unwrap();
        assert!(retry.cert_pem() == first.cert_pem());
        assert!(retry.key_pem() == first.key_pem());
        drop(retry);
        assert!(save_pin(&dir, b"").is_err());
        assert!(save_pin(&dir, &vec![0; MAX_FILE as usize + 1]).is_err());
        assert_eq!(load_pin(&dir).unwrap(), b"old");

        // Simulate power loss just before the new pin is installed.
        let swap = dir.join("server.der.artemis-swap");
        fs::create_dir(&swap).unwrap();
        File::create_new(swap.join("artemis-v1")).unwrap();
        fs::write(swap.join("next"), b"pending").unwrap();
        fs::rename(dir.join("server.der"), swap.join("previous")).unwrap();
        assert!(has_pin(&dir).unwrap());
        assert!(load_or_create(&dir).is_err());
        assert_eq!(load_pin(&dir).unwrap(), b"old");
        assert!(for_pairing(&dir).unwrap().key_pem() == first.key_pem());
        save_pin(&dir, b"verified").unwrap();
        assert_eq!(load_pin(&dir).unwrap(), b"verified");
        assert!(!swap.exists());
        fs::write(dir.join("key.pem"), b"malformed").unwrap();
        assert!(for_pairing(&dir).is_err());
        assert_eq!(load_pin(&dir).unwrap(), b"verified");
        assert_eq!(fs::read(dir.join("key.pem")).unwrap(), b"malformed");
        assert_eq!(fs::read(dir.join("client.pem")).unwrap(), first.cert_pem());
        for pin in [b"old".as_slice(), b"verified"] {
            fs::remove_file(marker(&dir, pin)).unwrap();
        }
        for name in ["client.pem", "key.pem", "server.der"] {
            fs::remove_file(dir.join(name)).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }
}
