#[cfg(not(target_os = "horizon"))]
fn run() -> artemis_client::control::Result<()> {
    use artemis_client::{control::Endpoint, desktop::Desktop};
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [command,address] if command=="probe" => {
            let endpoint=Endpoint::direct(address.parse()?);
            let info=endpoint.probe(&Desktop::plain())?;
            println!("{}  {}  GameStream {}  HTTPS {}",info.hostname.escape_default(),info.kind.product(),info.app_version.escape_default(),info.https_port);
        }
        [command,address,cert,key,peer] if command=="apps" => {
            let endpoint=Endpoint::direct(address.parse()?);
            let backend=Desktop::paired(&std::fs::read(cert)?,&std::fs::read(key)?,&std::fs::read(peer)?)?;
            let host=endpoint.connect(backend)?;
            for app in host.apps()? { println!("{}  {}",app.id,app.name.escape_default()); }
        }
        [command,dir] if command=="profiles" => {
            let store=artemis_settings::ProfileStore::load(dir)?;
            for profile in store.list() {
                let (width,height)=profile.dimensions(1280,720);
                println!("{}  {width}x{height}  {} fps  {} kbps",profile.name.escape_default(),profile.fps,profile.bitrate_kbps);
            }
        }
        _ => return Err("Usage: artemis-client probe HOST[:PORT] | apps HOST[:PORT] CLIENT.pem KEY.pem SERVER.der | profiles DIRECTORY".into()),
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
