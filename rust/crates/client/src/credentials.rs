//! A separate key directory per host keeps exact server certificate pins
//! independent of changes to the host's IP address.
use crate::control::Result;
use artemis_pairing::Identity;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::Path;
use zeroize::Zeroizing;

const MAX_FILE: u64 = 64 * 1024;

fn read(path: &Path) -> Result<Vec<u8>> {
    let mut value = Vec::new();
    File::open(path)?
        .take(MAX_FILE + 1)
        .read_to_end(&mut value)?;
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

pub fn load(dir: &Path) -> Result<Identity> {
    let key = Zeroizing::new(read(&dir.join("key.pem"))?);
    Ok(Identity::from_pem(&read(&dir.join("client.pem"))?, &key)?)
}

pub fn load_or_create(dir: &Path) -> Result<Identity> {
    if dir.join("server.der").try_exists()? {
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

pub fn save_pin(dir: &Path, der: &[u8]) -> Result<()> {
    if der.is_empty() || der.len() as u64 > MAX_FILE {
        return Err("Invalid host certificate length".into());
    }
    write_new(&dir.join("server.der"), der)
}

pub fn load_pin(dir: &Path) -> Result<Vec<u8>> {
    read(&dir.join("server.der"))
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
    fn refuses_overwrites_and_partial_keys() {
        let dir = std::env::temp_dir().join(format!("artemis-keytest-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let key = dir.join("key.pem");
        fs::write(&key, b"existing").unwrap();
        assert!(load_or_create(&dir).is_err());
        assert_eq!(fs::read(&key).unwrap(), b"existing");
        save_pin(&dir, b"first").unwrap();
        assert!(save_pin(&dir, b"replacement").is_err());
        assert_eq!(load_pin(&dir).unwrap(), b"first");
        fs::remove_file(key).unwrap();
        fs::remove_file(dir.join("server.der")).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
