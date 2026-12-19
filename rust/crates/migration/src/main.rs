use artemis_migration::{import_identity, migrate, Migration, Source};
use std::{env, io, process::ExitCode};

fn run() -> io::Result<()> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [command, parent] if command == "migrate" => match migrate(parent)? {
            Migration::AlreadyConfigured => println!("Artemis settings already exist. No files changed."),
            Migration::NoLegacySettings => println!("No legacy settings found. No files changed."),
            Migration::Copied { files, hosts } => println!(
                "Copied {} configuration files with {hosts} saved hosts. Pair unpinned hosts before connecting.",
                files.len()
            ),
        },
        [command, parent, origin, host] if command == "import-identity" => {
            let source = match origin.to_str() {
                Some("artemis") => Source::Artemis,
                Some("moonlight") => Source::Moonlight,
                _ => return Err(io::ErrorKind::InvalidInput.into()),
            };
            let host = host.to_str().ok_or(io::ErrorKind::InvalidInput)?;
            let dir = import_identity(parent, source, host)?;
            let id = dir.file_name().and_then(|s| s.to_str()).ok_or(io::ErrorKind::InvalidData)?;
            println!("Imported client identity into Artemis-Switch/key/{id}. Pair this host before use.");
        }
        _ => return Err(io::Error::new(io::ErrorKind::InvalidInput,
            "usage: artemis-migration migrate PARENT | import-identity PARENT artemis|moonlight HOST")),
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
