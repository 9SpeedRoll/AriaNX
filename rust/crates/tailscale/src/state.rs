use crate::{Key, Result};
use argon2::{Algorithm, Argon2, Params, Version};
use blake2::{digest::consts::U16, Blake2b, Digest};
use chacha20poly1305::{AeadInPlace, KeyInit, XChaCha20Poly1305};
#[cfg(target_os = "horizon")]
use getrandom::fill as random_fill;
#[cfg(not(target_os = "horizon"))]
use getrandom::getrandom as random_fill;
use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

const MAGIC: &[u8; 10] = b"ARTTS01\0\x01\0";
const HEADER: usize = 68;
const PAYLOAD: usize = 96;
const SIZE: usize = HEADER + PAYLOAD + 16;
const INVALID: &str = "invalid Tailscale state header";
const AUTH: &str = "Tailscale state authentication failed";
const MISSING: &str = "Tailscale state does not exist";

/// Machine, node and disco private keys in the fork's serialized order.
#[derive(PartialEq, Eq)]
pub struct Identity(Zeroizing<[u8; PAYLOAD]>);

impl Identity {
    pub fn new(machine: &Key, node: &Key, disco: &Key) -> Self {
        let mut keys = Zeroizing::new([0; PAYLOAD]);
        keys[..32].copy_from_slice(machine);
        keys[32..64].copy_from_slice(node);
        keys[64..].copy_from_slice(disco);
        Self(keys)
    }
    pub fn machine(&self) -> &Key {
        self.0[..32].try_into().unwrap()
    }
    pub fn node(&self) -> &Key {
        self.0[32..64].try_into().unwrap()
    }
    pub fn disco(&self) -> &Key {
        self.0[64..].try_into().unwrap()
    }
    pub fn weak(&self) -> bool {
        self.machine() == self.node()
            || self.machine() == self.disco()
            || self.node() == self.disco()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protection {
    Plain,
    Passphrase,
}

#[derive(Clone, Copy)]
pub struct Kdf {
    pub memory_kib: u32,
    pub passes: u32,
}
impl Default for Kdf {
    fn default() -> Self {
        Self {
            memory_kib: 16384,
            passes: 3,
        }
    }
}

fn protection(header: &[u8]) -> Result<Protection> {
    if !header.starts_with(MAGIC) {
        return Err(INVALID);
    }
    match header.get(10) {
        Some(0) => Ok(Protection::Plain),
        Some(1) => Ok(Protection::Passphrase),
        _ => Err(INVALID),
    }
}

fn cipher(header: &[u8], password: &[u8]) -> Result<XChaCha20Poly1305> {
    let field = |i: usize| u32::from_le_bytes(header[i..i + 4].try_into().unwrap());
    let (memory, passes, lanes) = (field(12), field(16), field(20));
    if !(8192..=32768).contains(&memory) || !(1..=10).contains(&passes) || lanes != 1 {
        return Err("unsupported state KDF parameters");
    }
    if password.is_empty() {
        return Err("passphrase is required");
    }
    let params = Params::new(memory, passes, lanes, Some(32)).map_err(|_| INVALID)?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password, &header[24..40], &mut *key)
        .map_err(|_| AUTH)?;
    Ok(XChaCha20Poly1305::new((&*key).into()))
}

fn encode(identity: &Identity, password: Option<&[u8]>, kdf: Kdf) -> Result<Zeroizing<[u8; SIZE]>> {
    let mut out = Zeroizing::new([0; SIZE]);
    let (header, body) = out.split_at_mut(HEADER);
    header[..10].copy_from_slice(MAGIC);
    header[10] = password.is_some() as u8;
    header[12..16].copy_from_slice(&kdf.memory_kib.to_le_bytes());
    header[16..20].copy_from_slice(&kdf.passes.to_le_bytes());
    header[20..24].copy_from_slice(&1u32.to_le_bytes());
    random_fill(&mut header[24..64]).map_err(|_| "state randomness unavailable")?;
    header[64..].copy_from_slice(&(PAYLOAD as u32).to_le_bytes());
    let (data, tag) = body.split_at_mut(PAYLOAD);
    data.copy_from_slice(&identity.0[..]);
    let mac = match password {
        Some(pass) => cipher(header, pass)?
            .encrypt_in_place_detached(header[40..64].into(), header, data)
            .map_err(|_| AUTH)?,
        None => Blake2b::<U16>::digest(data),
    };
    tag.copy_from_slice(&mac);
    Ok(out)
}

fn read(path: &Path, password: &[u8]) -> Result<Identity> {
    let mut file = File::open(path).map_err(|e| {
        if e.kind() == ErrorKind::NotFound {
            MISSING
        } else {
            "cannot open state"
        }
    })?;
    let mut bytes = Zeroizing::new([0; SIZE]);
    file.read_exact(&mut *bytes).map_err(|_| INVALID)?;
    if file.read(&mut [0]).map_err(|_| INVALID)? != 0 {
        return Err(INVALID);
    }
    let (header, body) = bytes.split_at_mut(HEADER);
    if header[64..] != (PAYLOAD as u32).to_le_bytes() {
        return Err(INVALID);
    }
    let (data, tag) = body.split_at_mut(PAYLOAD);
    match protection(header)? {
        Protection::Passphrase => cipher(header, password)?
            .decrypt_in_place_detached(header[40..64].into(), header, data, (&*tag).into())
            .map_err(|_| AUTH)?,
        Protection::Plain => {
            if Blake2b::<U16>::digest(&*data)[..] != *tag {
                return Err(AUTH);
            }
        }
    }
    Ok(Identity(Zeroizing::new((*data).try_into().unwrap())))
}

fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(_) => Err("cannot remove state file"),
    }
}

/// One writer per state path. Only a verified primary or backup can be loaded.
pub struct StateStore(pub PathBuf);
impl StateStore {
    pub fn has_state(&self) -> bool {
        self.0.is_file() || self.sidecar(".bak").is_file()
    }
    pub(crate) fn sidecar(&self, suffix: &str) -> PathBuf {
        let mut path = self.0.as_os_str().to_owned();
        path.push(suffix);
        path.into()
    }
    pub fn protection(&self) -> Result<Protection> {
        self.saved_protection()?.ok_or(MISSING)
    }
    /// Inspect a header without unlocking, restoring or creating an identity.
    pub fn saved_protection(&self) -> Result<Option<Protection>> {
        let mut file = match File::open(&self.0) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => match File::open(self.sidecar(".bak")) {
                Ok(file) => file,
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
                Err(_) => return Err("cannot open state backup"),
            },
            Err(_) => return Err("cannot open state"),
        };
        let mut bytes = [0; 12];
        file.read_exact(&mut bytes).map_err(|_| INVALID)?;
        protection(&bytes).map(Some)
    }
    /// Offline operation. Authenticate the current identity before replacing
    /// its envelope. None explicitly selects plain storage.
    pub fn change_protection(&self, current: &[u8], new: Option<&[u8]>) -> Result<()> {
        if new.is_some_and(<[u8]>::is_empty) {
            return Err("passphrase is required");
        }
        let identity = self.load(current)?;
        if identity.weak() {
            return Err("unsafe saved Tailscale identity");
        }
        self.save(&identity, new, Kdf::default())
    }
    pub fn save(&self, identity: &Identity, password: Option<&[u8]>, kdf: Kdf) -> Result<()> {
        let bytes = encode(identity, password, kdf)?;
        if let Some(dir) = self.0.parent() {
            fs::create_dir_all(dir).map_err(|_| "cannot create state directory")?
        }
        let tmp = self.sidecar(".tmp");
        let bak = self.sidecar(".bak");
        remove_file(&tmp)?;
        let mut options = OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&tmp)
            .map_err(|_| "cannot create temporary state")?;
        let result = file.write_all(&bytes[..]).and_then(|_| file.sync_all());
        drop(file);
        let install = result
            .map_err(|_| "cannot write state")
            .and_then(|_| self.install(&tmp, &bak));
        if install.is_err() {
            let _ = remove_file(&tmp);
        }
        install
    }
    fn install(&self, tmp: &Path, bak: &Path) -> Result<()> {
        if self.0.try_exists().map_err(|_| "cannot check state")? {
            if !self.0.is_file() {
                return Err("invalid state path");
            }
            remove_file(bak)?;
            fs::rename(&self.0, bak).map_err(|_| "cannot back up state")?;
        }
        if fs::rename(tmp, &self.0).is_err() {
            let _ = fs::rename(bak, &self.0);
            return Err("cannot install state");
        }
        remove_file(bak)
    }
    pub fn load(&self, password: &[u8]) -> Result<Identity> {
        // Recover only an interrupted rename. An existing primary may have
        // stronger protection than its backup and must never be bypassed.
        match read(&self.0, password) {
            Err(MISSING) => {
                let bak = self.sidecar(".bak");
                let identity = read(&bak, password)?;
                fs::rename(bak, &self.0).map_err(|_| "cannot restore state backup")?;
                Ok(identity)
            }
            result => result,
        }
    }
    pub fn load_or_create(&self, password: Option<&[u8]>) -> Result<Identity> {
        match self.load(password.unwrap_or_default()) {
            Ok(identity) if !identity.weak() => return Ok(identity),
            Ok(_) | Err(MISSING) => {}
            Err(err) => return Err(err),
        }
        let mut identity = Identity(Zeroizing::new([0; PAYLOAD]));
        random_fill(&mut identity.0[..]).map_err(|_| "identity randomness unavailable")?;
        if identity.weak() {
            return Err("random source returned repeated key material");
        }
        self.save(&identity, password, Kdf::default())?;
        Ok(identity)
    }
    pub fn remove(&self) -> Result<()> {
        for suffix in [".tmp", ".bak", ""] {
            remove_file(&self.sidecar(suffix))?;
        }
        Ok(())
    }
}
