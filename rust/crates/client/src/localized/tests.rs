use super::*;
use artemis_host::{parse_server_info, App};
use artemis_host_ui::{keys, Browser, Connected, Model};
use artemis_library::{Host, HostLibrary};
use artemis_settings::{ProfileStore, Settings};

fn fr() -> Catalog {
    Catalog::new("fr", "en-US").unwrap()
}

#[test]
fn names_that_match_controls_survive_search_prompts_and_console() {
    let c = fr();
    let mut hosts = HostLibrary::default();
    hosts
        .upsert(Host {
            hostname: "Connect".into(),
            address: "pc.local".into(),
            ..Default::default()
        })
        .unwrap();
    hosts
        .upsert(Host {
            hostname: "Stream profile  Back".into(),
            address: "pc2.local".into(),
            ..Default::default()
        })
        .unwrap();
    let profiles = ProfileStore::default();
    let mut info = parse_server_info(include_str!("../../../host/tests/server.xml")).unwrap();
    info.current_game = 0;
    let apps: Vec<_> = [
        "Back",
        "Load more apps",
        "Profile  Global settings",
        "[Resume] Back",
    ]
    .into_iter()
    .enumerate()
    .map(|(i, name)| App {
        id: i as i32 + 1,
        name: name.into(),
        uuid: String::new(),
        server_order: i,
    })
    .collect();
    let m = Model {
        hosts: &hosts,
        profiles: &profiles,
        apps: Some(Connected {
            apps: &apps,
            identity: None,
            info: &info,
            address: "pc.local",
        }),
        wol: None,
        show_web_config: true,
    };
    let mut b = Browser::default();
    let mut page = b.display(m, "");
    host(&c, &b, m, &mut page);
    assert_eq!(page.rows[0].label, "Connect");
    assert_eq!(page.tabs[0], "Hôtes enregistrés");
    assert!(host_console(&c, &b, m, true).contains("Hotes enregistres"));
    assert!(host_console(&c, &b, m, false).contains("Stream profile  Back"));
    b.connected(0);
    let mut page = b.display(m, "");
    host(&c, &b, m, &mut page);
    assert!(page.title.contains("Connect"));
    assert!(page.rows[0].label.starts_with("Profil  "));
    for app in &apps {
        assert!(page.rows.iter().any(|r| r.label == app.name));
    }
    let raw = host_console(&c, &b, m, false);
    assert!(raw.contains("[Resume] Back"));
    assert!(raw.contains("Paramètres de l’hôte"));
    assert_eq!(raw.lines().count(), b.render(m).lines().count());
    b.search("Back");
    let mut page = b.display(m, "");
    host(&c, &b, m, &mut page);
    assert!(page.title.ends_with("Chercher  Back"));
    b.input(keys::A, m);
    let mut page = b.display(m, "");
    host(&c, &b, m, &mut page);
    let prompt = page.confirmation.unwrap();
    assert!(prompt.message.ends_with("\nBack"));
    assert_eq!(prompt.cancel, "B  Annuler");
    assert_eq!(prompt.accept, format!("A  {}", c.get("common/confirm")));
    assert!(host_console(&c, &b, m, false).contains(" Back"));
}

#[test]
fn profile_picker_and_text_values_are_never_translated() {
    let c = fr();
    let mut page = Page::rows(
        "Video / Stream Encryption",
        ["Stream Encryption", "Check for Updates"],
    );
    page.rows[0].detail = "Back".into();
    page.rows[0].percent = Some(12);
    page.selected = 1;
    settings(&c, &mut page);
    assert_eq!(page.rows[0].label, "Stream Encryption");
    page.tabs = vec!["Video".into(), "Developer Options".into()];
    let raw = "Video / Stream Encryption  (1/2)\n> Stream Encryption  Back\nB Annuler";
    assert!(settings_console(&c, &page, raw, false).contains("> Chiffrement du flux  Back"));
    settings(&c, &mut page);
    assert_eq!(page.rows[0].detail, "Back");
    assert_eq!(page.rows[0].percent, Some(12));
    assert_eq!(page.selected, 1);
    assert_eq!(page.tabs[1], "Options de développement");
    assert_eq!(page.rows[1].label, "Rechercher des mises à jour");
}

#[test]
fn overlay_preserves_command_names_and_swapped_buttons() {
    let c = fr();
    let mut server = parse_server_info(include_str!("../../../host/tests/server.xml")).unwrap();
    server.kind = artemis_host::HostKind::Apollo;
    server.server_commands = vec!["Back".into(), "Keyboard".into()];
    server.permission = Some(u32::MAX);
    let settings = Settings::default();
    let mut model = Overlay::new(
        &settings,
        settings.stream.clone(),
        &server,
        Default::default(),
    );
    model.show(OverlayPage::Quick);
    let mut page = Page::rows("Quick Actions", ["Show keyboard", "Volume", "Disconnect"]);
    page.footer = "A Back   B Select   L/R Tabs".into();
    overlay(&c, &model, &mut page);
    assert_eq!(page.rows[0].label, c.get("artemis/overlay/show_keyboard"));
    assert_eq!(
        page.footer,
        format!("A {}   B Sélectionner   L/R Onglets", c.get("hints/back"))
    );
    model.activate(artemis_overlay::Action::Open(OverlayPage::Shortcuts));
    model.activate(artemis_overlay::Action::Open(OverlayPage::Commands));
    assert_eq!(model.page(), OverlayPage::Commands);
    let mut page = Page::rows("Server commands", model.rows().into_iter().map(|r| r.title));
    overlay(&c, &model, &mut page);
    assert_eq!(page.rows[0].label, "Back");
    assert_eq!(page.rows[1].label, "Keyboard");
}

fn localized_rows(c: &Catalog, model: &Overlay, title: &str) -> Page {
    let mut page = Page::rows(
        title,
        model.rows().into_iter().map(|row| artemis_display::Row {
            label: row.title,
            detail: row.detail,
            disabled: !row.enabled,
            ..Default::default()
        }),
    );
    overlay(c, model, &mut page);
    page
}

#[test]
fn quick_and_more_use_the_selected_catalog_and_keep_command_feedback_separate() {
    use artemis_overlay::{Action, Effect};
    let mut host = parse_server_info(include_str!("../../../host/tests/server.xml")).unwrap();
    host.kind = artemis_host::HostKind::Apollo;
    host.server_commands = [
        "Restart server",
        "Reset display",
        "Sent",
        "Send failed",
        "Back",
        "Unnamed command",
        "",
    ]
    .map(String::from)
    .to_vec();
    host.permission = Some(u32::MAX);
    let settings = Settings::default();
    for (code, _) in &artemis_locale::APP_LOCALES[2..] {
        let c = Catalog::new(code, "").unwrap();
        let mut model = Overlay::new(
            &settings,
            settings.stream.clone(),
            &host,
            Default::default(),
        );
        let page = localized_rows(&c, &model, "Quick Actions");
        assert_ne!(page.title, "Quick Actions", "{code}");
        let keyboard = if *code == "fr" {
            "artemis/overlay/show_keyboard"
        } else {
            "mouse_input/keyboard"
        };
        assert_eq!(page.rows[6].label, c.frontend("Disconnect"));
        assert_eq!(page.rows[1].label, c.get("artemis/overlay/touch_controls"));
        let mouse = c.frontend("Mouse mode");
        assert_ne!(mouse, "Mouse mode", "{code}");
        assert_eq!(page.rows[4].label, mouse);
        assert_eq!(page.rows[0].label, c.get(keyboard));
        assert_eq!(page.rows[3].label, c.get("streaming/volume"));
        assert_eq!(
            page.rows[2].label,
            c.get("artemis/overlay/shortcut/close_window")
        );
        assert_ne!(page.rows[5].label, "Host shortcuts", "{code}");
        assert_ne!(
            page.rows[5].detail, "Send keyboard shortcuts to the host",
            "{code}"
        );
        model.activate(Action::Open(OverlayPage::Shortcuts));
        let page = localized_rows(&c, &model, "Host shortcuts");
        let commands = page.rows.last().unwrap();
        assert_ne!(commands.label, "Server commands", "{code}");
        assert_ne!(
            commands.detail, "Run a command advertised by the server",
            "{code}"
        );
        model.activate(Action::Open(OverlayPage::Commands));
        let page = localized_rows(&c, &model, "Server commands");
        for (row, name) in page.rows.iter().zip(&host.server_commands) {
            if name.is_empty() {
                assert!(row.disabled);
                assert_eq!(row.label, c.frontend("Unnamed command"));
            } else {
                assert_eq!(&row.label, name, "{code}");
            }
        }
        // The host's own names never change, but the local status does.
        for (index, status) in ["Sent", "Send failed"].into_iter().enumerate() {
            let action = model.rows()[index].action;
            let effect = Effect::ServerCommand(index as u8);
            assert_eq!(model.activate(action), [effect]);
            model.report(effect, index == 0);
            let page = localized_rows(&c, &model, "Host shortcuts");
            let detail = &page.rows.last().unwrap().detail;
            assert_eq!(detail, c.frontend(status));
            assert_ne!(detail, status, "{code}");
            model.activate(Action::Open(OverlayPage::Commands));
        }
        model.back();
        model.back();
        model.select_tab(OverlayPage::Performance);
        model.dashboard_details = Some(vec![]);
        for status in ["Watching", "Checking", "Delay detected", "Delay cleared"]
            .into_iter()
            .chain(["Waiting to retry", "Unavailable"])
        {
            model.recovery = Some(status);
            let page = localized_rows(&c, &model, "Performance");
            for (row, source) in page.rows.iter().zip(model.rows()) {
                assert_ne!(row.label, source.title, "{code}");
            }
            assert_ne!(page.rows[3].detail, status, "{code}");
            model.recovery_omitted = Some(1234);
            let page = localized_rows(&c, &model, "Performance");
            assert_ne!(c.frontend("Skipped"), "Skipped", "{code}");
            assert_eq!(
                page.rows[3].detail,
                format!("{} · {} 1234", c.frontend(status), c.frontend("Skipped"))
            );
            model.recovery_omitted = None;
        }
        model.activate(Action::Open(OverlayPage::Benchmark));
        assert_ne!(
            localized_rows(&c, &model, "Test my stream").title,
            "Test my stream"
        );
    }
}

#[test]
fn shortcut_labels_follow_the_host_os() {
    use artemis_overlay::Action;
    use artemis_settings::HostDeviceOs::{Linux, MacOs, Windows};
    let host = parse_server_info(include_str!("../../../host/tests/server.xml")).unwrap();
    for (code, _) in &artemis_locale::APP_LOCALES[2..] {
        let c = Catalog::new(code, "").unwrap();
        for os in [Windows, MacOs, Linux] {
            let mut settings = Settings::default();
            settings.global.host_device_os = os;
            let mut model = Overlay::new(
                &settings,
                settings.stream.clone(),
                &host,
                Default::default(),
            );
            model.activate(Action::Open(OverlayPage::Shortcuts));
            let page = localized_rows(&c, &model, "Host shortcuts");
            for (row, source) in page.rows.iter().zip(model.rows()) {
                let Action::Shortcut(shortcut) = source.action else {
                    continue;
                };
                let id = match (os, shortcut.id) {
                    (_, "switch_window") => {
                        assert_eq!(
                            row.detail,
                            if os == MacOs {
                                "Command+Tab"
                            } else {
                                "Alt+Tab"
                            }
                        );
                        continue;
                    }
                    (Windows, "meta") => "meta_windows",
                    (Linux, "meta") => "meta_linux",
                    (MacOs, "meta") => "meta_macos",
                    (MacOs, "task_manager") => "task_manager_macos",
                    (MacOs, "desktop") => {
                        assert_ne!(row.label, "Hide application");
                        assert_ne!(row.label, c.get("artemis/overlay/shortcut/desktop"));
                        continue;
                    }
                    (_, id) => id,
                };
                assert_eq!(
                    row.label,
                    c.get(&format!("artemis/overlay/shortcut/{id}")),
                    "{code}"
                );
            }
        }
    }
}

#[test]
fn language_picker_keeps_the_selected_native_name_and_button_swaps() {
    let host = parse_server_info(include_str!("../../../host/tests/server.xml")).unwrap();
    let settings = Settings::default();
    let mut model = Overlay::new(
        &settings,
        settings.stream.clone(),
        &host,
        Default::default(),
    );
    model.activate(artemis_overlay::Action::Open(OverlayPage::Keyboard));
    assert_eq!(model.page(), OverlayPage::Keyboard);
    for (code, _) in &artemis_locale::APP_LOCALES[2..] {
        let c = Catalog::new(code, "").unwrap();
        let mut picker = Page::rows("Keyboard language", artemis_locale::KEYBOARD_LOCALES);
        picker.selected = 5;
        picker.footer = "A Back    B Select".into();
        overlay(&c, &model, &mut picker);
        assert_eq!(picker.title, c.get("settings/select_language"));
        assert_eq!(picker.selected, 5);
        assert_eq!(
            picker.footer,
            format!("A {}    B {}", c.get("hints/back"), c.frontend("Select"))
        );
        for (row, name) in picker.rows.iter().zip(artemis_locale::KEYBOARD_LOCALES) {
            assert_eq!(row.label, name);
        }
        let hints = hints(&c, "Y Delete    X Space    + Language    ZL Type");
        assert!(hints.contains(c.get("settings/select_language")), "{code}");
        assert!(
            hints.starts_with("Y ")
                && hints.contains("    X ")
                && hints.contains("    + ")
                && hints.contains("    ZL ")
        );
    }
}

#[test]
fn cancellable_browser_status_uses_one_localized_back_action() {
    let hosts = HostLibrary::default();
    let profiles = ProfileStore::default();
    let model = Model {
        hosts: &hosts,
        profiles: &profiles,
        apps: None,
        wol: None,
        show_web_config: true,
    };
    let mut b = Browser::default();
    b.discovered(Vec::new());
    for (code, _) in artemis_locale::APP_LOCALES {
        let c = Catalog::new(code, "en-US").unwrap();
        for task in [
            "Discovering hosts...",
            "Checking host...",
            "Checking the running app...",
            "Verifying host certificate...",
            "Sending wake packets...",
            "Loading applications...",
            "Testing address...",
            "Waiting for remote access...",
            "Waiting for Wi-Fi...",
            "Waiting for VPN...",
            "Waiting for Aria Link...",
            "Host unavailable. Retrying...",
        ] {
            let mut page = b.display(model, &format!("{task}    B  Cancel"));
            host(&c, &b, model, &mut page);
            assert!(page.footer_status);
            assert_eq!(
                page.footer,
                format!("B  {}       {}", c.frontend("Cancel"), c.frontend(task)),
                "{code}"
            );
            assert_eq!(page.hit_test(60, 668), Some(artemis_display::Action::Back));
        }
        let mut page = b.display(model, "Host unavailable.    Y  Retry    B  Cancel");
        host(&c, &b, model, &mut page);
        assert!(!page.footer_status, "both keys draw as glyphs");
        assert_eq!(
            page.footer,
            format!(
                "B  {}       Y  {}       {}",
                c.frontend("Cancel"),
                c.frontend("Retry"),
                c.frontend("Host unavailable.")
            ),
            "{code}"
        );
        let mut page = b.display(model, "Connecting to My PC...    B  Cancel");
        host(&c, &b, model, &mut page);
        assert_eq!(
            page.footer,
            format!(
                "B  {}       {}",
                c.frontend("Cancel"),
                c.frontend("Connecting to {host}...")
                    .replace("{host}", "My PC")
            ),
            "{code}"
        );
        assert!(page.footer.contains("My PC"), "{code}: {}", page.footer);
        if c.code() != "en-US" {
            assert!(
                !page.footer.contains("Connecting to "),
                "{code}: {}",
                page.footer
            );
        }
        let mut page = b.display(model, "Another app is running. Press - to quit it first.");
        host(&c, &b, model, &mut page);
        assert!(page.footer.contains('\u{e0f0}'), "{code}: {}", page.footer);
        assert!(!page.footer.contains(" - "), "{code}: {}", page.footer);
        assert!(
            status(&c, "Another app is running. Press - to quit it first.").contains(" - "),
            "{code}"
        );
    }
    for message in ["Loading applications...", "server: A  Name    B  Cancel"] {
        let mut page = b.display(model, message);
        host(&fr(), &b, model, &mut page);
        assert_eq!(
            page.footer,
            format!("B  {}       {message}", fr().frontend("Back"))
        );
    }
}

#[test]
fn pairing_digits_and_unknown_status_are_preserved() {
    for (code, _) in artemis_locale::APP_LOCALES {
        let catalog = Catalog::new(code, "en-US").unwrap();
        let message = status(&catalog, "Enter 0007 on the host.    B  Cancel");
        assert!(message.contains("0007") && message.contains("    B  "));
        assert!(!message.contains('\n'));
        assert_eq!(
            status(&catalog, "server: Back    X  Refresh"),
            "server: Back    X  Refresh"
        );
        let console = console_status(&catalog, "Enter 0007 on the host.    B  Cancel", true);
        assert!(console.is_ascii() && console.contains("0007") && console.contains("    B  "));
    }
}

#[test]
fn pan_pages_translate_their_text_but_not_the_step_labels() {
    use artemis_overlay::Action;
    let host = parse_server_info(include_str!("../../../host/tests/server.xml")).unwrap();
    let settings = Settings::default();
    let mut model = Overlay::new(
        &settings,
        settings.stream.clone(),
        &host,
        Default::default(),
    );
    model.select_tab(OverlayPage::Display);
    model.activate(Action::Open(OverlayPage::ZoomOptions));
    model.activate(Action::PanY);
    for (code, _) in &artemis_locale::APP_LOCALES[2..] {
        let c = Catalog::new(code, "").unwrap();
        let page = localized_rows(&c, &model, "Vertical pan");
        assert_ne!(page.title, "Vertical pan", "{code}");
        for (row, source) in page.rows.iter().zip(model.rows()) {
            assert_eq!(row.label == source.title, source.button.is_some(), "{code}");
        }
    }
}
