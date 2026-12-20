use artemis_migration::{import_identity, migrate_from, Migration, Source};
use std::{env, io, process::ExitCode};

fn source(name: &std::ffi::OsStr) -> io::Result<Source> {
    match name.to_str() {
        Some("artemis" | "Artemis-Switch") => Ok(Source::Artemis),
        Some("arianx" | "AriaNX") => Ok(Source::AriaNx),
        Some("artemis-nx" | "Artemis-NX") => Ok(Source::ArtemisNx),
        Some("moonlight" | "Moonlight-Switch") => Ok(Source::Moonlight),
        _ => Err(io::ErrorKind::InvalidInput.into()),
    }
}

fn run() -> io::Result<()> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [command, parent, rest @ ..] if command == "migrate" && rest.len() <= 1 => {
            let from = rest.first().map(|s| source(s)).transpose()?.unwrap_or(Source::Moonlight);
            match migrate_from(parent, from)? {
                Migration::AlreadyConfigured => println!("AriaNX-Rust settings already exist. No files changed."),
                Migration::NoLegacySettings => println!("No settings found in {}. No files changed.", from.directory()),
                Migration::Copied { files, hosts } => println!(
                    "Copied {} configuration files from {} to AriaNX-Rust with {hosts} saved hosts. Pair before connecting.",
                    files.len(), from.directory()
                ),
            }
        }
        [command, parent, origin, host] if command == "import-identity" => {
            let host = host.to_str().ok_or(io::ErrorKind::InvalidInput)?;
            let dir = import_identity(parent, source(origin)?, host)?;
            let id = dir.file_name().and_then(|s| s.to_str()).ok_or(io::ErrorKind::InvalidData)?;
            println!("Imported client identity into AriaNX-Rust/key/{id}. Pair this host before use.");
        }
        _ => return Err(io::Error::new(io::ErrorKind::InvalidInput,
            "usage: artemis-migration migrate PARENT [SOURCE] | import-identity PARENT SOURCE HOST\nSOURCE: Artemis-Switch, AriaNX, Artemis-NX or Moonlight-Switch (default for migrate)")),
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Migration failed ({error}).");
            ExitCode::FAILURE
        }
    }
}
