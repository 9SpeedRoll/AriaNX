use crate::{csv_header, Report};
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportPaths {
    pub json: PathBuf,
    pub csv: PathBuf,
}

pub fn safe_stem(requested: &str) -> String {
    let name: String = requested
        .bytes()
        .map(|b| match b {
            b'-' | b'_' => b as char,
            b if b.is_ascii_alphanumeric() => b as char,
            _ => '_',
        })
        .collect();
    let stem = name.trim_matches('_');
    if stem.is_empty() {
        "benchmark".into()
    } else {
        stem.to_owned()
    }
}

impl Report {
    pub fn save_in(&self, working_dir: impl AsRef<Path>) -> io::Result<ExportPaths> {
        self.save_in_with_json(working_dir, |path| fs::write(path, self.to_json()))
    }

    /// Keep the paired JSON/CSV transaction for platform-specific JSON extensions.
    pub fn save_in_with_json(
        &self,
        working_dir: impl AsRef<Path>,
        write_json: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<ExportPaths> {
        let epoch = self
            .captured_at
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        self.save_with_json(
            working_dir.as_ref().join("benchmarks"),
            &format!("benchmark_{epoch}"),
            write_json,
        )
    }

    /// Stage both files before replacing existing exports. A failed second
    /// rename restores the prior JSON. A failed rollback leaves its backup
    /// in the staging directory for recovery.
    pub fn save(&self, directory: impl AsRef<Path>, requested: &str) -> io::Result<ExportPaths> {
        self.save_with_json(directory, requested, |path| fs::write(path, self.to_json()))
    }

    fn save_with_json(
        &self,
        directory: impl AsRef<Path>,
        requested: &str,
        write_json: impl FnOnce(&Path) -> io::Result<()>,
    ) -> io::Result<ExportPaths> {
        let directory = directory.as_ref();
        fs::create_dir_all(directory)?;
        let stem = safe_stem(requested);
        let paths = ExportPaths {
            json: directory.join(format!("{stem}.json")),
            csv: directory.join(format!("{stem}.csv")),
        };
        let staging = directory.join(format!(".{stem}.tmp"));
        fs::create_dir(&staging)?;
        let json = staging.join("new.json");
        let csv = staging.join("new.csv");
        let backup = staging.join("previous.json");
        let result = (|| {
            write_json(&json)?;
            fs::write(&csv, csv_header() + &self.to_csv_row())?;
            let prior = match fs::symlink_metadata(&paths.json) {
                Ok(meta) if meta.is_file() => {
                    fs::rename(&paths.json, &backup)?;
                    true
                }
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "JSON target is not a regular file",
                    ))
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                Err(e) => return Err(e),
            };
            if let Err(e) = fs::rename(&json, &paths.json) {
                if prior {
                    fs::rename(&backup, &paths.json)?;
                }
                return Err(e);
            }
            if let Err(e) = fs::rename(&csv, &paths.csv) {
                if prior {
                    fs::rename(&backup, &paths.json)?;
                } else {
                    fs::remove_file(&paths.json)?;
                }
                return Err(e);
            }
            if prior {
                fs::remove_file(&backup)?;
            }
            Ok(paths)
        })();
        let _ = fs::remove_file(json);
        let _ = fs::remove_file(csv);
        let _ = fs::remove_dir(staging);
        result
    }
}
