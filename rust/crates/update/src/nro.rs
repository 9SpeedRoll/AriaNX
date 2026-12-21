//! File layout from libnx switch/nro.h and switch-tools src/elf2nro.c.
//! Three page-aligned segments are required. Only the updater requires Rust assets.
use std::io::{self, Read, Seek, SeekFrom};

pub const APP_AUTHOR: &str = "9SpeedRoll";

/// Older installations and standalone shortcuts predate the author change.
pub fn nro_author(field: &[u8]) -> Option<&'static str> {
    [APP_AUTHOR, "9SpeedRoll"]
        .into_iter()
        .find(|author| field.starts_with(author.as_bytes()) && field.get(author.len()) == Some(&0))
}

const PAGE: u64 = 0x1000;
const MIN_PROGRAM: u64 = 3 * PAGE;
const NACP_SIZE: u64 = 0x4000;
pub(crate) const MIN_NRO: u64 = MIN_PROGRAM + 0x38 + NACP_SIZE;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid NRO layout")
}

/// Validate a local file's structure independently of the release digest.
/// Publisher authentication remains the responsibility of the transport.
pub fn verify_nro(file: &mut (impl Read + Seek)) -> io::Result<()> {
    layout(file).map(|_| ())
}

/// Check the packaged Rust client identity, including on recovery. A shortcut
/// may carry the same title, so also check for trailing records. Publisher
/// authentication remains the responsibility of the transport.
pub fn verify_rust_nro(file: &mut (impl Read + Seek)) -> io::Result<()> {
    let mismatch = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Expected an AriaNX-Rust client NRO",
        )
    };
    let offset = layout(file)?.ok_or_else(mismatch)?;
    file.seek(SeekFrom::Start(offset))?;
    // nacptool writes at least twelve language records. Newer versions
    // can populate the remaining four with the same name and author.
    let mut author = None;
    let mut slot = [0; 0x300];
    for i in 0..16 {
        file.read_exact(&mut slot)?;
        if i >= 12 && slot.iter().all(|&b| b == 0) {
            continue;
        }
        let publisher = nro_author(&slot[0x200..]).ok_or_else(mismatch)?;
        if !slot[..0x200].starts_with(b"AriaNX-Rust\0")
            || *author.get_or_insert(publisher) != publisher
        {
            return Err(mismatch());
        }
    }
    Ok(())
}

// Return an NACP offset only for the primary client's asset layout. The
// generic verifier also accepts the probe, RomFS and shortcut trailers.
fn layout(file: &mut (impl Read + Seek)) -> io::Result<Option<u64>> {
    let total = file.seek(SeekFrom::End(0))?;
    if total < MIN_PROGRAM {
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
        return Ok(None);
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
    // The Rust client embeds resources. A RomFS or extra bytes after the
    // metadata (such as an hbmenu shortcut launch record) are not a client.
    if wide(32) != NACP_SIZE || wide(40) != 0 || wide(48) != 0 || previous_end != total - size {
        return Ok(None);
    }
    Ok(Some(size + wide(24)))
}
