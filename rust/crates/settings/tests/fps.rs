use artemis_settings::{Settings, MAX_SETTINGS_BYTES};
use serde_json::{json, Value};
use std::{fs, io, path::PathBuf};

fn home(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("aria-fps-{name}-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    path
}

#[test]
fn unpositioned_badge_inherits_the_debug_corner() {
    let mut s = Settings::default();
    for (corner, anchor) in [(0, 0), (1, 2), (2, 6), (3, 8), (4, 0), (-1, 0)] {
        s.global.debug_stats_corner = corner;
        for invalid in [None, Some(9), Some(255)] {
            s.fps_position = invalid;
            assert_eq!(s.resolved_fps_position(), anchor);
        }
        for position in 0..9 {
            s.fps_position = Some(position);
            assert_eq!(s.resolved_fps_position(), position);
        }
    }
}

#[test]
fn menu_commits_only_edited_fps_fields_alongside_other_settings() {
    let dir = home("merge");
    let display = dir.join("artemis_display.json");
    let base = Settings::load(&dir).unwrap();
    base.save_with_fps(&dir, &base).unwrap();
    assert!(!display.exists());
    fs::write(
        &display,
        r#"{"schema_version":1,"rotation":90,"zoom":1.4,"extra":{"keep":2}}"#,
    )
    .unwrap();
    let mut overlay = base.clone();
    overlay.save_fps_position(&dir, 7).unwrap();
    let mut draft = base.clone();
    draft.show_fps = true;
    draft.global.debug_stats_corner = 2;
    draft.save_with_fps(&dir, &base).unwrap();
    let saved = Settings::load(&dir).unwrap();
    assert!(saved.show_fps);
    assert_eq!(saved.fps_position, Some(7));
    assert_eq!(saved.global.debug_stats_corner, 2);
    assert_eq!(saved.display_rotation, 90);

    overlay.save_fps_visibility(&dir, false).unwrap();
    overlay.save_display_rotation(&dir, 270).unwrap();
    let external = fs::read(&display).unwrap();
    saved.save(&dir).unwrap();
    saved.save_with_fps(&dir, &saved).unwrap();
    assert_eq!(fs::read(&display).unwrap(), external);
    let mut reset = saved.clone();
    reset.fps_position = None;
    reset.save_with_fps(&dir, &saved).unwrap();
    let doc: Value = serde_json::from_slice(&fs::read(&display).unwrap()).unwrap();
    assert!(doc.get("fps_position").is_none());
    assert_eq!(doc["show_fps"], false);
    assert_eq!(doc["rotation"], 270);
    assert_eq!(doc["zoom"], 1.4);
    assert_eq!(doc["extra"]["keep"], 2);
    assert_eq!(Settings::load(&dir).unwrap().resolved_fps_position(), 6);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn malformed_display_allows_unrelated_saves_but_never_gets_overwritten() {
    let dir = home("broken");
    let display = dir.join("artemis_display.json");
    for bad in [&b"{"[..], b"\xff", br#"{"schema_version":2}"#] {
        fs::write(&display, bad).unwrap();
        let saved = Settings::load(&dir).unwrap();
        let mut next = saved.clone();
        next.global.write_log = !saved.global.write_log;
        next.save_with_fps(&dir, &saved).unwrap();
        let changed = Settings::load(&dir).unwrap();
        assert_eq!(changed.global.write_log, next.global.write_log);
        next.show_fps = true;
        next.global.write_log = saved.global.write_log;
        assert!(next.save_with_fps(&dir, &changed).is_err());
        assert_eq!(
            Settings::load(&dir).unwrap().global.write_log,
            changed.global.write_log
        );
        assert_eq!(fs::read(&display).unwrap(), bad);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn final_settings_write_failure_rolls_back_the_display_and_stream_files() {
    let dir = home("rollback");
    let display = dir.join("artemis_display.json");
    let mut draft = Settings::default();
    draft.show_fps = true;
    draft.fps_position = Some(9);
    let err = draft.save_with_fps(&dir, &Settings::default()).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(!display.exists());
    draft.fps_position = Some(4);
    draft.save_with_fps(&dir, &Settings::default()).unwrap();
    let before = fs::read(&display).unwrap();
    let mut next = draft.clone();
    next.show_fps = false;
    next.fps_position = Some(8);
    next.stream.forward_motion = !draft.stream.forward_motion;
    next.hosts.push(json!("x".repeat(MAX_SETTINGS_BYTES)));
    assert!(next.save_with_fps(&dir, &draft).is_err());
    let after = Settings::load(&dir).unwrap();
    assert!(after.show_fps);
    assert_eq!(after.fps_position, Some(4));
    assert_eq!(after.stream.forward_motion, draft.stream.forward_motion);
    assert_eq!(fs::read(&display).unwrap(), before);
    fs::remove_dir_all(dir).unwrap();
}
