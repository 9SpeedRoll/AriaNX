use artemis_locale::*;
use std::fs;

#[test]
fn all_bundled_translations_parse_and_have_fallbacks() {
    assert_eq!(APP_LOCALES[0].0, "auto");
    for (code, _) in &APP_LOCALES[1..] {
        let c = Catalog::new(code, "zz").unwrap();
        assert_eq!(c.code(), *code);
        assert_ne!(c.get("about/title"), "about/title");
        assert_ne!(
            c.get("settings/keyboard_layout"),
            "settings/keyboard_layout"
        );
        assert_eq!(c.get("missing/key"), "missing/key");
    }
    let c = Catalog::new("fr", "de").unwrap();
    assert_eq!(c.language_labels()[0], "Système");
    assert_eq!(
        c.get("@i18n/settings/keyboard_layout"),
        "Disposition du clavier"
    );
    assert_eq!(
        c.format("add_host/subnet_title", "pc"),
        "IP de l'hôte sur pc"
    );
    assert_eq!(c.builtin_layout_titles()[0], "Xbox (défaut)");
    let c = Catalog::new("ko", "en-US").unwrap();
    assert_eq!(c.get("settings/keyboard_layout"), "Keyboard layout");
    assert!(c
        .format("forwarder/install_failed", 419u32)
        .ends_with("0x1A3"));
}

#[test]
fn system_selection_and_startup_paths() {
    for pref in ["", "nope", "en", "auto"] {
        assert_eq!(normalize_app_locale(pref), "auto");
    }
    for (input, want) in [
        ("zh-Hant", "zh-Hant"),
        ("zh_TW.UTF-8", "zh-Hant"),
        ("zh-CN", "zh-Hans"),
        ("pt", "pt-BR"),
        ("zz", "en-US"),
        ("fr_CA", "fr"),
    ] {
        assert_eq!(Catalog::new("auto", input).unwrap().code(), want);
    }
    let root = std::env::temp_dir().join(format!("artemis-locale-{}", std::process::id()));
    let paths = settings_path_candidates(&root);
    for path in &paths {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
    }
    fs::write(&paths[1], r#"{"settings":{"app_locale":"ru"}}"#).unwrap();
    fs::write(&paths[0], "invalid").unwrap();
    assert_eq!(peek_app_locale(&paths), "ru");
    fs::write(&paths[0], r#"{"settings":{"app_locale":"fr"}}"#).unwrap();
    assert_eq!(peek_app_locale(&paths), "fr");
    fs::write(&paths[0], "{}").unwrap();
    assert_eq!(peek_app_locale(&paths), "auto");
    for path in &paths {
        fs::remove_file(path).unwrap();
        fs::remove_dir(path.parent().unwrap()).unwrap();
    }
    fs::remove_dir(root).unwrap();
}
