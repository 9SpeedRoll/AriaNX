use artemis_client::hosts::Library;
use artemis_host::App;
use artemis_library::Host;
use std::fs;

#[test]
fn per_host_edits_persist_without_mutating_global_preferences() {
    let home = std::env::temp_dir().join(format!("artemis-library-{}", std::process::id()));
    fs::create_dir(&home).unwrap();
    let mut library = Library::open(&home).unwrap();
    let index = library
        .remember(Host {
            hostname: "Studio".into(),
            address: "pc.local".into(),
            ..Default::default()
        })
        .unwrap();
    let id = library.profiles.list()[2].id.clone();
    let previous = library.settings.stream.clone();
    library.select_profile(index, Some(&id)).unwrap();
    assert!(library.select_profile(index, Some("missing")).is_err());
    assert!(!library.target(index).unwrap().has_pin().unwrap());
    let app = App {
        id: 17,
        name: "Desktop".into(),
        uuid: String::new(),
        server_order: 0,
    };
    library.favorite(index, &app, true).unwrap();
    let mut loaded = Library::open(&home).unwrap();
    let host = &loaded.hosts.list()[index];
    assert!(host.is_favorite(app.id));
    let selected = loaded
        .settings
        .effective_profile(&loaded.profiles, host.profile_key(""));
    assert_eq!(selected.id, id);
    assert_eq!(loaded.settings.stream, previous);
    loaded.select_profile(index, None).unwrap();
    assert!(loaded.profiles.selected_for_host("pc.local").is_none());
    for file in fs::read_dir(&home).unwrap() {
        fs::remove_file(file.unwrap().path()).unwrap();
    }
    fs::remove_dir(home).unwrap();
}
