use super::{Art, Key, HEIGHT, WIDTH};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};

// Sixteen buckets keep SD directory scans short. Never prune legacy artwork.
const CAPACITY: usize = 8;
const MAX_FILE: usize = 512 * 1024;

pub(super) fn path(root: &Path, id: &Key) -> PathBuf {
    use std::fmt::Write;
    let mut name = String::with_capacity(68);
    for byte in id {
        write!(name, "{byte:02x}").unwrap()
    }
    name.push_str(".png");
    root.join(&name[..1]).join(name)
}

fn thumbnail(file: &Path) -> Option<Art> {
    let mut bytes = Vec::new();
    File::open(file)
        .ok()?
        .take(MAX_FILE as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_FILE {
        return None;
    }
    let art = Art::decode_png(&bytes, WIDTH as u32, HEIGHT as u32, (WIDTH * HEIGHT) as u32)?;
    (art.w == WIDTH && art.h == HEIGHT).then_some(art)
}

pub(super) fn read(root: &Path, id: &Key) -> Option<Art> {
    let target = path(root, id);
    thumbnail(&target).or_else(|| thumbnail(&target.with_extension("bak")))
}

fn make_room(dir: &Path, target: &Path) -> io::Result<()> {
    let mut entries = Vec::new();
    let backup = target.with_extension("bak");
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let file = entry.path();
        if file == target || file == backup {
            continue;
        }
        if !matches!(
            file.extension().and_then(|s| s.to_str()),
            Some("png" | "bak")
        ) || !file
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            continue;
        }
        let meta = entry.metadata()?;
        if !meta.is_file() {
            continue;
        }
        // A normal bucket can only have eight covers and an interrupted
        // replacement. Don't build an unbounded index of unrelated SD files.
        if entries.len() > CAPACITY {
            return Err(io::ErrorKind::InvalidData.into());
        }
        entries.push((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), file));
    }
    entries.sort_unstable();
    for (_, file) in entries.into_iter().rev().skip(CAPACITY - 1) {
        fs::remove_file(file)?;
    }
    Ok(())
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(super) fn save(root: &Path, id: &Key, art: &Art) -> io::Result<()> {
    let target = path(root, id);
    let dir = target.parent().unwrap();
    fs::create_dir_all(dir)?;
    let staged = dir.join("pending.part");
    let backup = target.with_extension("bak");
    // libnx rename cannot replace an existing file. Stage fully before
    // moving the previous cover, and allow recovery across interrupted writes.
    remove_if_present(&staged)?;
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, WIDTH as u32, HEIGHT as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().map_err(io::Error::other)?;
        writer
            .write_image_data(&art.pixels)
            .map_err(io::Error::other)?;
        writer.finish().map_err(io::Error::other)?;
    }
    if bytes.len() > MAX_FILE {
        return Err(io::ErrorKind::InvalidData.into());
    }
    {
        let mut output = File::create_new(&staged)?;
        output.write_all(&bytes)?;
        output.sync_all()?;
    }
    make_room(dir, &target)?;
    if target.try_exists()? {
        if !fs::symlink_metadata(&target)?.is_file() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        remove_if_present(&backup)?;
        fs::rename(&target, &backup)?;
    }
    if let Err(e) = fs::rename(staged, &target) {
        let _ = fs::rename(&backup, &target);
        return Err(e);
    }
    remove_if_present(&backup)
}
