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
    let mut page = Page::rows("Quick Actions", ["Show keyboard", "Volume", "More"]);
    page.footer = "A Back   B Select   L/R Tabs".into();
    overlay(&c, &model, &mut page);
    assert_eq!(page.rows[0].label, c.get("artemis/overlay/show_keyboard"));
    assert_eq!(
        page.footer,
        format!("A {}   B Sélectionner   L/R Onglets", c.get("hints/back"))
    );
    model.activate(artemis_overlay::Action::Open(OverlayPage::More));
    model.activate(artemis_overlay::Action::Open(OverlayPage::Commands));
    assert_eq!(model.page(), OverlayPage::Commands);
    let mut page = Page::rows("Server commands", model.rows().into_iter().map(|r| r.title));
    overlay(&c, &model, &mut page);
    assert_eq!(page.rows[0].label, "Back");
    assert_eq!(page.rows[1].label, "Keyboard");
    assert_eq!(page.rows[2].label, c.get("hints/back"));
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
