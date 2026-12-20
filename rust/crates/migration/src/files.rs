//! Only fixed child names and validated slots are joined to the supplied parent.
//! The application must have exclusive access to the tree during import.
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
};
use zeroize::Zeroizing;

fn metadata(path: &Path) -> io::Result<Option<Metadata>> {
    let entry = match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Includes directory junctions even when is_symlink() is false.
        if entry.file_attributes() & 0x400 != 0 {
            return Err(ErrorKind::InvalidInput.into());
        }
    }
    if entry.is_symlink() {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(Some(entry))
}

pub fn directory(path: &Path) -> io::Result<bool> {
    match metadata(path)? {
        Some(meta) if meta.is_dir() => Ok(true),
        Some(_) => Err(ErrorKind::NotADirectory.into()),
        None => Ok(false),
    }
}

pub fn parent(root: &Path) -> io::Result<PathBuf> {
    if root.as_os_str().is_empty() || root.components().any(|c| c == Component::ParentDir) {
        return Err(ErrorKind::InvalidInput.into());
    }
    #[cfg(windows)]
    if let Some(Component::Prefix(p)) = root.components().next() {
        if !matches!(p.kind(), std::path::Prefix::Disk(_)) || !root.is_absolute() {
            return Err(ErrorKind::InvalidInput.into());
        }
    }
    #[cfg(not(target_os = "horizon"))]
    let root = std::path::absolute(root)?;
    #[cfg(target_os = "horizon")]
    let root = {
        if root != Path::new("sdmc:/switch") {
            return Err(ErrorKind::InvalidInput.into());
        }
        root.to_path_buf()
    };
    let mut path = PathBuf::new();
    for part in root.components() {
        path.push(part);
        if let Component::Normal(name) = part {
            #[cfg(target_os = "horizon")]
            if path == Path::new("sdmc:") {
                continue;
            }
            if name.as_encoded_bytes().contains(&b':') || !directory(&path)? {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    "invalid configuration parent",
                ));
            }
        }
    }
    Ok(root)
}

/// A directory, broken link or special file must never look like a missing file.
pub fn file(path: &Path) -> io::Result<bool> {
    match metadata(path)? {
        Some(meta) if meta.is_file() => Ok(true),
        Some(_) => Err(ErrorKind::InvalidInput.into()),
        None => Ok(false),
    }
}

pub fn read(path: &Path, max: usize) -> io::Result<Zeroizing<Vec<u8>>> {
    if !file(path)? {
        return Err(ErrorKind::NotFound.into());
    }
    let mut bytes = Zeroizing::new(Vec::new());
    File::open(path)?
        .take(max as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

pub fn ensure_dir(path: &Path) -> io::Result<()> {
    if !directory(path)? {
        fs::create_dir(path)?;
    }
    Ok(())
}

/// Roll back only files successfully created by this invocation. Never rename
/// over a destination or delete an existing file, even on a failed second write.
#[derive(Default)]
pub struct NewFiles(Vec<PathBuf>);

impl NewFiles {
    pub fn write(&mut self, path: PathBuf, data: &[u8]) -> io::Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut output = options.open(&path)?;
        self.0.push(path);
        output.write_all(data)?;
        output.sync_all()
    }

    /// Use the same pretty-printed, bounded serializer as ProfileStore::load.
    /// The settings writer syncs a private temp file before publishing. Under
    /// exclusive import access, track only the newly published primary.
    pub fn write_profiles(
        &mut self,
        path: PathBuf,
        store: &artemis_settings::ProfileStore,
    ) -> io::Result<()> {
        if super::configured(&path)? {
            return Err(ErrorKind::AlreadyExists.into());
        }
        store.export_json(&path)?;
        self.0.push(path);
        Ok(())
    }

    pub fn commit(mut self) {
        self.0.clear();
    }
}

impl Drop for NewFiles {
    fn drop(&mut self) {
        for path in self.0.iter().rev() {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_settings::ProfileStore;

    #[test]
    fn late_failure_rolls_back_generated_profile_without_removing_existing_files() {
        let root =
            std::env::temp_dir().join(format!("aria-import-rollback-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let primary = root.join("profile.json");
        let settings = root.join("settings.json");
        fs::write(&settings, b"existing").unwrap();
        let store = ProfileStore::default();
        {
            let mut created = NewFiles::default();
            created.write_profiles(primary.clone(), &store).unwrap();
            assert!(primary.is_file());
            assert_eq!(
                created.write(settings.clone(), b"new").unwrap_err().kind(),
                ErrorKind::AlreadyExists
            );
        }
        assert!(!primary.exists());
        assert_eq!(fs::read(&settings).unwrap(), b"existing");
        fs::write(&primary, b"preserved").unwrap();
        assert_eq!(
            NewFiles::default()
                .write_profiles(primary.clone(), &store)
                .unwrap_err()
                .kind(),
            ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(primary).unwrap(), b"preserved");
        fs::remove_dir_all(root).unwrap();
    }
}
