#[cfg(not(target_os = "horizon"))]
fn run() -> artemis_client::control::Result<()> {
    use artemis_client::{control::Endpoint, credentials, desktop::Desktop, pair};
    use std::path::Path;
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [command, address] if command == "probe" => {
            let endpoint = Endpoint::direct(address.parse()?);
            let info = endpoint.probe(&Desktop::plain())?;
            println!(
                "{}  {}  GameStream {}  HTTPS {}",
                info.hostname.escape_default(),
                info.kind.product(),
                info.app_version.escape_default(),
                info.https_port
            );
        }
        [command, local, mask] if command == "discover" => {
            use artemis_discovery::{mdns, resolve_hosts};
            let candidates = mdns::discover(
                local.parse()?,
                mask.parse()?,
                std::time::Duration::from_secs(2),
            )?;
            let hosts = resolve_hosts(candidates, |candidate| {
                let endpoint = Endpoint::direct(candidate.target_address.parse().ok()?);
                let info = endpoint.probe(&Desktop::plain()).ok()?;
                Some((info.hostname, info.mac))
            });
            for host in hosts {
                println!(
                    "{}  {}",
                    host.hostname.escape_default(),
                    host.endpoints[0].target_address
                );
            }
        }
        [command, address, mac] if command == "wake" => {
            use artemis_discovery::wol::{wake_up_host, Broadcast, WakeOnLanOverride};
            let host: artemis_client::address::Address = address.parse()?;
            let sent = wake_up_host(
                mac,
                &[host.to_string()],
                &WakeOnLanOverride::default(),
                Broadcast::Limited,
            )?;
            println!("Sent {sent} wake packets.");
        }
        [command, address, dir] if command == "pair" => {
            let endpoint = Endpoint::direct(address.parse()?);
            let dir = Path::new(dir);
            let identity = credentials::load_or_create(dir)?;
            let pin = pair::generate_pin()?;
            println!("Enter {pin} in the host pairing screen.");
            let peer = endpoint.pair(
                &Desktop::plain(),
                &identity,
                &pin,
                pair::Cancellation::default(),
                |der| Desktop::paired(identity.cert_pem(), identity.key_pem(), der),
            )?;
            credentials::save_pin(dir,&peer).map_err(|e|
                format!("Host paired, but saving the server certificate failed ({e}). Keep client.pem and key.pem, fix the storage error and retry pairing."))?;
            println!("Pairing complete.");
        }
        [command, address, dir] if command == "apps" => {
            let endpoint = Endpoint::direct(address.parse()?);
            let dir = Path::new(dir);
            let identity = credentials::load(dir)?;
            let backend = Desktop::paired(
                identity.cert_pem(),
                identity.key_pem(),
                &credentials::load_pin(dir)?,
            )?;
            let host = endpoint.connect(backend)?;
            for app in host.apps()? {
                println!("{}  {}", app.id, app.name.escape_default());
            }
        }
        [command, dir] if command == "hosts" => {
            let settings = artemis_settings::Settings::load(dir)?;
            let library = artemis_library::HostLibrary::from_settings(&settings)?;
            for host in library.list() {
                println!(
                    "{}  {}",
                    host.hostname.escape_default(),
                    host.preferred_address().escape_default()
                );
            }
        }
        [command, dir] if command == "profiles" => {
            let store = artemis_settings::ProfileStore::load(dir)?;
            for profile in store.list() {
                let (width, height) = profile.dimensions(1280, 720);
                println!(
                    "{}  {width}x{height}  {} fps  {} kbps",
                    profile.name.escape_default(),
                    profile.fps,
                    profile.bitrate_kbps
                );
            }
        }
        _ => {
            return Err(concat!(
                "Usage: artemis-client probe HOST[:PORT] | discover LOCAL_IPV4 NETMASK | ",
                "wake HOST MAC | pair HOST KEY_DIR | apps HOST KEY_DIR | hosts DIRECTORY | ",
                "profiles DIRECTORY"
            )
            .into())
        }
    }
    Ok(())
}

fn main() {
    #[cfg(not(target_os = "horizon"))]
    if let Err(error) = run() {
        eprintln!("Artemis: {}", error.to_string().escape_default());
        std::process::exit(1);
    }
}
