use super::{open_saved, replace_file, MAX_SETTINGS_BYTES};
use std::{
    fs,
    io::{self, Read},
    path::Path,
    sync::{Mutex, MutexGuard},
};

// Publish an undo record before the first replacement. Removing it commits
// the group. Replay is idempotent even after an interrupted rollback.
static GROUP: Mutex<()> = Mutex::new(());
const JOURNAL: &str = ".settings-undo-v1";
const FILES: [&str; 7] = [
    "artemis_advanced_stream.json",
    "artemis_motion.json",
    "artemis_video_scale.json",
    "artemis_zoom_pan.json",
    "artemis_input.json",
    "artemis_stream.json",
    "settings.json",
];
type Snapshot = [Option<String>; FILES.len()];

fn read(path: &Path) -> io::Result<Option<String>> {
    let Some(file) = open_saved(path)? else {
        return Ok(None);
    };
    let mut text = String::new();
    file.take(MAX_SETTINGS_BYTES as u64 + 1)
        .read_to_string(&mut text)?;
    if text.len() > MAX_SETTINGS_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(text))
}
fn restore(dir: &Path, old: &Snapshot) -> io::Result<()> {
    for (name, previous) in FILES.iter().zip(old) {
        let path = dir.join(name);
        if read(&path)? == *previous {
            continue;
        }
        match previous {
            Some(text) => replace_file(&path, text.as_bytes())?,
            None => fs::remove_file(path)?,
        }
    }
    fs::remove_file(dir.join(JOURNAL))
}
pub(crate) fn begin(dir: &Path) -> io::Result<MutexGuard<'static, ()>> {
    let guard = GROUP
        .lock()
        .map_err(|_| io::Error::other("settings transaction interrupted"))?;
    if let Some(file) = open_saved(&dir.join(JOURNAL))? {
        let old: Snapshot = serde_json::from_reader(io::BufReader::new(
            file.take((FILES.len() * MAX_SETTINGS_BYTES * 2 + 128) as u64),
        ))?;
        restore(dir, &old)?;
    }
    Ok(guard)
}
pub(crate) fn commit(dir: &Path, write: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    let _guard = begin(dir)?;
    let mut old: Snapshot = Default::default();
    for (name, value) in FILES.iter().zip(&mut old) {
        *value = read(&dir.join(name))?;
    }
    let journal = dir.join(JOURNAL);
    replace_file(&journal, &serde_json::to_vec(&old)?)?;
    if let Err(error) = write().and_then(|()| fs::remove_file(journal)) {
        restore(dir, &old)?;
        return Err(error);
    }
    Ok(())
}
#[test]
fn interrupted_group_restores_prior_and_absent_documents() {
    let dir = std::env::temp_dir().join(super::id());
    fs::create_dir(&dir).unwrap();
    let first = dir.join(FILES[0]);
    let second = dir.join(FILES[1]);
    fs::write(&first, "{}").unwrap();
    assert!(commit(&dir, || {
        fs::write(&first, "{ }")?;
        fs::write(&second, "{}")?;
        Err(io::ErrorKind::WriteZero.into())
    })
    .is_err());
    assert_eq!(fs::read_to_string(&first).unwrap(), "{}");
    assert!(!second.exists());
    let mut old: Snapshot = Default::default();
    old[0] = Some("{}".into());
    fs::write(dir.join(JOURNAL), serde_json::to_vec(&old).unwrap()).unwrap();
    fs::write(&first, "{ }").unwrap();
    drop(begin(&dir).unwrap());
    assert_eq!(fs::read_to_string(&first).unwrap(), "{}");
    fs::remove_file(first).unwrap();
    fs::remove_dir(dir).unwrap();
}
