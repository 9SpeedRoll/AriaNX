use artemis_locale::{Catalog, APP_LOCALES};

#[test]
fn translated_pointer_modes_stay_distinct_and_quit_is_discoverable() {
    for (code, _) in APP_LOCALES {
        let catalog = Catalog::new(code, "en-US").unwrap();
        let modes =
            ["Touchpad", "Touchscreen", "Direct mouse", "Off"].map(|key| catalog.frontend(key));
        for (index, mode) in modes.iter().enumerate() {
            assert!(!mode.is_empty() && !modes[..index].contains(mode), "{code}");
        }
        if !matches!(code, "en-US" | "auto") {
            for key in [
                "Direct mouse",
                "Advanced pointer options",
                "Swap direct mouse buttons",
                "Quit app",
                "Save",
                "Save changes?",
                "Keep editing",
                "Picture",
                "Touch screen & commands",
                "Don't save",
            ] {
                assert_ne!(catalog.frontend(key), key, "{code}");
            }
        }
    }
}

#[test]
fn navigation_matches_the_selected_language_and_preserves_unknown_literals() {
    for (code, expected) in [
        ("en-US", "Saved hosts"),
        ("fr", "Hôtes enregistrés"),
        ("de", "Gespeicherte Hosts"),
        ("es", "Equipos guardados"),
        ("it", "Host salvati"),
        ("ja", "保存済みホスト"),
        ("ko", "저장된 호스트"),
        ("pt-BR", "Hosts salvos"),
        ("ru", "Сохранённые хосты"),
        ("zh-Hans", "已保存的主机"),
        ("zh-Hant", "已儲存的主機"),
    ] {
        let c = Catalog::new("auto", code).unwrap();
        assert_eq!(c.frontend("Saved hosts"), expected);
        assert_eq!(c.frontend("@i18n/tabs/settings"), "@i18n/tabs/settings");
        assert_eq!(c.frontend("Unknown"), "Unknown");
    }
}

#[test]
fn existing_keys_and_missing_translations_use_the_correct_fallback() {
    let fr = Catalog::new("fr", "").unwrap();
    assert_eq!(
        fr.frontend("Keyboard layout"),
        fr.get("settings/keyboard_layout")
    );
    let ko = Catalog::new("ko", "").unwrap();
    assert_eq!(ko.frontend("Keyboard layout"), "Keyboard layout");
    for (code, _) in APP_LOCALES {
        let c = Catalog::new(code, "en-US").unwrap();
        for label in [
            "Import settings",
            "Copy settings, hosts and profiles?",
            "No keys copied. PIN required.",
            "Settings imported. Pair hosts with a PIN.",
            "Create shortcut",
            "Show keyboard",
            "Quit this application?",
            "More",
            "Host settings",
            "Developer Options",
            "Unsaved work may be lost.",
        ] {
            let value = c.frontend(label);
            assert!(!value.is_empty() && !value.contains(['{', '\n', '\r']));
            if c.code() == "en-US" {
                assert_eq!(value, label)
            }
        }
    }
}
