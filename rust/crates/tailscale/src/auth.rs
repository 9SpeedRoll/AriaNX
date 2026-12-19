use crate::Result;
use artemis_remote::config::{auth_key_paths, parse_auth_key, AuthKeyError};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

pub struct AuthKeyFile {
    pub path: PathBuf,
    key: Zeroizing<String>,
}

impl AuthKeyFile {
    pub fn key(&self) -> &str {
        &self.key
    }
}

pub fn candidates(root: &Path, configured: Option<&Path>) -> Vec<PathBuf> {
    auth_key_paths(root, configured.unwrap_or_else(|| Path::new("")))
}

fn read(path: &Path) -> Result<Zeroizing<String>> {
    let mut input = Zeroizing::new(String::with_capacity(4097));
    File::open(path)
        .map_err(|_| "cannot open auth key file")?
        .take(4097)
        .read_to_string(&mut input)
        .map_err(|_| "cannot read auth key file")?;
    let key = parse_auth_key(&input).map_err(|err| match err {
        AuthKeyError::Size => "empty or oversized auth key file",
        AuthKeyError::Invalid => "invalid auth key",
        AuthKeyError::NoKey => "no auth key found in file",
        AuthKeyError::Missing | AuthKeyError::Unreadable => "cannot read auth key file",
    })?;
    Ok(Zeroizing::new(key.to_owned()))
}

pub fn load(root: &Path, configured: Option<&Path>) -> Result<AuthKeyFile> {
    let mut first_error = None;
    for path in candidates(root, configured)
        .into_iter()
        .filter(|p| p.is_file())
    {
        match read(&path) {
            Ok(key) => return Ok(AuthKeyFile { path, key }),
            Err(err) => {
                first_error.get_or_insert(err);
            }
        }
    }
    Err(first_error.unwrap_or("auth key file not found"))
}
