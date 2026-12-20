//! A separate key directory per host keeps exact server certificate pins
//! independent of changes to the host's IP address.
//!
//! Pairing and authenticated requests use a stable ID derived from the client PEM.
//! Explicitly importing the same identity on two installations shares that
//! identity. Hosts may also recognize the shared client certificate directly.
use crate::control::Result;
use artemis_pairing::Identity;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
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

fn write_identity(dir: &Path, identity: &Identity) -> Result<()> {
    let cert = dir.join("client.pem");
    write_new(&cert, identity.cert_pem())?;
    if let Err(err) = write_new(&dir.join("key.pem"), identity.key_pem()) {
        let _ = fs::remove_file(cert);
        return Err(err);
    }
    Ok(())
}

// Use a new sibling on every attempt. An interrupted stage is neither a
// credential slot nor a reason to adopt or delete an unknown private key.
fn stage_identity(dir: &Path, identity: &Identity) -> Result<PathBuf> {
    let parent = dir.parent().ok_or("Missing credential directory name")?;
    fs::create_dir_all(parent)?;
    let mut nonce = [0; 16];
    getrandom::fill(&mut nonce).map_err(|_| "Cannot stage client identity")?;
    let stage = parent.join(format!(".aria-id-{:032x}", u128::from_le_bytes(nonce)));
    fs::create_dir(&stage)?;
    if let Err(error) = write_identity(&stage, identity) {
        let _ = fs::remove_dir(&stage);
        return Err(error);
    }
    Ok(stage)
}

fn publish_identity(dir: &Path, identity: Identity) -> Result<Identity> {
    let stage = stage_identity(dir, &identity)?;
    // Some platforms allow a rename over an empty directory. Leave any
    // directory we discover here intact, including an unrelated CLI folder.
    let publish = dir.try_exists().and_then(|exists| {
        if exists {
            Err(std::io::ErrorKind::AlreadyExists.into())
        } else {
            fs::rename(&stage, dir)
        }
    });
    if let Err(error) = publish {
        // Only these two files were created by this attempt. Never recurse.
        let _ = fs::remove_file(stage.join("key.pem"));
        let _ = fs::remove_file(stage.join("client.pem"));
        let _ = fs::remove_dir(stage);
        // A concurrent pairing may have installed an identity first. Return
        // only the winner, and only if the slot is complete and unpinned.
        if dir.try_exists()? && !has_pin(dir)? {
            return load(dir);
        }
        return Err(error.into());
    }
    Ok(identity)
}

pub fn load_or_create(dir: &Path) -> Result<Identity> {
    if !dir.try_exists()? {
        return publish_identity(dir, Identity::generate()?);
    }
    if has_pin(dir)? {
        return Err("Directory already has a paired host".into());
    }
    if dir.join("client.pem").try_exists()? || dir.join("key.pem").try_exists()? {
        return load(dir);
    }
    // Existing CLI directories may contain unrelated files and cannot be
    // replaced. Both files are create-only, and partial slots fail closed.
    let identity = Identity::generate()?;
    write_identity(dir, &identity)?;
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
    fn interrupted_stages_are_inert_and_never_consumed_on_retry() {
        let root = std::env::temp_dir().join(format!("aria-staging-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let dir = root.join("key/host");
        let old = Identity::generate().unwrap();
        let incomplete = stage_identity(&dir, &old).unwrap();
        fs::remove_file(incomplete.join("key.pem")).unwrap();
        let complete = stage_identity(&dir, &old).unwrap();
        fs::write(complete.join("server.der"), b"untrusted").unwrap();
        assert!(!dir.exists());
        let created = load_or_create(&dir).unwrap();
        assert!(created.cert_pem() != old.cert_pem());
        assert!(!has_pin(&dir).unwrap());
        assert!(load(&dir).unwrap().key_pem() == created.key_pem());
        assert_eq!(fs::read_dir(dir.parent().unwrap()).unwrap().count(), 3);
        assert_eq!(client_certificate(&incomplete).unwrap(), old.cert_pem());
        assert!(load(&complete).unwrap().key_pem() == old.key_pem());
        assert_eq!(load_pin(&complete).unwrap(), b"untrusted");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn competing_fresh_publications_use_one_identity_and_leave_no_staging_files() {
        let root = std::env::temp_dir().join(format!("aria-publish-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let dir = root.join("host.with.dots");
        let first = Identity::generate().unwrap();
        let second = Identity::generate().unwrap();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| publish_identity(&dir, first).unwrap());
            let other = publish_identity(&dir, second).unwrap();
            let winner = worker.join().unwrap();
            assert!(winner.cert_pem() == other.cert_pem());
            assert!(winner.key_pem() == load(&dir).unwrap().key_pem());
        });
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn publication_never_replaces_a_raced_directory_partial_key_or_pin() {
        let root = std::env::temp_dir().join(format!("aria-race-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let dir = root.join("existing");
        fs::create_dir(&dir).unwrap();
        assert!(publish_identity(&dir, Identity::generate().unwrap()).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::write(dir.join("notes"), b"unrelated").unwrap();
        let unrelated = root.join(".aria-id-unknown");
        fs::create_dir(&unrelated).unwrap();
        fs::write(unrelated.join("key.pem"), b"foreign").unwrap();
        fs::write(dir.join("client.pem"), b"partial").unwrap();
        assert!(publish_identity(&dir, Identity::generate().unwrap()).is_err());
        assert!(load_or_create(&dir).is_err());
        assert_eq!(client_certificate(&dir).unwrap(), b"partial");
        assert!(!dir.join("key.pem").exists());
        fs::remove_file(dir.join("client.pem")).unwrap();
        let existing = load_or_create(&dir).unwrap();
        save_pin(&dir, b"saved").unwrap();
        assert!(publish_identity(&dir, Identity::generate().unwrap()).is_err());
        assert!(load(&dir).unwrap().key_pem() == existing.key_pem());
        assert_eq!(load_pin(&dir).unwrap(), b"saved");
        assert_eq!(fs::read(dir.join("notes")).unwrap(), b"unrelated");
        assert_eq!(fs::read(unrelated.join("key.pem")).unwrap(), b"foreign");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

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
        // The second create-new lost a race. Roll back our certificate only.
        assert!(write_identity(&dir, &Identity::generate().unwrap()).is_err());
        assert!(!dir.join("client.pem").exists());
        assert!(load_or_create(&dir).is_err());
        assert_eq!(fs::read(&key).unwrap(), b"existing");
        save_pin(&dir, b"first").unwrap();
        assert!(for_pairing(&dir).is_err());
        assert!(load_or_create(&dir).is_err());
        assert_eq!(load_pin(&dir).unwrap(), b"first");
        fs::remove_file(key).unwrap();
        fs::remove_file(dir.join("server.der")).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn pin_replacement_and_rollback_require_the_expected_leaf() {
        let dir = std::env::temp_dir().join(format!("aria-pin-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        install_pin_if(&dir, None, b"old").unwrap();
        assert!(install_pin_if(&dir, None, b"new").is_err());
        install_pin_if(&dir, Some(b"old"), b"new").unwrap();
        assert!(install_pin_if(&dir, Some(b"raced"), b"old").is_err());
        assert_eq!(load_pin(&dir).unwrap(), b"new");
        install_pin_if(&dir, Some(b"new"), b"old").unwrap();
        assert_eq!(load_pin(&dir).unwrap(), b"old");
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
        for name in ["client.pem", "key.pem", "server.der"] {
            fs::remove_file(dir.join(name)).unwrap();
        }
        fs::remove_dir(dir).unwrap();
    }
}
