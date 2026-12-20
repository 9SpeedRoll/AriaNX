use artemis_settings::{ApolloDisplay, AspectRatio, Profile, ProfileStore, Settings};
use serde_json::json;
use std::{fs, path::PathBuf};

const FILE: &str = "artemis_apollo_hosts.json";
const SCREEN: (i32, i32) = (1280, 720);

struct Temp(PathBuf);
impl Temp {
    fn new(tag: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("artemis-apollo-{tag}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn load(&self, text: &str) -> Settings {
        fs::write(self.0.join(FILE), text).unwrap();
        Settings::load(&self.0).unwrap()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn legacy_targets_preserve_defaults_bounds_and_host_keys() {
    let temp = Temp::new("targets");
    let doc = json!({"schema_version":2,"hosts":{
        "pc":{"target":"handheld","scale_factor":125},
        "00:01:02:03:04:05":{"target":"portrait-docked","refresh_rate":500},
        "00-01-02-03-04-05":{"target":"portrait-handheld","refresh_rate":0},
        "tv":{"target":"docked","scale_factor":33},
        "square":{"target":"custom","width":9000,"height":9000},
        "small":{"target":"custom","width":1,"height":721,"scale_factor":50},
        "default":{"target":"custom","width":"bad","scale_factor":150},
        "unknown":{"target":"bad","scale_factor":75},
        "other":42
    }})
    .to_string();
    let s = temp.load(&doc);
    let store = ProfileStore::default();
    let get = |key, mac| s.effective_profile(&store, key).apollo_display(mac, SCREEN);
    let expected = |mode, scale_factor| ApolloDisplay { mode, scale_factor };
    assert_eq!(get("pc", ""), expected(Some((1280, 720, 60)), 125));
    assert_eq!(
        get("pc", "00:01:02:03:04:05"),
        expected(Some((1080, 1920, 120)), 100)
    );
    assert_eq!(
        get("00-01-02-03-04-05", "00:01:02:03:04:05"),
        expected(Some((720, 1280, 30)), 100)
    );
    assert_eq!(get("tv", ""), expected(Some((1920, 1080, 60)), 100));
    assert_eq!(get("square", "").mode, Some((1440, 1440, 60)));
    assert_eq!(get("small", ""), expected(Some((360, 720, 60)), 50));
    assert_eq!(get("default", ""), expected(Some((1280, 720, 60)), 150));
    assert_eq!(get("unknown", ""), expected(None, 75));
    for key in ["other", "missing", ""] {
        assert_eq!(get(key, ""), expected(None, 100));
    }
    s.save(&temp.0).unwrap();
    assert_eq!(fs::read_to_string(temp.0.join(FILE)).unwrap(), doc);
}

#[test]
fn current_target_uses_named_or_global_precedence_and_stays_out_of_profiles() {
    let temp = Temp::new("current");
    let mut s = temp.load(
        r#"{"schema_version":2,"hosts":{"pc":{"target":"current-profile","refresh_rate":90}}}"#,
    );
    s.stream.custom_resolution_enabled = true;
    s.stream.custom_width = 989;
    s.stream.custom_height = 653;
    let mut store = ProfileStore::default();
    let launch = s.effective_profile(&store, "pc");
    assert_eq!(launch.apollo_display("", SCREEN).mode, Some((988, 652, 90)));
    assert_eq!(s.stream.apollo_display("", SCREEN).mode, None);
    assert_eq!(launch.to_json(), s.snapshot().to_json());
    assert!(launch.to_json().get("apollo").is_none());
    let mut draft = launch;
    draft.resolution_height = 720;
    draft.aspect_ratio = AspectRatio::Standard;
    let id = store.create("Named", Some(&draft));
    assert_eq!(
        store.get(&id).unwrap().apollo_display("", SCREEN).mode,
        None
    );
    store.select_for_host("pc", &id);
    let launch = s.effective_profile(&store, "pc");
    assert_eq!(launch.apollo_display("", SCREEN).mode, Some((960, 720, 90)));
    assert!(store.update(launch));
    assert_eq!(
        store.get(&id).unwrap().apollo_display("", SCREEN).mode,
        None
    );
    store.select_for_host("other", &id);
    assert_eq!(
        s.effective_profile(&store, "other")
            .apollo_display("", SCREEN)
            .mode,
        None
    );
    store.select_for_host("pc", "");
    s.stream.custom_resolution_enabled = false;
    s.stream.resolution_height = -1;
    s.stream.native_resolution_scale = 50;
    assert_eq!(
        s.effective_profile(&store, "pc")
            .apollo_display("", SCREEN)
            .mode,
        Some((1280, 720, 90))
    );
}

#[test]
fn missing_or_malformed_files_and_imports_cannot_request_a_display() {
    let temp = Temp::new("malformed");
    let disabled = |s: Settings| {
        let p = s.effective_profile(&ProfileStore::default(), "pc");
        assert_eq!(
            p.apollo_display("", SCREEN),
            ApolloDisplay {
                mode: None,
                scale_factor: 100
            }
        );
    };
    disabled(Settings::load(&temp.0).unwrap());
    for doc in [
        "{",
        "[]",
        r#"{"schema_version":1,"hosts":{"pc":{"target":"docked"}}}"#,
        r#"{"schema_version":2,"hosts":false}"#,
    ] {
        disabled(temp.load(doc));
    }
    let imported = Profile::from_json(json!({"apollo":{"target":"docked"}})).unwrap();
    assert_eq!(imported.apollo_display("", SCREEN).mode, None);
}
