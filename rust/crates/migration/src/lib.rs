//! One-way migration from the C++ directory layout. Run before loading profiles
//! and with both clients closed. Configuration never establishes host trust.
#![forbid(unsafe_code)]

mod files;

use artemis_library::{Host, HostLibrary};
use artemis_pairing::Identity;
use artemis_settings::{ProfileStore, Settings, MAX_SETTINGS_BYTES};
use files::{directory, ensure_dir, file, read, NewFiles};
use std::{
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
};

const CURRENT: &str = "Artemis-Switch";
const LEGACY: &str = "Moonlight-Switch";
const SETTINGS: &str = "settings.json";
const PROFILES: [&str; 2] = ["profile.json", "artemis_profiles.json"];
// Settings::load opens exactly these additional documents.
const SIDECARS: [&str; 6] = [
    "artemis_stream.json",
    "artemis_advanced_stream.json",
    "artemis_motion.json",
    "artemis_video_scale.json",
    "artemis_zoom_pan.json",
    "artemis_input.json",
];
const MAX_PEM: usize = 64 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum Migration {
    AlreadyConfigured,
    NoLegacySettings,
    Copied {
        files: Vec<&'static str>,
        hosts: usize,
    },
}

fn config_error(e: io::Error) -> io::Error {
    // Parser diagnostics can include raw JSON values. Retain actual I/O failures.
    if matches!(e.kind(), ErrorKind::InvalidData | ErrorKind::UnexpectedEof) {
        io::Error::new(ErrorKind::InvalidData, "invalid legacy configuration")
    } else {
        e
    }
}

// A libnx save can temporarily move the original into the swap directory.
// Respect the same recovery decision as the loader before publishing a legacy
// file that would shadow the newer copy. Keep explicit path checks for links.
fn configured(path: &Path) -> io::Result<bool> {
    Ok(file(path)? || artemis_settings::open_saved(path)?.is_some())
}

fn hosts_in(home: &Path) -> io::Result<HostLibrary> {
    if !directory(home)? || !configured(&home.join(SETTINGS))? {
        return Err(io::Error::new(ErrorKind::NotFound, "missing settings.json"));
    }
    for name in SIDECARS {
        file(&home.join(name))?;
    }
    let settings = Settings::load(home).map_err(config_error)?;
    HostLibrary::from_settings(&settings)
        .map_err(|_| io::Error::new(ErrorKind::InvalidData, "invalid saved host"))
}

/// Supply the existing parent of the two application folders, e.g. sdmc:/switch.
/// Like app/src/main.cpp, leave an existing Artemis configuration alone.
/// Validate via read-only loaders and preserve original bytes, including unknown fields.
pub fn migrate(parent: impl AsRef<Path>) -> io::Result<Migration> {
    let root = files::parent(parent.as_ref())?;
    let target = root.join(CURRENT);
    if directory(&target)? && configured(&target.join(SETTINGS))? {
        return Ok(Migration::AlreadyConfigured);
    }
    let source = root.join(LEGACY);
    if !directory(&source)? || !file(&source.join(SETTINGS))? {
        return Ok(Migration::NoLegacySettings);
    }

    let mut names = Vec::new();
    for name in SIDECARS {
        let exists = file(&source.join(name))?;
        if !configured(&target.join(name))? && exists {
            names.push(name);
        }
    }
    let library = hosts_in(&source)?;
    let hosts = library.list().len();
    let keys = target.join("key");
    if directory(&keys)? {
        for host in library.list() {
            // Never let imported metadata activate an orphaned pin on this card.
            if directory(&keys.join(host.credential_id()))? {
                return Err(io::Error::new(
                    ErrorKind::AlreadyExists,
                    "existing host credentials conflict with migration",
                ));
            }
        }
    }

    // Treat the two filenames as a single library: a new primary would mask
    // existing legacy bindings. ProfileStore::load would write to the source.
    let primary = configured(&target.join(PROFILES[0]))?;
    let fallback = configured(&target.join(PROFILES[1]))?;
    if !primary && !fallback {
        for name in PROFILES {
            let path = source.join(name);
            if file(&path)? {
                ProfileStore::default()
                    .import_json(path, false)
                    .map_err(config_error)?;
                names.push(name);
            }
        }
    }

    // Publish settings last. An ordinary write failure rolls back new files.
    names.push(SETTINGS);
    ensure_dir(&target)?;
    let mut created = NewFiles::default();
    for name in &names {
        let bytes = read(&source.join(name), MAX_SETTINGS_BYTES)?;
        created.write(target.join(name), &bytes)?;
    }
    created.commit();
    Ok(Migration::Copied {
        files: names,
        hosts,
    })
}

#[derive(Clone, Copy, Debug)]
pub enum Source {
    Artemis,
    Moonlight,
}

/// Select a saved host by its exact preferred address, validate a C++ shared
/// client identity and copy it to a *new* per-host slot.
/// The returned directory is suitable for the client's pair command. No host
/// certificate is imported, even if a file named server.der is present.
pub fn import_identity(
    parent: impl AsRef<Path>,
    source: Source,
    address: &str,
) -> io::Result<PathBuf> {
    import(parent.as_ref(), source, address, None)
}

/// The interactive client confirms a specific saved host. Re-read the selected
/// row before copying a private key, so a changed address, route or credential
/// slot cannot redirect consent to a different host.
pub fn import_identity_for_host(
    parent: impl AsRef<Path>,
    source: Source,
    selected: &Host,
) -> io::Result<PathBuf> {
    import(
        parent.as_ref(),
        source,
        selected.preferred_address(),
        Some(selected),
    )
}

fn import(
    parent: &Path,
    source: Source,
    address: &str,
    selected: Option<&Host>,
) -> io::Result<PathBuf> {
    if matches!(address, "" | "." | "..")
        || address.contains(['/', '\\'])
        || address.chars().any(char::is_whitespace)
    {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "invalid host address",
        ));
    }
    let root = files::parent(parent)?;
    let current = root.join(CURRENT);
    let library = hosts_in(&current)?;
    let mut matches = library
        .list()
        .iter()
        .filter(|h| h.preferred_address() == address);
    let host = matches
        .next()
        .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "unknown saved host"))?;
    if matches.next().is_some() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "ambiguous saved host",
        ));
    }
    if selected.is_some_and(|expected| expected != host) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "selected host changed",
        ));
    }
    let credentials = current.join("key");
    let destination = credentials.join(host.credential_id());
    if directory(&credentials)? && directory(&destination)? {
        return Err(ErrorKind::AlreadyExists.into());
    }
    let home = root.join(match source {
        Source::Artemis => CURRENT,
        Source::Moonlight => LEGACY,
    });
    let keys = home.join("key");
    if !directory(&home)? || !directory(&keys)? {
        return Err(ErrorKind::NotFound.into());
    }
    let cert = read(&keys.join("client.pem"), MAX_PEM)?;
    let key = read(&keys.join("key.pem"), MAX_PEM)?;
    // PEM parsers accept arbitrary preambles. The entire client PEM goes on
    // the wire during pairing, so never import hidden text along with it.
    let public = cert.trim_ascii();
    if !public.starts_with(b"-----BEGIN CERTIFICATE-----")
        || !public.ends_with(b"-----END CERTIFICATE-----")
    {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "expected a client certificate",
        ));
    }
    let identity = Identity::from_pem(&cert, &key).map_err(|_| {
        io::Error::new(
            ErrorKind::InvalidData,
            "invalid or mismatched client identity",
        )
    })?;

    ensure_dir(&credentials)?;
    // Publish both files together. Interrupted copies remain outside the
    // credential slot. Never reuse or discard a previous staging directory.
    let staging = destination.with_extension("import");
    fs::create_dir(&staging)?;
    let result = (|| {
        let mut created = NewFiles::default();
        created.write(staging.join("key.pem"), identity.key_pem())?;
        created.write(staging.join("client.pem"), identity.cert_pem())?;
        if directory(&destination)? {
            return Err(ErrorKind::AlreadyExists.into());
        }
        fs::rename(&staging, &destination)?;
        created.commit();
        Ok(())
    })();
    if let Err(error) = result {
        let _ = fs::remove_dir(&staging);
        return Err(error);
    }
    Ok(destination)
}
