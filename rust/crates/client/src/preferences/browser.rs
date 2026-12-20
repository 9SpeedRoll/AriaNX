//! Shared Switch picker rules, independent of the keyboard and graphics backend.
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub(super) fn switch_start(home: &Path) -> PathBuf {
    match home.to_str() {
        Some("") => PathBuf::from("sdmc:/"),
        Some(path) if path.starts_with('/') => PathBuf::from(format!("sdmc:{path}")),
        _ => home.to_owned(),
    }
}

pub(super) fn parent(dir: &Path, root: &Path) -> PathBuf {
    // Path::parent strips the slash from "sdmc:/". Always keep the actual
    // mount path, including when ".." just refreshes the SD root.
    match dir.parent() {
        Some(p) if p != root && p.starts_with(root) => p.to_owned(),
        _ => root.to_owned(),
    }
}

pub(super) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.ends_with([' ', '.'])
        && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}

fn matches(name: &str, extensions: &[&str]) -> bool {
    extensions.is_empty()
        || extensions.iter().any(|ext| {
            name.get(name.len().saturating_sub(ext.len())..)
                .is_some_and(|suffix| suffix.eq_ignore_ascii_case(ext))
        })
}

pub(super) fn export_name(text: &str, suggested: &str) -> String {
    let name = if text.is_empty() { suggested } else { text };
    if matches(name, &[".json"]) {
        name.into()
    } else {
        format!("{name}.json")
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Entry {
    Parent,
    Export,
    Folder(String),
    File(String),
}

pub(super) fn list(
    dir: &Path,
    export: bool,
    extensions: &[&str],
    reserved: impl Fn(&Path) -> bool,
    limit: usize,
) -> io::Result<Vec<Entry>> {
    let mut entries = vec![Entry::Parent];
    if export {
        entries.push(Entry::Export)
    }
    let actions = entries.len();
    for item in fs::read_dir(dir)? {
        let item = item?;
        let Ok(name) = item.file_name().into_string() else {
            continue;
        };
        if !valid_name(&name) {
            continue;
        }
        let ty = item.file_type()?;
        let entry = if ty.is_dir() {
            Entry::Folder(name)
        } else if !export
            && ty.is_file()
            && matches(&name, extensions)
            && !reserved(Path::new(&name))
        {
            Entry::File(name)
        } else {
            continue;
        };
        // Bound allocated rows without making a single profile unreachable
        // among thousands of non-matching files (e.g. a screenshot folder).
        if entries.len() - actions >= limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Folder contains too many matching entries",
            ));
        }
        entries.push(entry);
    }
    entries.sort_unstable();
    Ok(entries)
}
