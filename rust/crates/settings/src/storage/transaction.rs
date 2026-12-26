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
pub(crate) const DISPLAY: &str = "artemis_display.json";
// The first seven slots are the original journal format. An omitted final
// slot leaves the display untouched. An explicit null removes a new file.
const FILES: [&str; 8] = [
    "artemis_advanced_stream.json",
    "artemis_motion.json",
    "artemis_video_scale.json",
    "artemis_zoom_pan.json",
    "artemis_input.json",
    "artemis_stream.json",
    "settings.json",
    DISPLAY,
];
const BASE_FILES: usize = FILES.len() - 1;
type Snapshot = [Option<String>; FILES.len()];

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Undo {
    Ordinary([Option<String>; BASE_FILES]),
    WithDisplay(Snapshot),
}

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
fn restore(dir: &Path, old: &[Option<String>]) -> io::Result<()> {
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
        let old: Undo = serde_json::from_reader(io::BufReader::new(
            file.take((FILES.len() * MAX_SETTINGS_BYTES * 2 + 128) as u64),
        ))?;
        match old {
            Undo::Ordinary(files) => restore(dir, &files)?,
            Undo::WithDisplay(files) => restore(dir, &files)?,
        }
    }
    Ok(guard)
}
pub(crate) fn commit(
    dir: &Path,
    edit_display: bool,
    write: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let _guard = begin(dir)?;
    let mut old: Snapshot = Default::default();
    let count = if edit_display {
        FILES.len()
    } else {
        BASE_FILES
    };
    let old = &mut old[..count];
    for (name, value) in FILES.iter().zip(old.iter_mut()) {
        *value = read(&dir.join(name))?;
    }
    let journal = dir.join(JOURNAL);
    replace_file(&journal, &serde_json::to_vec(old)?)?;
    if let Err(error) = write().and_then(|()| fs::remove_file(journal)) {
        restore(dir, old)?;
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
    assert!(commit(&dir, false, || {
        fs::write(&first, "{ }")?;
        fs::write(&second, "{}")?;
        Err(io::ErrorKind::WriteZero.into())
    })
    .is_err());
    assert_eq!(fs::read_to_string(&first).unwrap(), "{}");
    assert!(!second.exists());
    // A journal from before FPS was editable must leave the display alone.
    let mut old: [Option<String>; 7] = Default::default();
    old[0] = Some("{}".into());
    fs::write(dir.join(JOURNAL), serde_json::to_vec(&old).unwrap()).unwrap();
    fs::write(dir.join(DISPLAY), "untouched").unwrap();
    fs::write(&first, "{ }").unwrap();
    drop(begin(&dir).unwrap());
    assert_eq!(fs::read_to_string(&first).unwrap(), "{}");
    assert_eq!(fs::read_to_string(dir.join(DISPLAY)).unwrap(), "untouched");
    fs::remove_file(dir.join(DISPLAY)).unwrap();
    fs::remove_file(first).unwrap();
    fs::remove_dir(dir).unwrap();
}

#[test]
fn display_rollback_precedes_the_next_overlay_edit() {
    let dir = std::env::temp_dir().join(super::id());
    fs::create_dir(&dir).unwrap();
    let display = dir.join(DISPLAY);
    let mut old: Snapshot = Default::default();
    let journal = dir.join(JOURNAL);
    fs::write(&journal, serde_json::to_vec(&old).unwrap()).unwrap();
    fs::write(&display, "{}").unwrap();
    drop(begin(&dir).unwrap());
    assert!(!display.exists());

    old[BASE_FILES] = Some(r#"{"schema_version":1,"rotation":270,"show_fps":true}"#.into());
    fs::write(&journal, serde_json::to_vec(&old).unwrap()).unwrap();
    fs::write(&display, r#"{"schema_version":1,"rotation":0}"#).unwrap();
    crate::Settings::default()
        .save_fps_position(&dir, 5)
        .unwrap();
    let restored = crate::Settings::load(&dir).unwrap();
    assert_eq!(restored.display_rotation, 270);
    assert!(restored.show_fps);
    assert_eq!(restored.fps_position, Some(5));
    assert!(!journal.exists());
    fs::remove_file(display).unwrap();
    fs::remove_dir(dir).unwrap();
}
