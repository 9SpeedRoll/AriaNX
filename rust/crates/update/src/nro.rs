//! File layout from libnx switch/nro.h and switch-tools src/elf2nro.c.
//! AriaNX loads three page-aligned segments. An asset section is optional.
use std::io::{self, Read, Seek, SeekFrom};

const PAGE: u64 = 0x1000;
pub(crate) const MIN_NRO: u64 = 3 * PAGE;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid NRO layout")
}

/// Validate a local file's structure independently of the release digest.
/// Publisher authentication remains the responsibility of the transport.
pub fn verify_nro(file: &mut (impl Read + Seek)) -> io::Result<()> {
    let total = file.seek(SeekFrom::End(0))?;
    if total < MIN_NRO {
        return Err(invalid());
    }
    file.rewind()?;
    let mut header = [0; 0x80];
    file.read_exact(&mut header)?;
    let word = |i| u64::from(u32::from_le_bytes(header[i..i + 4].try_into().unwrap()));
    let size = word(0x18);
    if &header[0x10..0x14] != b"NRO0" || word(0x14) != 0 || size > total {
        return Err(invalid());
    }
    let mut end = 0;
    for i in [0x20, 0x28, 0x30] {
        let offset = word(i);
        let length = word(i + 4);
        if offset != end || length == 0 || length % PAGE != 0 {
            return Err(invalid());
        }
        end = offset + length;
    }
    if end != size {
        return Err(invalid());
    }
    if total == size {
        return Ok(());
    }
    file.seek(SeekFrom::Start(size))?;
    let mut assets = [0; 0x38];
    file.read_exact(&mut assets)?;
    if &assets[..8] != b"ASET\0\0\0\0" {
        return Err(invalid());
    }
    let wide = |i| u64::from_le_bytes(assets[i..i + 8].try_into().unwrap());
    let mut previous_end = assets.len() as u64;
    for i in [8, 24, 40] {
        let offset = wide(i);
        let length = wide(i + 8);
        if length == 0 && offset == 0 {
            continue;
        }
        let end = offset.checked_add(length).ok_or_else(invalid)?;
        if offset < previous_end || end > total - size {
            return Err(invalid());
        }
        previous_end = end;
    }
    Ok(())
}
