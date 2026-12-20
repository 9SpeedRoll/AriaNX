//! libnx returns EEXIST instead of replacing an existing file. Use the normal
//! atomic rename first. Only the fallback needs a recoverable two-rename swap.
//! Callers serialize access within the app. As with the other SD card stores,
//! do not edit the same directory from another process while saving.
use super::id;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, ErrorKind, Write},
    path::{Path, PathBuf},
};

#[cfg(test)]
mod tests;

fn exists(path: &Path, directory: bool) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
        Ok(meta) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err(ErrorKind::InvalidData.into());
                }
            }
            if (directory && meta.is_dir()) || (!directory && meta.is_file()) {
                Ok(true)
            } else {
                Err(ErrorKind::InvalidData.into())
            }
        }
    }
}

struct Swap {
    dir: PathBuf,
    marker: PathBuf,
    previous: PathBuf,
    next: PathBuf,
}

impl Swap {
    fn new(path: &Path) -> io::Result<Self> {
        let mut name = path.file_name().ok_or(ErrorKind::InvalidInput)?.to_owned();
        name.push(".artemis-swap");
        let dir = path.with_file_name(name);
        Ok(Self {
            marker: dir.join("artemis-v1"),
            previous: dir.join("previous"),
            next: dir.join("next"),
            dir,
        })
    }

    // A directory without our marker could belong to the user. Never follow
    // links or recursively clean a directory, even after a failed install.
    fn active(&self) -> io::Result<bool> {
        if !exists(&self.dir, true)? {
            return Ok(false);
        }
        let mut marked = false;
        let mut empty = true;
        for entry in fs::read_dir(&self.dir)? {
            empty = false;
            let path = entry?.path();
            if path == self.marker && exists(&path, false)? && fs::metadata(&path)?.len() == 0 {
                marked = true;
            } else if path != self.previous && path != self.next {
                return Err(ErrorKind::AlreadyExists.into());
            }
        }
        if !empty && !marked {
            return Err(ErrorKind::AlreadyExists.into());
        }
        Ok(marked)
    }

    fn begin(&self) -> io::Result<()> {
        if !exists(&self.dir, true)? {
            fs::create_dir(&self.dir)?;
        }
        File::create_new(&self.marker)?.sync_all()
    }

    fn clear(&self) -> io::Result<()> {
        fs::remove_file(&self.marker)?;
        fs::remove_dir(&self.dir)
    }

    fn recover(
        &self,
        path: &Path,
        rename: &impl Fn(&Path, &Path) -> io::Result<()>,
    ) -> io::Result<bool> {
        let installed = exists(path, false)?;
        if !self.active()? {
            return Ok(installed);
        }
        let previous = exists(&self.previous, false)?;
        let next = exists(&self.next, false)?;
        match (installed, previous, next) {
            // Old file was moved aside. Restore it before staging another save.
            (false, true, _) => rename(&self.previous, path)?,
            // The new file was installed but cleanup was interrupted.
            (true, true, false) => fs::remove_file(&self.previous)?,
            // An unexpected file appeared during rollback, or both copies
            // disappeared. Preserve the evidence instead of guessing.
            (true, true, true) | (false, false, _) => return Err(ErrorKind::AlreadyExists.into()),
            _ => {}
        }
        if next {
            fs::remove_file(&self.next)?;
        }
        self.clear()?;
        Ok(true)
    }
}

// Read-only recovery also works for imported profiles and read-only media.
// A later save repairs the original pathname before touching either copy.
pub(super) fn readable(path: &Path) -> io::Result<Option<PathBuf>> {
    let installed = exists(path, false)?;
    let swap = Swap::new(path)?;
    if !swap.active()? {
        return Ok(installed.then(|| path.to_owned()));
    }
    match (
        installed,
        exists(&swap.previous, false)?,
        exists(&swap.next, false)?,
    ) {
        // Neither the pending nor a conflicting third file is trusted.
        (true, true, true) | (false, false, _) => Err(ErrorKind::InvalidData.into()),
        (false, true, _) => Ok(Some(swap.previous)),
        (true, _, _) => Ok(Some(path.to_owned())),
    }
}

pub(super) fn install(
    path: &Path,
    bytes: &[u8],
    rename: impl Fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let swap = Swap::new(path)?;
    let replacing = swap.recover(path, &rename)?;
    let tmp = path.with_file_name(format!("{}.tmp", id()));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    // Horizon can reject a rename or deletion of an open SD file. Close
    // the handle on both paths, before publishing or removing the stage.
    drop(file);
    let stage = written.and_then(|()| match rename(&tmp, path) {
        Ok(()) => Ok(false),
        Err(e) if e.kind() == ErrorKind::AlreadyExists && replacing && exists(path, false)? => {
            swap.begin()?;
            rename(&tmp, &swap.next)?;
            Ok(true)
        }
        Err(e) => Err(e),
    });
    match stage {
        Ok(false) => return Ok(()),
        Ok(true) => {}
        Err(e) => {
            // Only our successful create_new allows cleanup of this path.
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    }
    if let Err(e) = rename(path, &swap.previous) {
        let _ = swap.recover(path, &rename);
        return Err(e);
    }
    if let Err(install_error) = rename(&swap.next, path) {
        // A failed restore must leave both previous and next for recovery.
        swap.recover(path, &rename)?;
        return Err(install_error);
    }
    // The install committed. A cleanup failure must not be reported as a
    // failed save. The next writer will resume cleanup before replacing.
    if fs::remove_file(&swap.previous).is_ok() {
        let _ = swap.clear();
    }
    Ok(())
}
