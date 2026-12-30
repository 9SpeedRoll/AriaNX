use artemis_settings::{ProfileStore, Settings};
use artemis_ui::{
    presentation::{
        Command::{self, *},
        FileKind, Menu, Signal,
    },
    Capabilities, Effect,
    Field::{self, *},
};
use std::{fs, path::PathBuf};

struct Harness {
    s: Settings,
    p: ProfileStore,
    home: PathBuf,
}
impl Harness {
    fn new(name: &str) -> Self {
        let home = std::env::temp_dir().join(format!("artemis-menu-{}-{name}", std::process::id()));
        fs::create_dir(&home).unwrap();
        Self {
            s: Settings::default(),
            p: ProfileStore::default(),
            home,
        }
    }
    fn settings(&self) -> Menu {
        Menu::settings(&self.s, Capabilities::default(), "en-US").unwrap()
    }
    fn profiles(&self) -> Menu {
        Menu::profiles(&self.s, &self.p, "host", Capabilities::default(), "en-US").unwrap()
    }
    fn send(&mut self, m: &mut Menu, c: Command) -> Signal {
        m.input(c, &mut self.s, &mut self.p, &self.home).unwrap()
    }
    fn stay(&mut self, m: &mut Menu, commands: impl IntoIterator<Item = Command>) {
        for cmd in commands {
            assert_eq!(self.send(m, cmd), Signal::Stay)
        }
    }
    fn focus(&mut self, m: &mut Menu, field: Field) {
        for _ in 0..80 {
            if m.focused_field() == Some(field) {
                return;
            }
            self.stay(m, [Down]);
        }
        panic!("target {field:?} not found in {}", m.render(80, 50))
    }
}
impl Drop for Harness {
    fn drop(&mut self) {
        for entry in fs::read_dir(&self.home).unwrap().flatten() {
            if entry.file_type().unwrap().is_file() {
                fs::remove_file(entry.path()).unwrap()
            }
        }
        fs::remove_dir(&self.home).unwrap();
    }
}

#[test]
fn global_strength_percentages_match_saved_values_while_profiles_keep_precision() {
    use artemis_ui::{Edit::Slide, Page, ProfileEditor, SettingsPage};
    let mut h = Harness::new("strength");
    let catalog = artemis_locale::Catalog::new("en-US", "").unwrap();
    h.s.stream.rcas = true;
    let caps = Capabilities::default();
    let mut profile = ProfileEditor::create(&h.s, caps);
    for (page, field) in [(Page::Video, RcasStrength), (Page::Controls, Rumble)] {
        profile.apply(field, Slide(0.409)).unwrap();
        let mut editor = SettingsPage::new(&mut h.s, page, caps);
        for n in 0..=100 {
            let progress = n as f32 / 100.;
            editor.apply(field, Slide(progress)).unwrap();
            let row = editor.screen();
            assert_eq!(
                row.row(field).unwrap().detail(&catalog),
                Some(format!("{n}%"))
            );
        }
        editor.apply(field, Slide(0.409)).unwrap();
    }
    assert_eq!(profile.draft().rcas_strength, 0.409);
    assert_eq!(profile.draft().rumble_force, 0.409);
    profile.apply(Volume, Slide(0.53)).unwrap();
    profile.apply(MouseSpeed, Slide(0.53)).unwrap();
    assert_eq!(profile.draft().mouse_wheel_percent, 100);
    profile.apply(MouseWheelSpeed, Slide(0.25)).unwrap();
    assert_eq!(profile.draft().mouse_wheel_percent, 25);
    assert_eq!(profile.draft().volume, 53);
    assert_eq!(profile.draft().mouse_speed_multiplier, 53);
    h.s.save(&h.home).unwrap();
    for settings in [&h.s, &Settings::load(&h.home).unwrap()] {
        assert_eq!(settings.stream.rcas_strength, 0.40);
        assert_eq!(settings.stream.rumble_force, 0.40);
    }
}

#[test]
fn pointer_forms_hide_advanced_variants_and_keep_controller_swap_independent() {
    use artemis_settings::PointerMode;
    use artemis_ui::presentation::ProfileStart;
    let mut h = Harness::new("pointer-choices");
    h.s.stream.swap_mouse_keys = true;
    h.s.stream.bitrate_kbps = 20000;
    let id = h.p.create("Pointer", Some(&h.s.stream));
    h.p.select_for_host("host", &id);
    let mut m = h.settings();
    h.stay(&mut m, [Next]);
    h.focus(&mut m, Pointer);
    h.stay(&mut m, [Accept]);
    let picker = m.view();
    assert_eq!(picker.selected, 0);
    assert_eq!(
        picker
            .rows
            .iter()
            .map(|r| r.title.as_str())
            .collect::<Vec<_>>(),
        ["Touchpad", "Touchscreen", "Direct mouse", "Off"]
    );
    h.stay(&mut m, [Accept, Down]);
    assert_eq!(m.focused_field(), Some(AdvancedPointer));
    h.stay(&mut m, [Down]);
    assert_eq!(m.focused_field(), Some(SwapMouseKeys));
    h.stay(&mut m, [Up, Accept, Down]);
    assert_eq!(m.focused_field(), Some(GamingTrackpad));
    h.stay(&mut m, [Accept, Up, Left, Up]);
    assert_eq!(m.focused_field(), Some(Pointer));
    assert_eq!(h.s.stream.pointer_mode, PointerMode::NaturalTrackpad);
    assert_eq!(h.send(&mut m, Save), Signal::Saved(vec![]));
    let saved = Settings::load(&h.home).unwrap();
    assert_eq!(saved.stream.pointer_mode, PointerMode::GamingTrackpad);
    assert!(saved.stream.swap_mouse_keys);
    assert_eq!(
        h.p.get(&id).unwrap().pointer_mode,
        PointerMode::NaturalTrackpad
    );

    let mut m = Menu::profiles_at(
        &h.s,
        &h.p,
        "host",
        Capabilities::default(),
        "en-US",
        ProfileStart::Edit,
    )
    .unwrap();
    h.focus(&mut m, Pointer);
    h.stay(&mut m, [Right, Down]);
    assert_eq!(m.focused_field(), Some(SwapMouseKeys));
    h.stay(&mut m, [Up, Right, Down, Accept, Down]);
    assert_eq!(m.focused_field(), Some(SwapDirectButtons));
    h.stay(&mut m, [Accept]);
    assert_eq!(
        h.p.get(&id).unwrap().pointer_mode,
        PointerMode::NaturalTrackpad
    );
    assert_eq!(h.send(&mut m, Save), Signal::Saved(vec![]));
    let stored = ProfileStore::load(&h.home).unwrap();
    let p = stored.selected_for_host("host").unwrap();
    assert_eq!(p.pointer_mode, PointerMode::AbsoluteSwapped);
    assert_eq!(p.bitrate_kbps, 20000);
    assert!(p.swap_mouse_keys);
    assert_eq!(h.s.stream.pointer_mode, PointerMode::GamingTrackpad);
}

#[test]
fn theme_picker_previews_only_the_global_draft_and_commits_on_save() {
    use artemis_settings::Theme::{AriaDark, AriaLight, BorealisGrey, Pink, SwitchDark};
    let mut h = Harness::new("theme");
    let mut m = h.settings();
    m.select_tab(3);
    assert_eq!(m.draft_theme(), Some(AriaDark));
    h.stay(&mut m, [Down, Accept]);
    let picker = m.view();
    assert_eq!(picker.title, "Theme");
    assert_eq!(picker.selected, 0);
    assert_eq!(
        picker
            .rows
            .iter()
            .map(|r| r.title.as_str())
            .collect::<Vec<_>>(),
        [
            "Aria Dark",
            "Aria Light",
            "Pink",
            "Switch Light",
            "Switch Dark"
        ]
    );
    h.stay(&mut m, [Down, Accept]);
    assert_eq!(m.focused_field(), Some(Theme));
    assert_eq!(m.draft_theme(), Some(AriaLight));
    assert_eq!(h.s.global.theme, AriaDark);
    h.stay(&mut m, [Back]);
    assert!(m.confirming());
    assert_eq!(h.send(&mut m, Command::Delete), Signal::Close);
    assert_eq!(m.draft_theme(), None);
    assert!(!h.home.join("settings.json").exists());
    let mut m = h.settings();
    m.select_tab(3);
    h.stay(&mut m, [Down, Right, Right, Right, Next]);
    assert_eq!(m.draft_theme(), Some(BorealisGrey));
    assert_eq!(h.send(&mut m, Save), Signal::Saved(vec![]));
    assert_eq!(m.draft_theme(), None);
    assert_eq!(h.s.global.theme, BorealisGrey);
    h.s = Settings::load(&h.home).unwrap();
    assert_eq!(h.profiles().draft_theme(), None);
    let mut m = h.settings();
    m.select_tab(3);
    h.stay(&mut m, [Down, Accept]);
    assert_eq!(m.view().selected, 3);
    h.stay(&mut m, [Up, Accept]);
    assert_eq!(m.draft_theme(), Some(Pink));
    assert_eq!(h.send(&mut m, Save), Signal::Saved(vec![]));
    assert_eq!(Settings::load(&h.home).unwrap().global.theme, Pink);
    let mut m = h.settings();
    m.select_tab(3);
    h.stay(&mut m, [Down, Accept]);
    assert_eq!(m.view().selected, 2);
    h.stay(&mut m, [Down, Down, Accept]);
    assert_eq!(m.draft_theme(), Some(SwitchDark));
    assert_eq!(h.send(&mut m, Save), Signal::Saved(vec![]));
    assert_eq!(Settings::load(&h.home).unwrap().global.theme, SwitchDark);
}

#[test]
fn theme_labels_resolve_in_every_menu_language_including_the_picker() {
    let mut h = Harness::new("theme-i18n");
    for (code, _) in artemis_locale::APP_LOCALES {
        h.s.global.app_locale = code.into();
        let catalog = artemis_locale::Catalog::new(code, "en-US").unwrap();
        let mut m = h.settings();
        m.select_tab(3);
        let theme = catalog.frontend("Theme");
        let keys = [
            "Aria Dark",
            "Aria Light",
            "Pink",
            "Switch Light",
            "Switch Dark",
        ];
        let labels = keys.map(|key| catalog.frontend(key));
        if catalog.code() != "en-US" {
            assert_ne!(theme, "Theme");
            for (i, label) in labels.iter().enumerate() {
                assert_ne!(*label, keys[i], "{code}");
                assert!(!label.is_empty() && !labels[..i].contains(label), "{code}");
            }
        }
        h.stay(&mut m, [Down]);
        let row = &m.view().rows[1];
        assert_eq!(row.title, theme);
        assert_eq!(row.value, labels[0]);
        h.stay(&mut m, [Accept]);
        let picker = m.view();
        assert_eq!(picker.title, theme);
        assert_eq!(
            picker
                .rows
                .iter()
                .map(|r| r.title.as_str())
                .collect::<Vec<_>>(),
            labels
        );
        h.stay(&mut m, [Down, Accept]);
        assert_eq!(m.view().rows[1].value, labels[1]);
    }
}

#[test]
fn clean_back_ignores_reverted_edits_and_background_link_changes() {
    let mut h = Harness::new("clean-back");
    let mut m = h.settings();
    h.stay(&mut m, [Down, Right, Left, Next]);
    h.s.global.wireguard_enabled = !h.s.global.wireguard_enabled;
    assert_eq!(h.send(&mut m, Back), Signal::Close);
    assert!(!h.home.join("settings.json").exists());
}

#[test]
fn dirty_prompt_keeps_the_edit_on_cancel_and_plus_saves() {
    let mut h = Harness::new("dirty-back");
    let mut m = h.settings();
    m.select_tab(3);
    h.stay(&mut m, [Down, Right, Back, Accept]);
    assert!(!m.confirming());
    assert_eq!(m.focused_field(), Some(Theme));
    h.stay(&mut m, [Next, Back]);
    assert!(m.confirming());
    assert_eq!(h.send(&mut m, Save), Signal::Saved(vec![]));
    assert_eq!(
        Settings::load(&h.home).unwrap().global.theme,
        artemis_settings::Theme::AriaLight
    );
}

#[test]
fn global_navigation_keyboard_modal_and_save() {
    let mut h = Harness::new("global");
    h.s.global.show_developer_options = true;
    let mut m = h.settings();
    m.select_tab(3);
    assert_eq!(m.focused_field(), Some(Language));
    h.stay(
        &mut m,
        [
            Command::pad(1),
            Command::key("ArrowDown"),
            Command::key("Escape"),
        ],
    );
    assert_eq!(m.focused_field(), Some(Language));
    m.select_tab(0);
    h.focus(&mut m, Fps);
    h.stay(&mut m, [Command::pad(1 << 14)]);
    assert_eq!(h.s.stream.fps, 60);
    h.stay(&mut m, [Command::key("Escape")]);
    assert!(m.confirming());
    assert_eq!(h.send(&mut m, Command::Delete), Signal::Close);
    assert!(!h.home.join("settings.json").exists());
    let mut m = h.settings();
    m.select_tab(3);
    h.stay(&mut m, [Accept, Down, Down, Accept]);
    m.select_tab(0);
    h.focus(&mut m, Fps);
    h.stay(&mut m, [Right]);
    h.focus(&mut m, CustomResolution);
    h.stay(&mut m, [Accept, Down]);
    assert_eq!(m.focused_field(), Some(CustomWidth));
    let Signal::Keyboard(req) = h.send(&mut m, Accept) else {
        panic!()
    };
    assert!(req.numeric && !req.sensitive);
    assert_eq!(req.limit, 4);
    h.stay(&mut m, [Down, Save]);
    assert!(m.waiting());
    h.stay(&mut m, [Text("1280".into()), Command::pad(1 << 7)]);
    assert_eq!(m.focused_field(), Some(HostOs));
    h.stay(&mut m, [Down, Accept]);
    h.focus(&mut m, OverlayButtons);
    let Signal::Buttons(b) = h.send(&mut m, Accept) else {
        panic!()
    };
    assert!(!b.can_clear);
    h.stay(&mut m, [Buttons(vec![2, 4]), Command::key("Tab")]);
    m.select_tab(4);
    #[cfg(feature = "switch-usb-probe")]
    {
        h.focus(&mut m, UsbProbe);
        assert_eq!(
            h.send(&mut m, Accept),
            Signal::Effect(Effect::Action(UsbProbe))
        );
    }
    h.focus(&mut m, ClearLogs);
    assert_eq!(
        h.send(&mut m, Accept),
        Signal::Effect(Effect::Action(ClearLogs))
    );
    assert_eq!(
        h.send(&mut m, Command::pad(1 << 10)),
        Signal::Saved(vec![Effect::Restart, Effect::SwapAb(true)])
    );
    let saved = Settings::load(&h.home).unwrap();
    assert_eq!(saved.global.app_locale, "fr");
    assert_eq!((saved.stream.fps, saved.stream.custom_width), (90, 1280));
    assert!(saved.stream.swap_ui_ab);
    assert_eq!(saved.global.overlay_buttons, Some(vec![2, 4]));
    assert_eq!(h.send(&mut m, Accept), Signal::Close);
}

#[test]
fn quick_edits_remain_local_until_saved_and_failed_save_can_retry() {
    let mut h = Harness::new("retry");
    h.s.stream.bitrate_kbps = 20000;
    let id = h.p.create("Test", Some(&h.s.stream));
    h.p.select_for_host("host", &id);
    let mut m = h.profiles();
    h.stay(&mut m, [Command::pad(8)]);
    assert_eq!(m.focused_field(), Some(ProfileName));
    h.focus(&mut m, Bitrate);
    h.stay(&mut m, [Left]);
    assert!(m.render(72, 14).contains("19.5 Mbps"));
    h.stay(&mut m, [Right, Right]);
    assert!(m.render(72, 14).contains("21.0 Mbps"));
    assert_eq!(h.p.get(&id).unwrap().bitrate_kbps, 20000);
    h.stay(&mut m, [Back, Edit]);
    assert!(m.render(74, 26).contains("20.0 Mbps"));
    let Signal::Keyboard(request) = h.send(&mut m, Accept) else {
        panic!()
    };
    assert_eq!(request.initial, "Test");
    h.stay(&mut m, [Text("Updated".into())]);
    h.focus(&mut m, PacketSize);
    let Signal::Keyboard(request) = h.send(&mut m, Left) else {
        panic!()
    };
    assert_eq!(request.initial, "1392");
    h.stay(&mut m, [Text("700".into())]);
    let blocked = h.home.join("file");
    fs::write(&blocked, "do not touch").unwrap();
    assert!(m.input(Save, &mut h.s, &mut h.p, &blocked).is_err());
    assert_eq!(h.p.get(&id).unwrap().name, "Test");
    assert_eq!(fs::read_to_string(blocked).unwrap(), "do not touch");
    h.stay(&mut m, [Save]);
    let stored = ProfileStore::load(&h.home).unwrap();
    assert_eq!(stored.selected_for_host("host").unwrap().name, "Updated");
    assert_eq!(stored.get(&id).unwrap().packet_size, 700);
    assert_eq!(h.s.stream.packet_size, 0);
    assert!(!h.home.join("settings.json").exists());
    h.stay(&mut m, [Up]);
    assert_eq!(h.send(&mut m, Accept), Signal::Saved(vec![]));
    assert!(h.p.selected_for_host("host").is_none());
}

#[test]
fn manage_create_rename_duplicate_hide_and_confirm_delete() {
    let mut h = Harness::new("manage");
    let mut m = h.profiles();
    h.stay(&mut m, [Down, Accept, Accept]);
    assert_eq!(m.focused_field(), Some(ProfileName));
    assert!(matches!(h.send(&mut m, Accept), Signal::Keyboard(_)));
    h.stay(&mut m, [Text("Couch".into()), Save]);
    let id = h.p.selected_for_host("host").unwrap().id.clone();
    assert_eq!(h.p.get(&id).unwrap().name, "Couch");
    assert!(matches!(h.send(&mut m, Save), Signal::Keyboard(_)));
    h.stay(&mut m, [Text("Custom".into()), Accept, Down, Down, Accept]);
    assert_eq!(h.p.list().len(), 2);
    assert_eq!(h.p.list()[1].name, "Custom copy");
    h.stay(&mut m, [Accept, Down, Down, Down, Accept]);
    assert!(h.p.list()[1].hidden);
    h.stay(&mut m, [Back]);
    assert!(!m.render(80, 18).contains("Custom copy"));
    h.stay(&mut m, [Command::pad(4), Accept]);
    assert!(h.p.get(&id).is_some());
    h.stay(&mut m, [Delete, Down, Accept]);
    assert!(h.p.get(&id).is_none());
    assert!(h.p.selected_for_host("host").is_none());
    assert_eq!(ProfileStore::load(&h.home).unwrap(), h.p);
}

#[test]
fn export_import_validation_and_defaults() {
    let mut h = Harness::new("transfer");
    let mut m = h.profiles();
    h.stay(&mut m, [Down, Accept, Down, Accept]);
    let count = h.p.list().len();
    assert!(count > 0);
    let file = h.home.join("copies.json");
    h.stay(&mut m, [Up, Up]);
    let Signal::File(request) = h.send(&mut m, Accept) else {
        panic!()
    };
    assert_eq!(request.kind, FileKind::Export);
    h.stay(&mut m, [File(file.clone()), Down]);
    let Signal::File(request) = h.send(&mut m, Accept) else {
        panic!()
    };
    assert_eq!(request.kind, FileKind::Import);
    let bad = h.home.join("bad.json");
    fs::write(&bad, "[ ]").unwrap();
    assert!(m.input(File(bad), &mut h.s, &mut h.p, &h.home).is_err());
    assert_eq!(h.p.list().len(), count);
    assert!(matches!(h.send(&mut m, Accept), Signal::File(_)));
    h.stay(&mut m, [File(file)]);
    assert_eq!(h.p.list().len(), count * 2);
    assert_eq!(ProfileStore::load(&h.home).unwrap(), h.p);
}

#[test]
fn legacy_profile_import_is_read_only_even_for_direct_menu_commands() {
    let mut h = Harness::new("read-only-legacy");
    struct Legacy(std::path::PathBuf);
    impl Drop for Legacy {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let legacy = Legacy(h.home.join("switch"));
    let dir = legacy.0.join("aRtEmIs-Nx").join("saved");
    fs::create_dir_all(&dir).unwrap();
    let old = dir.join("profile.json");
    let bytes = br#"{"profiles":[{"id":"legacy","name":"Imported"}]}"#;
    fs::write(&old, bytes).unwrap();
    let new = dir.join("another.json");
    let attempts = [
        old.clone(),
        new.clone(),
        h.home.join("switch/../traversal.json"),
    ];
    let mut m = h.profiles();
    h.stay(&mut m, [Down, Accept, Up, Up]);
    for path in attempts {
        let Signal::File(request) = h.send(&mut m, Accept) else {
            panic!()
        };
        assert_eq!(request.kind, FileKind::Export);
        assert!(m.input(File(path), &mut h.s, &mut h.p, &h.home).is_err());
    }
    h.stay(&mut m, [Down]);
    let Signal::File(request) = h.send(&mut m, Accept) else {
        panic!()
    };
    assert_eq!(request.kind, FileKind::Import);
    h.stay(&mut m, [File(old.clone())]);
    assert_eq!(h.p.get("legacy").unwrap().name, "Imported");
    assert_eq!(ProfileStore::load(&h.home).unwrap(), h.p);
    assert_eq!(fs::read(&old).unwrap(), bytes);
    assert!(!new.exists() && !h.home.join("traversal.json").exists());
}

#[test]
fn existing_exports_are_never_overwritten_without_confirmation() {
    let mut h = Harness::new("replacement");
    let mut m = h.profiles();
    let dest = h.home.join("existing.json");
    fs::write(&dest, b"keep me").unwrap();
    h.stay(&mut m, [Down, Accept, Up, Up]);
    assert!(matches!(h.send(&mut m, Accept), Signal::File(_)));
    h.stay(&mut m, [File(dest.clone()), Accept]);
    assert_eq!(fs::read(&dest).unwrap(), b"keep me");
    assert!(matches!(h.send(&mut m, Accept), Signal::File(_)));
    h.stay(&mut m, [File(dest.clone()), Down, Accept]);
    assert!(fs::read_to_string(&dest).unwrap().contains("profiles"));
}

#[test]
fn explicit_disconnect_survives_netbird_direct_udp_edits() {
    let mut h = Harness::new("disconnect");
    h.s.global.remote_access_provider = 2;
    let mut m = Menu::settings(
        &h.s,
        Capabilities {
            netbird: true,
            ..Default::default()
        },
        "",
    )
    .unwrap();
    m.set_mesh_status(artemis_ui::MeshStatus {
        active_provider: Some(2),
        ..Default::default()
    });
    h.stay(&mut m, [Next, Next, Next, Next]);
    h.focus(&mut m, Connect);
    h.stay(&mut m, [Accept]);
    h.focus(&mut m, NetBirdDirect);
    h.stay(&mut m, [Accept]);
    assert_eq!(
        h.send(&mut m, Save),
        Signal::Saved(vec![Effect::Disconnect])
    );
    assert!(h.s.global.netbird_direct_udp);
    assert_eq!(h.s.global.remote_access_provider, 2);
}

#[test]
fn export_reserves_both_shortcut_formats_but_allows_ordinary_folders() {
    use artemis_ui::presentation::profile_export_allowed;
    use std::path::Path;

    for folder in [
        "ARIANX-rust-0123456789abcdef-42",
        "AriaNX-0123456789abcdef-42",
        "ARIANX-0123456789ABCDEF-7. ",
    ] {
        assert!(!profile_export_allowed(Path::new(&format!(
            r"sdmc:/switch/{folder}\nested/profile.json"
        ))));
    }
    for folder in [
        "AriaNX-backups",
        "AriaNX-0123456789abcdeg-42",
        "AriaNX-0123456789abcdef-",
    ] {
        assert!(profile_export_allowed(Path::new(&format!(
            "sdmc:/switch/{folder}/profile.json"
        ))));
    }
}

#[test]
fn export_protects_shortcuts_and_confirms_a_recoverable_document() {
    let mut h = Harness::new("export-recovery");
    let mut m = h.profiles();
    h.stay(&mut m, [Down, Accept, Up, Up]);
    let link = h.home.join("ARIANX-rust-0123456789abcdef-42");
    fs::create_dir(&link).unwrap();
    let manifest = link.join("launch.json");
    assert!(matches!(h.send(&mut m, Accept), Signal::File(_)));
    assert!(m
        .input(File(manifest.clone()), &mut h.s, &mut h.p, &h.home)
        .is_err());
    assert!(!manifest.exists());

    let file = h.home.join("export.json");
    let swap = h.home.join("export.json.artemis-swap");
    fs::create_dir(&swap).unwrap();
    fs::write(swap.join("artemis-v1"), b"").unwrap();
    fs::write(swap.join("previous"), b"original").unwrap();
    for folder in [
        swap.clone(),
        h.home.join("SETTINGS.JSON.ARTEMIS-SWAP. /nested"),
        h.home.join("ARIANX-RUST.NRO.UPDATE"),
    ] {
        assert!(matches!(h.send(&mut m, Accept), Signal::File(_)));
        assert!(m
            .input(
                File(folder.join("profile.json")),
                &mut h.s,
                &mut h.p,
                &h.home
            )
            .is_err());
        assert!(!folder.join("profile.json").exists());
    }
    assert!(artemis_settings::open_saved(&file).unwrap().is_some());
    assert!(matches!(h.send(&mut m, Accept), Signal::File(_)));
    h.stay(&mut m, [File(file.clone()), Accept]); // Cancel is selected.
    assert!(!file.exists());
    assert_eq!(fs::read(swap.join("previous")).unwrap(), b"original");
    fs::remove_file(swap.join("previous")).unwrap();
    fs::remove_file(swap.join("artemis-v1")).unwrap();
    fs::remove_dir(swap).unwrap();
    fs::remove_dir(link).unwrap();
}

#[test]
fn profile_export_cannot_replace_settings_or_sidecars() {
    let mut h = Harness::new("reserved");
    h.s.save(&h.home).unwrap();
    fs::write(h.home.join("artemis_wol_overrides.json"), "{}").unwrap();
    fs::write(h.home.join("artemis_apollo_hosts.json"), "{}").unwrap();
    h.s.save_display_rotation(&h.home, 90).unwrap();
    let mut m = h.profiles();
    h.stay(&mut m, [Down, Accept, Up, Up]);
    for name in [
        "settings.json",
        "artemis_stream.json",
        "artemis_advanced_stream.json",
        "artemis_apollo_hosts.json",
        "artemis_motion.json",
        "artemis_video_scale.json",
        "artemis_zoom_pan.json",
        "artemis_display.json",
        "artemis_input.json",
        "artemis_wol_overrides.json",
    ] {
        let original = fs::read(h.home.join(name)).unwrap();
        for target in [
            h.home.join(name),
            h.home.join(".").join(name.to_ascii_uppercase()),
        ] {
            assert!(matches!(h.send(&mut m, Accept), Signal::File(_)));
            assert!(m.input(File(target), &mut h.s, &mut h.p, &h.home).is_err());
            assert_eq!(fs::read(h.home.join(name)).unwrap(), original);
        }
    }
}

#[test]
fn a_pc_types_the_bitrate_instead_of_stepping() {
    let mut h = Harness::new("typed-bitrate");
    let caps = Capabilities {
        desktop: true,
        ..Default::default()
    };
    let mut m = Menu::settings(&h.s, caps, "").unwrap();
    h.focus(&mut m, Bitrate);
    assert!(!m.open_slider());
    let Signal::Keyboard(request) = h.send(&mut m, Accept) else {
        panic!("Expected a number entry")
    };
    assert_eq!((request.hint.as_str(), request.numeric), ("Mbps", false));
    h.stay(&mut m, [Text("lots".into())]);
    assert!(matches!(h.send(&mut m, Accept), Signal::Keyboard(_)));
    h.stay(&mut m, [Text("37,3".into())]);
    h.send(&mut m, Save);
    assert_eq!(h.s.stream.bitrate_kbps, 37300);

    // The size hints are written from the limits, so they follow them.
    let mut m = Menu::settings(&h.s, caps, "").unwrap();
    h.focus(&mut m, CustomResolution);
    h.stay(&mut m, [Accept]);
    for (field, range) in [(CustomWidth, "640 - 7680"), (CustomHeight, "360 - 4320")] {
        h.focus(&mut m, field);
        let Signal::Keyboard(request) = h.send(&mut m, Accept) else {
            panic!("Expected a size entry")
        };
        assert_eq!(request.hint, range);
        h.stay(&mut m, [Back]);
    }
}

#[test]
fn secrets_never_echo_and_network_changes_defer() {
    let mut h = Harness::new("mesh");
    h.s.global.remote_access_provider = 2;
    h.s.global.netbird_setup_key = "old-secret".into();
    let mut m = Menu::settings(
        &h.s,
        Capabilities {
            netbird: true,
            ..Default::default()
        },
        "",
    )
    .unwrap();
    h.stay(&mut m, [Next, Next, Next, Next, Down, Down, Accept, Down]);
    let Signal::Keyboard(request) = h.send(&mut m, Accept) else {
        panic!()
    };
    assert!(request.sensitive && request.initial.is_empty());
    h.stay(&mut m, [Text("new-secret".into())]);
    assert!(!m.render(120, 40).contains("secret"));
    assert_eq!(h.s.global.netbird_setup_key, "old-secret");
    assert_eq!(
        h.send(&mut m, Save),
        Signal::Saved(vec![Effect::Connect(2)])
    );
    assert_eq!(h.s.global.netbird_setup_key, "new-secret");
}

#[test]
fn translated_text_is_clipped_and_terminal_safe() {
    let mut h = Harness::new("render");
    h.s.global.app_locale = "fr".into();
    let catalog = artemis_locale::Catalog::new("fr", "").unwrap();
    h.p.create("\x1b[2J\r\n\u{202e}Français", None);
    let m = h.profiles();
    let text = m.render(72, 17);
    assert!(text.contains(catalog.get("host/stream_profile")));
    assert!(text.contains("Français"));
    assert!(!text.contains(['\x1b', '\r', '\u{202e}']));
    for (w, n) in [(0, 3), (20, 0), (1, 1), (15, 3), (72, 17)] {
        let bytes = m.render_ascii(w, n);
        assert!(bytes.is_ascii());
        assert!(bytes.lines().count() <= n && bytes.lines().all(|line| line.len() <= w));
    }
}

#[test]
fn adaptive_buffer_tracks_external_nx_in_both_menus() {
    let mut h = Harness::new("nx-availability");
    let id = h.p.create("Test", Some(&h.s.stream));
    h.p.select_for_host("host", &id);
    let mut profile = h.profiles();
    h.stay(&mut profile, [Edit]);
    let mut global = h.settings();
    global.select_tab(2);
    for mut m in [global, profile] {
        let index = m
            .view()
            .rows
            .iter()
            .position(|r| r.title == "Adaptive socket buffer")
            .unwrap();
        assert!(!m.view().rows[index].enabled);
        assert!(!m.focus_row(index));
        assert!(m.set_external_nx(true));
        assert!(m.view().rows[index].enabled);
        assert!(m.focus_row(index));
        assert_eq!(m.focused_field(), Some(AdaptiveSocketBuffer));
        let saved = m.view().rows[index].value.clone();
        assert!(m.set_external_nx(false));
        assert!(!m.view().rows[index].enabled);
        assert_ne!(m.focused_field(), Some(AdaptiveSocketBuffer));
        assert!(m.set_external_nx(true));
        assert_eq!(m.view().rows[index].value, saved);
    }
}

#[test]
fn performance_scenarios_are_global_and_follow_mesh_availability() {
    use artemis_settings::PacingPreset::*;
    let mut h = Harness::new("scenarios");
    h.s.stream.bitrate_kbps = 7700;
    let mut m = h.settings();
    m.select_tab(2);
    assert_eq!(m.focused_field(), Some(PerformanceProfile));
    h.stay(&mut m, [Accept]);
    assert_eq!(m.view().rows.len(), 6);
    assert!(m.set_external_nx(true));
    assert_eq!(m.focused_field(), Some(PerformanceProfile));
    let profiles = h.p.clone();
    for (i, (preset, mask)) in [
        (Extreme, 0),
        (Extreme, 0),
        (LowLatency, 16),
        (LowLatency, 16),
        (Balanced, 0),
        (Smooth, 1),
        (Smooth, 27),
        (LowLatency, 16),
        (Balanced, 0),
        (Smooth, 23),
        (Smooth, 21),
        (Smooth, 23),
        (Smooth, 23),
    ]
    .into_iter()
    .enumerate()
    {
        h.stay(&mut m, [Accept]);
        assert_eq!(m.view().rows.len(), 14);
        let name = m.view().rows[i + 1].title.clone();
        assert!(!name.contains("NetBird"));
        assert!(m.focus_row(i + 1));
        h.stay(&mut m, [Accept]);
        assert_eq!(m.view().rows[0].value, name);
        assert!(matches!(h.send(&mut m, Save), Signal::Saved(_)));
        let s = Settings::load(&h.home).unwrap();
        let g = &s.global;
        assert_eq!(g.performance_profile, name);
        assert_eq!(s.stream.pacing_preset(), preset);
        assert_eq!(
            (s.stream.frames_queue_size, s.stream.bitrate_kbps),
            (3, 7700)
        );
        assert_eq!(
            [
                g.jitter_buffer,
                g.spike_buffer,
                g.gradual_release,
                g.preallocate_frames,
                s.stream.adaptive_socket_buffer
            ],
            [1, 2, 4, 8, 16].map(|bit| mask & bit != 0)
        );
        h.s = s;
        m = h.settings();
        m.select_tab(2);
        assert!(m.set_external_nx(true));
        assert_eq!(m.view().rows[0].value, name);
    }
    assert_eq!(h.p, profiles);
    h.focus(&mut m, JitterBuffer);
    h.stay(&mut m, [Accept]);
    assert_eq!(m.view().rows[0].value, "Custom");
}

#[test]
fn performance_hud_uses_the_same_display_file_as_the_stream_overlay() {
    let mut h = Harness::new("fps-settings");
    h.s.global.debug_stats_corner = 3;
    let mut m = h.settings();
    m.select_tab(2);
    h.stay(&mut m, [Down]);
    assert_eq!(m.focused_field(), Some(ShowFps));
    h.stay(&mut m, [Accept, Down]);
    assert_eq!(m.focused_field(), Some(FpsPosition));
    assert_eq!(m.view().rows[m.focused_row()].value, "Bottom right");
    h.stay(&mut m, [Right, Back]);
    assert!(m.confirming());
    assert_eq!(h.send(&mut m, Delete), Signal::Close);
    assert!(!h.home.join("artemis_display.json").exists());
    assert!(!h.s.show_fps);

    let mut m = h.settings();
    m.select_tab(2);
    h.focus(&mut m, ShowFps);
    h.stay(&mut m, [Accept, Down, Right, Right]);
    assert!(matches!(h.send(&mut m, Save), Signal::Saved(_)));
    let saved = Settings::load(&h.home).unwrap();
    assert!(saved.show_fps);
    assert_eq!(saved.fps_position, Some(1));
    assert!(saved.global.show_performance_tab);

    let mut m = h.settings();
    m.select_tab(2);
    h.focus(&mut m, ShowFps);
    h.stay(&mut m, [Accept, Down]);
    assert_eq!(m.focused_field(), Some(ShowPerformance));
    h.stay(&mut m, [Accept]);
    assert!(matches!(h.send(&mut m, Save), Signal::Saved(_)));
    let saved = Settings::load(&h.home).unwrap();
    assert!(!saved.show_fps);
    assert_eq!(saved.fps_position, Some(1));
    assert!(!saved.global.show_performance_tab);
}

#[test]
fn developer_visibility_is_saved_and_skipped_by_both_tab_navigation_paths() {
    let mut h = Harness::new("developer-visibility");
    for enabled in [false, true] {
        let mut m = h.settings();
        assert_eq!(m.view().tabs.contains(&"Developer Options"), enabled);
        m.select_tab(4);
        assert_eq!(
            m.focused_field(),
            Some(if enabled { DebugView } else { Fps })
        );
        m.select_tab(0);
        h.stay(&mut m, [Previous]);
        assert_eq!(
            m.focused_field(),
            Some(if enabled { DebugView } else { Language })
        );
        m.select_tab(3);
        h.focus(&mut m, ShowDeveloperOptions);
        h.stay(&mut m, [Accept]);
        assert_eq!(m.view().tabs.contains(&"Developer Options"), enabled);
        assert!(matches!(h.send(&mut m, Save), Signal::Saved(_)));
        h.s = Settings::load(&h.home).unwrap();
        assert_eq!(h.s.global.show_developer_options, !enabled);
    }
}

#[test]
fn pan_opens_a_signed_number_pad_on_the_switch_only() {
    let mut h = Harness::new("pan-pad");
    h.s.zoom_pan.zoom = 2.;
    h.s.zoom_pan.pan_y = -0.2;
    let mut m = h.settings();
    for (field, title, initial) in [
        (PanX, "Horizontal pan", ""),
        (PanY, "Vertical pan", "-0.20"),
    ] {
        h.focus(&mut m, field);
        assert!(m.types_value() && !m.open_slider());
        let Signal::Keyboard(r) = h.send(&mut m, Accept) else {
            panic!("Expected the number pad")
        };
        assert_eq!((r.title.as_str(), r.initial.as_str()), (title, initial));
        assert_eq!((r.hint.as_str(), r.limit), ("-0.50 ... 0.50", 5));
        assert!(r.numeric && r.signed && !r.sensitive);
        h.stay(&mut m, [Back]);
    }
    h.focus(&mut m, Zoom);
    assert!(!m.types_value());
    let caps = Capabilities {
        desktop: true,
        ..Default::default()
    };
    let mut m = Menu::settings(&h.s, caps, "").unwrap();
    h.focus(&mut m, PanX);
    assert!(!m.types_value());
    h.stay(&mut m, [Accept]);
}

#[test]
fn triple_buffering_is_one_row_that_inverts_the_saved_opt_out() {
    for saved in [None, Some(false), Some(true)] {
        let mut h = Harness::new(&format!("triple-{saved:?}").replace(['(', ')'], "-"));
        // Load as an existing install would. None leaves the key out.
        h.s.save(&h.home).unwrap();
        let path = h.home.join("settings.json");
        let text = fs::read_to_string(&path).unwrap();
        let (key, value) = ("\"rust_disable_triple_buffer\"", ": false");
        assert!(text.contains(&format!("{key}{value}")));
        let text = match saved {
            None => text.replace(key, "\"unknown\""),
            Some(on) => text.replace(&format!("{key}{value}"), &format!("{key}: {on}")),
        };
        fs::write(&path, text).unwrap();
        h.s = Settings::load(&h.home).unwrap();
        let disabled = saved == Some(true);
        assert_eq!(h.s.global.disable_triple_buffer, disabled);

        let mut m = h.settings();
        m.select_tab(2);
        // The row above and the row below are one press away. No help stop.
        h.focus(&mut m, RubylightPhaseLock);
        h.stay(&mut m, [Down]);
        assert_eq!(m.focused_field(), Some(TripleBuffering));
        h.stay(&mut m, [Down]);
        assert_eq!(m.focused_field(), Some(EarlyImageAcquisition));
        h.stay(&mut m, [Up]);
        let shown = |m: &Menu| {
            let view = m.view();
            let row = &view.rows[view.selected];
            assert_eq!(row.title, "Use triple buffering");
            assert_eq!(row.help, "On by default. Turn off for testing.");
            let helped = 1 + usize::from(cfg!(feature = "switch-display-clock"));
            assert_eq!(
                view.rows.iter().filter(|r| !r.help.is_empty()).count(),
                helped
            );
            assert_eq!(row.value, if row.toggle.unwrap() { "On" } else { "Off" });
            row.toggle.unwrap()
        };
        assert_eq!(shown(&m), !disabled);
        // Opening and saving alone keeps the preference.
        assert!(!matches!(h.send(&mut m, Save), Signal::Stay));
        let reload = |h: &Harness| {
            Settings::load(&h.home)
                .unwrap()
                .global
                .disable_triple_buffer
        };
        assert_eq!(reload(&h), disabled);
        for expected in [!disabled, disabled] {
            let mut m = h.settings();
            m.select_tab(2);
            h.focus(&mut m, TripleBuffering);
            h.stay(&mut m, [Accept]);
            assert_eq!(shown(&m), !expected);
            h.send(&mut m, Save);
            assert_eq!(reload(&h), expected);
        }
    }
}

#[cfg(feature = "switch-display-clock")]
#[test]
fn vsync_help_states_the_settings_default_in_every_language() {
    use artemis_locale::{on_off, Catalog, APP_LOCALES};
    let default = artemis_settings::GlobalSettings::DEFAULT_VSYNC_ALIGNED_PACING;
    let mut h = Harness::new("vsync-default");
    for (locale, _) in &APP_LOCALES[1..] {
        let catalog = Catalog::new(locale, "").unwrap();
        // The saved choice changes the value, never the stated default.
        for saved in [true, false] {
            h.s.global.app_locale = (*locale).into();
            h.s.global.vsync_aligned_pacing = saved;
            let mut m = h.settings();
            m.select_tab(2);
            h.focus(&mut m, VsyncAlignedPacing);
            let view = m.view();
            let row = &view.rows[view.selected];
            assert_eq!(row.value, catalog.frontend(on_off(saved)));
            let help = catalog
                .frontend("Default: {}. Applies to all profiles.")
                .replace("{}", catalog.frontend(on_off(default)));
            assert_eq!(row.help, help);
            assert!(*locale == "en-US" || !help.starts_with("Default"));
        }
    }
}
