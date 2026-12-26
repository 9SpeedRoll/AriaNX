//! Explicit, one-way import from a selected C++ directory. Never run during
//! startup. Configuration and client credentials never establish host trust.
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

pub const CURRENT: &str = "AriaNX";
const SETTINGS: &str = "settings.json";
const PROFILES: [&str; 2] = ["profile.json", "artemis_profiles.json"];
// Only import the sidecars validated by Settings::load.
const SIDECARS: [&str; 6] = [
    "artemis_stream.json",
    "artemis_advanced_stream.json",
    "artemis_motion.json",
    "artemis_video_scale.json",
    "artemis_zoom_pan.json",
    "artemis_input.json",
];
// Optional metadata is read best-effort by Settings::load. Check its path
// as well, even though these documents are never copied.
const OPTIONAL: [&str; 2] = ["artemis_display.json", "artemis_apollo_hosts.json"];
const MAX_PEM: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Artemis,
    AriaNxRust,
    ArtemisNx,
    Moonlight,
}

impl Source {
    pub const fn directory(self) -> &'static str {
        match self {
            Self::Artemis => "Artemis-Switch",
            Self::AriaNxRust => "AriaNX-Rust",
            Self::ArtemisNx => "Artemis-NX",
            Self::Moonlight => "Moonlight-Switch",
        }
    }
}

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
    for name in SIDECARS.into_iter().chain(OPTIONAL) {
        file(&home.join(name))?;
    }
    let settings = Settings::load(home).map_err(config_error)?;
    HostLibrary::from_settings(&settings)
        .map_err(|_| io::Error::new(ErrorKind::InvalidData, "invalid saved host"))
}

/// Explicit compatibility entry point for the original Moonlight importer.
pub fn migrate(parent: impl AsRef<Path>) -> io::Result<Migration> {
    migrate_from(parent, Source::Moonlight)
}

/// Read only the selected legacy folder. Keep any existing Rust profiles or
/// sidecars and never merge a second settings file into an existing library.
pub fn migrate_from(parent: impl AsRef<Path>, source: Source) -> io::Result<Migration> {
    let root = files::parent(parent.as_ref())?;
    copy_settings(&root, source)
}

/// The Switch UI only offers a first-install import. An executable, logs or
/// cache may already be present, but settings, profiles and key slots must not.
pub fn import_into_empty(parent: impl AsRef<Path>, source: Source) -> io::Result<Migration> {
    let root = files::parent(parent.as_ref())?;
    let target = root.join(CURRENT);
    if directory(&target)? {
        if directory(&target.join("key"))? {
            return Ok(Migration::AlreadyConfigured);
        }
        for name in [SETTINGS]
            .into_iter()
            .chain(PROFILES)
            .chain(SIDECARS)
            .chain(OPTIONAL)
        {
            if configured(&target.join(name))? {
                return Ok(Migration::AlreadyConfigured);
            }
        }
    }
    copy_settings(&root, source)
}

// A legacy settings document may contain a setup key, config paths pointing
// into another app's tree and consent to connect to a VPN at startup. Keep
// that state with the old client. The user can configure the provider anew.
fn isolate_network_settings(bytes: &mut Vec<u8>) -> io::Result<()> {
    let mut document: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| config_error(e.into()))?;
    let Some(settings) = document.get_mut("settings").and_then(|v| v.as_object_mut()) else {
        return Ok(());
    };
    let mut changed = false;
    for key in [
        "wireguard_enabled",
        "wireguard_config_path",
        "remote_access_auto_connect",
        "remote_access_provider",
        "netbird_setup_key",
        "netbird_config_path",
        "netbird_server",
        "tailscale_auth_key_path",
        "tailscale_hostname",
        "tailscale_control_host",
        "tailscale_control_port",
        "tailscale_control_public_key",
    ] {
        changed |= settings.remove(key).is_some();
    }
    if changed {
        use zeroize::Zeroize;
        bytes.zeroize();
        serde_json::to_writer(&mut *bytes, &document)?;
        if bytes.len() > MAX_SETTINGS_BYTES {
            return Err(ErrorKind::InvalidData.into());
        }
    }
    Ok(())
}

fn copy_settings(root: &Path, source: Source) -> io::Result<Migration> {
    let target = root.join(CURRENT);
    if directory(&target)? && configured(&target.join(SETTINGS))? {
        return Ok(Migration::AlreadyConfigured);
    }
    let source = root.join(source.directory());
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

    // Mirror ProfileStore::load's priority without ever saving to the source.
    // An existing destination library, including a recoverable swap, wins.
    let [primary, fallback] = PROFILES;
    let mut generate = None;
    if !configured(&target.join(primary))? && !configured(&target.join(fallback))? {
        let mut store = ProfileStore::default();
        if file(&source.join(primary))? {
            store
                .import_json(source.join(primary), false)
                .map_err(config_error)?;
            // Preserve the authoritative document, including unknown fields.
            // A shadowed fallback is never opened, even if it is malformed.
        } else {
            if file(&source.join(fallback))? {
                store
                    .import_json(source.join(fallback), false)
                    .map_err(config_error)?;
            } else {
                store.add_missing_defaults();
            }
            generate = Some(store);
        }
        // Let the real writer check the normalized size before any sidecars.
        names.insert(0, primary);
    }

    // Publish settings last so failures on a full card can still roll back.
    names.push(SETTINGS);
    ensure_dir(&target)?;
    let mut created = NewFiles::default();
    for name in &names {
        if *name == primary {
            if let Some(store) = &generate {
                created.write_profiles(target.join(primary), store)?;
                continue;
            }
        }
        let mut bytes = read(&source.join(name), MAX_SETTINGS_BYTES)?;
        if *name == SETTINGS {
            isolate_network_settings(&mut bytes)?;
        }
        created.write(target.join(name), &bytes)?;
    }
    created.commit();
    Ok(Migration::Copied {
        files: names,
        hosts,
    })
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
    let home = root.join(source.directory());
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
