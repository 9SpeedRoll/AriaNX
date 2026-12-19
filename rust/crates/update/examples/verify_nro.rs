//! Read-only structural check. Run with cargo run --example verify_nro -- path/to/app.nro.
use std::{env, fs::File, io};

fn main() -> io::Result<()> {
    let path = env::args_os()
        .nth(1)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Expected a local NRO path"))?;
    let mut file = File::open(path)?;
    artemis_update::verify_nro(&mut file)?;
    println!("Verified NRO structure ({} bytes)", file.metadata()?.len());
    Ok(())
}
