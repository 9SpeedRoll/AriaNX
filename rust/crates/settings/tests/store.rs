use artemis_settings::*;
use serde_json::json;
use std::fs;

#[test]
fn seeds_once_and_hidden_selections_remain_visible() {
    let mut s = ProfileStore::default();
    assert_eq!(s.add_missing_defaults(), 20);
    let mut p = s.active().unwrap().clone();
    assert_eq!(p.name, "720p 60 10M");
    assert!(s.list().iter().all(|p| matches!(p.fps, 30 | 60)
        && p.fsr_preset == 0
        && p.aspect_ratio == AspectRatio::Wide));
    assert_eq!(
        s.list()
            .iter()
            .filter(|p| p.low_latency_pacing && p.frames_queue_size == 2)
            .count(),
        1
    );
    for profile in s.list() {
        let expected = match profile.name.as_str() {
            "720p 60 Low Latency" => PacingPreset::LowLatency,
            // Smoothness matters more than delay on a cellular link.
            "Mobile data" => PacingPreset::Smooth,
            _ => PacingPreset::Balanced,
        };
        assert_eq!(profile.pacing_preset(), expected, "{}", profile.name);
    }
    p.hidden = true;
    assert!(s.update(p.clone()));
    assert_eq!(s.add_missing_defaults(), 0);
    s.select_for_host("device", &p.id);
    assert_eq!(s.picker("device").count(), 20);
    assert_eq!(s.picker("other").count(), 19);
    let duplicate = s.duplicate(&p.id, "").unwrap();
    assert_ne!(duplicate, p.id);
    assert_eq!(s.get(&duplicate).unwrap().name, "720p 60 10M copy");
    assert!(s.remove(&p.id));
    assert!(s.selected_for_host("device").is_none());
    assert_eq!(s.add_missing_defaults(), 1);
}

#[test]
fn imports_are_transactional_and_preserve_existing_ids() {
    let mut s = ProfileStore::default();
    let doc = json!({"profiles":[{"id":"x","name":"source"}],"active_profile_id":"x","host_profile":{"pc":"x","lost":"missing"}});
    assert_eq!(s.import(doc.clone(), false).unwrap(), 1);
    assert_eq!(s.import(doc.clone(), false).unwrap(), 0);
    assert_eq!(s.import(doc, true).unwrap(), 1);
    assert_eq!(s.list()[1].name, "source (import)");
    assert_eq!(s.selected_for_host("pc").unwrap().id, "x");
    assert!(s.selected_for_host("lost").is_none());
    let before = s.clone();
    assert!(s
        .import(json!({"profiles":[{"id":"y"},{"fps":"oops"}]}), true)
        .is_err());
    assert_eq!(s, before);
}

#[test]
fn legacy_document_migrates_and_empty_library_is_durable() {
    let dir = std::env::temp_dir().join(format!("artemis-profiles-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("artemis_profiles.json"),
        r#"{"profiles":[{"name":"Old","hidden":true}]}"#,
    )
    .unwrap();
    let mut s = ProfileStore::load(&dir).unwrap();
    let id = s.active().unwrap().id.clone();
    assert!(!id.is_empty());
    assert!(s.active().unwrap().hidden);
    assert_eq!(ProfileStore::load(&dir).unwrap(), s);
    s.remove(&id);
    s.save(&dir).unwrap();
    assert!(ProfileStore::load(&dir).unwrap().list().is_empty());
    let path = dir.join("profile.json");
    fs::write(&path, "broken").unwrap();
    assert!(ProfileStore::load(&dir).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "broken");
    fs::remove_file(path).unwrap();
    fs::remove_file(dir.join("artemis_profiles.json")).unwrap();
    fs::remove_dir(dir).unwrap();
}
#[test]
fn stable_binding_prefers_the_original_mac() {
    let stored = "12:34:56:78:9A:BC";
    let reported = "12-34-56-78-9a-bc";
    assert_eq!(stable_host_profile_key(stored, reported, "pc"), stored);
    assert_eq!(
        stable_host_profile_key("00:00:00:00:00:00", reported, "pc"),
        reported
    );
    assert_eq!(stable_host_profile_key("", "00:00:00:00:00:0G", "pc"), "pc");
}

#[test]
fn oversized_documents_do_not_mutate_the_library() {
    let dir = std::env::temp_dir().join(format!("artemis-overflow-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("profile.json");
    let mut store = ProfileStore::default();
    store.add_missing_defaults();
    let original = store.clone();
    let mut bytes = br#"{"profiles":[{"name":"import"}]}"#.to_vec();
    bytes.resize(MAX_SETTINGS_BYTES + 1, b' ');
    fs::write(&path, &bytes).unwrap();
    assert_eq!(
        store.import_json(&path, true).unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
    assert_eq!(store, original);
    assert_eq!(
        ProfileStore::load(&dir).unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert!(store
        .import(json!({"profiles":vec![json!({});1025]}), true)
        .is_err());
    assert_eq!(store, original);
    fs::remove_file(path).unwrap();
    fs::remove_dir(dir).unwrap();
}
