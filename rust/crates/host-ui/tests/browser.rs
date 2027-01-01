//! Reference flows from host_tab.cpp, app_list_view.cpp and app_cell.cpp.
use artemis_discovery::{
    wol::{WakeOnLanOverride, WakeOnLanOverridesStore},
    DiscoveryCandidate,
};
use artemis_host::{parse_server_info, App, HostKind, ServerInfo};
use artemis_host_ui::{keys::*, *};
use artemis_library::{Host, HostLibrary};
use artemis_settings::ProfileStore;

struct Fixture {
    hosts: HostLibrary,
    profiles: ProfileStore,
    apps: Vec<App>,
    info: ServerInfo,
    wol: WakeOnLanOverridesStore,
}
impl Fixture {
    fn new() -> Self {
        let mut hosts = HostLibrary::default();
        hosts.upsert(Host {
            hostname: "Home\x1b[H".into(),
            address: "pc.local".into(),
            ..Default::default()
        });
        hosts.upsert(Host {
            hostname: "Studio".into(),
            address: "studio".into(),
            mac: "00:11:22:33:44:55".into(),
            ..Default::default()
        });
        let info = parse_server_info(include_str!("../../host/tests/server.xml")).unwrap();
        let apps = (1..=32)
            .map(|id| App {
                id,
                name: format!("Title {id:02}"),
                uuid: String::new(),
                server_order: id as usize,
            })
            .collect();
        Self {
            hosts,
            profiles: ProfileStore::default(),
            apps,
            info,
            wol: WakeOnLanOverridesStore::default(),
        }
    }
    fn model(&self) -> Model<'_> {
        Model {
            hosts: &self.hosts,
            profiles: &self.profiles,
            wol: Some(&self.wol),
            apps: Some(Connected {
                info: &self.info,
                identity: None,
                apps: &self.apps,
                address: "pc.local:49000",
            }),
            show_web_config: true,
        }
    }
}

fn pad(ui: &mut Browser, keys: u64, model: Model<'_>) -> Option<Effect> {
    let mut page = ui.display(model, "");
    ui.controller(keys, model, &mut page)
}

#[test]
fn switch_main_tabs_route_hosts_and_settings_by_index_not_text() {
    use artemis_display::Action;
    let mut f = Fixture::new();
    let mut browser = Browser::default();
    for (mesh, usb, developer) in (0..8).map(|i| (i & 1 != 0, i & 2 != 0, i & 4 != 0)) {
        let m = Model {
            apps: None,
            ..f.model()
        };
        browser.saved(0);
        if developer {
            browser.prepare_switch_with_options(m, mesh, usb, true);
        } else {
            browser.prepare_switch_with_usb(m, mesh, usb);
        }
        let screen = browser.display(m, "");
        let mut labels = vec!["Home[H", "Studio", "Add host"];
        if usb {
            labels.push("Aria Link");
        }
        if mesh {
            labels.push("Mesh Network");
        }
        labels.extend([
            "Video & Performance",
            "Controls & Input",
            "Advanced",
            "General",
        ]);
        if developer {
            labels.push("Developer Options");
        }
        labels.push("About");
        assert_eq!(screen.tabs, labels);
        assert_eq!(screen.sidebar_separator, Some(2));
        assert_eq!(screen.tab, 0);
        assert_eq!(screen.rows[0].detail, "pc.local");
        assert_eq!(pad(&mut browser, A, m), Some(Effect::Connect(0)));
        for key in [LEFT, DOWN, X, Y] {
            assert_eq!(pad(&mut browser, key, m), None);
        }
        assert_eq!(browser.tab_focus(), Some(1));
        assert_eq!(pad(&mut browser, RIGHT, m), Some(Effect::InspectHost(1)));
        assert_eq!(browser.display(m, "").rows[0].detail, "studio");
        assert_eq!(pad(&mut browser, A, m), Some(Effect::Connect(1)));
        assert_eq!(browser.touch(Action::Tab(2), m), None);
        assert_eq!(browser.page(), Page::Discovery);
        assert_eq!(browser.add_controls(), 2);
        assert_eq!(browser.touch(Action::Activate(0), m), Some(Effect::AddHost));
        assert_eq!(
            browser.touch(Action::Activate(1), m),
            Some(Effect::Discover)
        );
        assert_eq!(browser.switch_aria_link_tab(), usb.then_some(3));
        if usb {
            assert_eq!(browser.touch(Action::Tab(3), m), Some(Effect::AriaLink));
        }
        let settings = 3 + usize::from(usb)..screen.tabs.len() - 1;
        assert_eq!(browser.switch_settings_tabs(), Some(settings.clone()));
        let mut expected = if mesh {
            vec![4, 0, 1, 2, 3]
        } else {
            vec![0, 1, 2, 3]
        };
        if developer {
            expected.push(4 + usize::from(mesh));
        }
        assert_eq!(browser.switch_settings_order(), expected);
        for (index, form) in settings.zip(expected) {
            assert_eq!(
                browser.touch(Action::Tab(index), m),
                Some(Effect::SettingsTab(form))
            );
        }
        assert_eq!(
            browser.touch(Action::Tab(screen.tabs.len() - 1), m),
            Some(Effect::About)
        );
        assert_eq!(pad(&mut browser, B, m), None);
        assert_eq!(pad(&mut browser, B, m), Some(Effect::Exit));
    }
    let host = f.hosts.list()[1].clone();
    assert!(f.hosts.set_favorite(&host, &f.apps[0], true));
    let m = Model {
        apps: None,
        ..f.model()
    };
    // The old Add slot now points at another host. Reject the stale tap.
    assert_eq!(browser.touch(Action::Tab(2), m), None);
    assert_eq!(browser.page(), Page::Discovery);
    browser.prepare_switch(m, true);
    let page = browser.display(m, "");
    assert_eq!(page.tabs[0], "Favorites");
    assert_eq!(page.tab, 3);
    browser.touch(Action::Tab(0), m);
    assert_eq!(browser.page(), Page::Favorites);
    assert!(f.hosts.set_favorite(&host, &f.apps[0], false));
    let m = Model {
        apps: None,
        ..f.model()
    };
    browser.prepare_switch(m, true);
    assert_eq!(browser.page(), Page::HostOptions);
    assert_eq!(browser.display(m, "").tabs[0], "Home[H");
}

#[test]
fn leaving_add_host_drops_discovery_data_before_returning_on_another_network() {
    use artemis_display::Action;
    let f = Fixture::new();
    let m = Model {
        apps: None,
        ..f.model()
    };
    let mut browser = Browser::default();
    browser.discovered_with_subnets(
        vec![DiscoveryCandidate::direct("192.0.2.10")],
        vec![Subnet {
            cidr: "10.0.0.0/8".into(),
            via: "Router".into(),
            peer_id: "device".into(),
            input_prefix: "10.".into(),
        }],
    );
    browser.prepare_switch(m, true);
    let page = browser.display(m, "");
    assert_eq!(page.rows.len(), 4);
    for prefix in ["Tailscale", "LAN"] {
        assert!(page.rows.iter().any(|row| row.label.starts_with(prefix)));
    }
    assert_eq!(
        browser.touch(Action::Tab(0), m),
        Some(Effect::InspectHost(0))
    );
    assert_eq!(browser.touch(Action::Tab(2), m), None);
    assert_eq!(browser.display(m, "").rows.len(), 2);
    assert_eq!(browser.touch(Action::Activate(2), m), None);
    assert_eq!(browser.touch(Action::Activate(3), m), None);
}

#[test]
fn first_run_switch_controls_keep_manual_add_and_import_out_of_discovery_indices() {
    use artemis_display::Action;
    let mut f = Fixture::new();
    f.hosts = HostLibrary::default();
    let m = Model {
        apps: None,
        ..f.model()
    };
    let mut browser = Browser::default();
    browser.prepare_switch(m, false);
    let page = browser.display(m, "");
    assert_eq!(page.tabs[0], "Add host");
    assert_eq!(page.rows.len(), 3);
    assert_eq!(pad(&mut browser, A, m), Some(Effect::AddHost));
    assert_eq!(pad(&mut browser, Y, m), Some(Effect::Discover));
    let candidate = DiscoveryCandidate::direct("192.0.2.10");
    browser.discovered(vec![candidate.clone()]);
    browser.prepare_switch(m, false);
    assert_eq!(
        browser.touch(Action::Activate(3), m),
        Some(Effect::SaveCandidate(candidate))
    );
    assert_eq!(browser.touch(Action::Activate(2), m), None);
    assert_eq!(browser.page(), Page::ImportSettings);
    assert_eq!(browser.add_controls(), 0);
    assert_eq!(pad(&mut browser, B, m), None);
    browser.prepare_switch(m, false);
    assert_eq!(browser.page(), Page::ImportSettings);
    assert_eq!(browser.tab_focus(), Some(0));
    assert_eq!(pad(&mut browser, B, m), None);
    browser.prepare_switch(m, false);
    assert_eq!(browser.page(), Page::Discovery);
}

#[test]
fn switch_root_swipes_reveal_all_tabs_without_activating_them() {
    use artemis_display::{Action, Touch};
    let mut f = Fixture::new();
    for i in 0..16 {
        f.hosts.upsert(Host {
            address: format!("pc{i}.local"),
            ..Default::default()
        });
    }
    let m = Model {
        apps: None,
        ..f.model()
    };
    let mut ui = Browser::default();
    ui.prepare_switch(m, false);
    let mut page = ui.display(m, "");
    let last = page.tabs.len() - 1;
    let mut swipe = |page: &mut artemis_display::Page, from, to| {
        let mut finger = Touch::default();
        assert_eq!(finger.sample(page, Some((80, from))), None);
        assert_eq!(finger.sample(page, Some((80, to))), None);
        if let Some(action) = finger.sample(page, None) {
            assert_eq!(ui.touch(action, m), None);
        }
        assert_eq!((ui.host_index(), ui.page()), (0, Page::HostOptions));
        *page = ui.display(m, "");
        assert_eq!(page.tab, 0);
        assert!(page.tab_focus.is_some());
    };
    for _ in 0..5 {
        swipe(&mut page, 590, 125);
    }
    assert_eq!(page.tab_bottom, Some(last));
    assert_eq!(page.hit_test(80, 590), Some(Action::Tab(last)));
    for _ in 0..5 {
        swipe(&mut page, 125, 590);
    }
    assert_eq!(page.hit_test(80, 125), Some(Action::Tab(0)));
    assert_eq!(
        ui.touch(page.hit_test(80, 195).unwrap(), m),
        Some(Effect::InspectHost(1))
    );
    assert_eq!(ui.tab_focus(), None);
    assert_eq!(ui.touch(Action::Back, m), None);
    assert_eq!(ui.tab_focus(), Some(1));
    let mut page = ui.display(m, "");
    let mut finger = Touch::default();
    finger.sample(&mut page, Some((80, 590)));
    finger.sample(&mut page, Some((80, 125)));
    let action = finger.sample(&mut page, None).unwrap();
    assert_eq!(ui.touch(action, m), None);
    let page = ui.display(m, "");
    assert_eq!(page.tab_focus, Some(1));
    assert_ne!(page.hit_test(80, 195), Some(Action::Tab(1)));
    assert_eq!(pad(&mut ui, A, m), None);
    assert_eq!(ui.display(m, "").hit_test(80, 125), Some(Action::Tab(1)));
    assert_eq!(ui.touch(Action::Back, m), Some(Effect::Exit));
}

#[test]
fn selecting_a_visible_host_keeps_the_same_sidebar_rows_under_the_finger() {
    use artemis_display::{Action, Touch};
    let mut f = Fixture::new();
    for i in 0..12 {
        f.hosts.upsert(Host {
            address: format!("pc{i}.local"),
            ..Default::default()
        });
    }
    let m = Model {
        apps: None,
        ..f.model()
    };
    let mut ui = Browser::default();
    ui.prepare_switch(m, false);
    let mut page = ui.display(m, "");
    let mut finger = Touch::default();
    finger.sample(&mut page, Some((120, 490)));
    finger.sample(&mut page, Some((120, 140)));
    let swipe = finger.sample(&mut page, None).unwrap();
    assert_eq!(swipe, Action::ScrollTabs(11));
    ui.touch(swipe, m);
    for (y, host) in [(210, 6), (140, 5), (560, 11)] {
        let mut page = ui.display(m, "");
        finger.sample(&mut page, Some((120, y)));
        let tap = finger.sample(&mut page, None).unwrap();
        assert_eq!(ui.touch(tap, m), Some(Effect::InspectHost(host)));
        let page = ui.display(m, "");
        assert_eq!((page.tab, page.tab_focus), (host, None));
        assert_eq!(page.hit_test(120, 140), Some(Action::Tab(5)));
        assert_eq!(page.hit_test(120, 560), Some(Action::Tab(11)));
    }
    assert_eq!(pad(&mut ui, R, m), Some(Effect::InspectHost(12)));
    assert_eq!(ui.display(m, "").hit_test(120, 560), Some(Action::Tab(12)));
    for key in [B, UP] {
        assert_eq!(pad(&mut ui, key, m), None);
    }
    assert_eq!(pad(&mut ui, A, m), Some(Effect::InspectHost(11)));
    assert_eq!(ui.display(m, "").hit_test(120, 560), Some(Action::Tab(12)));
}

#[test]
fn sidebar_accepts_sticks_and_shoulders_and_never_runs_actions_on_focus() {
    use artemis_display::Action;
    let mut f = Fixture::new();
    let m = Model {
        apps: None,
        ..f.model()
    };
    let mut ui = Browser::default();
    assert_eq!(pad(&mut ui, DOWN, m), None);
    assert_eq!(ui.host_index(), 1);
    assert_eq!(pad(&mut ui, LEFT << 4, m), None);
    assert_eq!(ui.tab_focus(), Some(0));
    assert_eq!(pad(&mut ui, DOWN << 8, m), None);
    assert_eq!(ui.tab_focus(), Some(1));
    assert_eq!(pad(&mut ui, A, m), Some(Effect::AddHost));
    assert_eq!(ui.tab_focus(), None);
    for key in [B, L, UP, L] {
        assert_eq!(pad(&mut ui, key, m), None);
    }
    assert_eq!(ui.tab_focus(), Some(5));
    assert_eq!(pad(&mut ui, A, m), Some(Effect::Settings));
    for key in [LEFT, R, R, R, R, RIGHT] {
        assert_eq!(pad(&mut ui, key, m), None);
    }
    assert_eq!(ui.tab_focus(), None);
    assert_eq!(pad(&mut ui, A, m), Some(Effect::Connect(1)));
    assert_eq!(pad(&mut ui, LEFT, m), None);
    assert_eq!(ui.touch(Action::Focus(0), m), None);
    assert_eq!(ui.tab_focus(), None);
    assert_eq!(pad(&mut ui, A, m), Some(Effect::Connect(0)));
    assert_eq!(pad(&mut ui, B, m), None);
    assert_eq!(pad(&mut ui, B, m), Some(Effect::Exit));

    f.hosts = HostLibrary::default();
    let empty = Model {
        apps: None,
        ..f.model()
    };
    assert_eq!(pad(&mut ui, DOWN, empty), None);
    assert_eq!(ui.tab_focus(), Some(1));
    assert_eq!(pad(&mut ui, A, empty), Some(Effect::AddHost));
}

#[test]
fn apps_grid_left_edge_yields_to_sidebar_and_modal_back_keeps_the_session() {
    let f = Fixture::new();
    let m = f.model();
    let mut ui = Browser::default();
    ui.connected(0);
    assert_eq!(pad(&mut ui, ZL, m), Some(Effect::Search));
    // L and R switch the connected tabs, and never open an action.
    for (key, page) in [
        (R, Page::HostSettings),
        (R, Page::Applications),
        (L, Page::HostSettings),
        (L, Page::Applications),
    ] {
        assert_eq!(pad(&mut ui, key, m), None);
        assert_eq!(ui.page(), page);
    }
    for (key, selected) in [(RIGHT, 2), (LEFT << 8, 1)] {
        assert_eq!(pad(&mut ui, key, m), None);
        assert_eq!(ui.display(m, "").selected, selected);
        assert_eq!(ui.tab_focus(), None);
    }
    assert_eq!(pad(&mut ui, LEFT, m), None);
    assert_eq!(ui.tab_focus(), Some(0));
    assert_eq!(pad(&mut ui, A, m), None);
    assert_eq!(ui.tab_focus(), None);
    assert_eq!(pad(&mut ui, A, m), None);
    assert!(ui.display(m, "").confirmation.is_some());
    assert_eq!(pad(&mut ui, B, m), None);
    assert_eq!(ui.tab_focus(), None);
    assert!(ui.display(m, "").confirmation.is_none());
    assert_eq!(pad(&mut ui, B, m), None);
    assert_eq!(ui.tab_focus(), Some(0));
    assert_eq!(pad(&mut ui, DOWN, m), None);
    assert_eq!(pad(&mut ui, RIGHT, m), None);
    assert_eq!(ui.page(), Page::HostSettings);
    assert_eq!(pad(&mut ui, B, m), None);
    assert_eq!(ui.tab_focus(), Some(1));
    // Leaving the PC asks first, and B again stays.
    assert_eq!(pad(&mut ui, B, m), None);
    assert!(ui.display(m, "").confirmation.is_some());
    assert_eq!(pad(&mut ui, B, m), None);
    assert!(ui.display(m, "").confirmation.is_none());
    // The prompt closed back onto the app grid.
    assert_eq!(ui.tab_focus(), None);
    assert_eq!(pad(&mut ui, B, m), None);
    assert_eq!(ui.tab_focus(), Some(0));
    assert_eq!(pad(&mut ui, B, m), None);
    assert_eq!(pad(&mut ui, A, m), Some(Effect::Disconnect));
    assert_eq!(ui.page(), Page::Hosts);
}

#[test]
fn a_never_paired_pc_does_not_offer_to_pair_again() {
    let f = Fixture::new();
    let mut ui = Browser::default();
    ui.input(R, f.model());
    let offers = |ui: &mut Browser| {
        ui.display(f.model(), "")
            .rows
            .iter()
            .any(|row| row.label == "Pair again")
    };
    assert_eq!(ui.page(), Page::HostOptions);
    assert!(offers(&mut ui));
    ui.set_unpaired(true);
    assert!(!offers(&mut ui));
}

#[test]
fn favorite_tile_preserves_identity_when_returning_from_sidebar() {
    let mut f = Fixture::new();
    let host = f.hosts.list()[0].clone();
    assert!(f.hosts.set_favorite(&host, &f.apps[0], true));
    let m = Model {
        apps: None,
        ..f.model()
    };
    let mut ui = Browser::default();
    for key in [ZR, LEFT, L, RIGHT] {
        assert_eq!(pad(&mut ui, key, m), None);
    }
    assert_eq!(ui.page(), Page::Favorites);
    assert_eq!(
        pad(&mut ui, Y, m),
        Some(Effect::Favorite {
            host: 0,
            app: App {
                server_order: 0,
                ..f.apps[0].clone()
            },
            on: false,
        })
    );
}

#[test]
fn paired_mac_profile_precedes_address_but_never_replaces_a_saved_mac() {
    let mut f = Fixture::new();
    let address = f.profiles.create("Offline", None);
    let learned = f.profiles.create("Paired", None);
    let key = f.info.mac.clone();
    f.profiles.select_for_host("pc.local", &address);
    let mut ui = Browser::default();
    ui.connected(0);
    assert!(ui.display(f.model(), "").title.contains("Offline"));
    f.profiles.select_for_host(&key, &learned);
    assert!(ui.render(f.model()).contains("Paired"));
    assert!(ui.display(f.model(), "").title.contains("Paired"));
    let offline = Model {
        apps: None,
        ..f.model()
    };
    assert_eq!(offline.profile_key(&f.hosts.list()[0]), "pc.local");
    f.info.paired = false;
    assert_eq!(f.model().profile_key(&f.hosts.list()[0]), "pc.local");
    f.info.paired = true;
    let mut saved = f.hosts.list()[0].clone();
    saved.mac = "12-34-56-78-90-AB".into();
    assert_eq!(f.model().profile_key(&saved), saved.mac);
    assert!(f.model().selected_profile(&saved).is_none());
    assert_eq!(ui.input(A, f.model()), None);
    f.info.mac = "00:00:00:00:00:00".into();
    assert_eq!(ui.input(A, f.model()), None);
    assert!(ui.render(f.model()).contains("changed"));
    for changed in ["", "invalid", "00:00:00:00:00:00", "11:11:11:11:11:11"] {
        f.info.mac = changed.into();
        assert_eq!(f.model().profile_key(&f.hosts.list()[0]), "pc.local");
        assert!(ui.display(f.model(), "").title.contains("Offline"));
    }
}

#[test]
fn launch_and_discovery_buttons_preserve_the_original_route() {
    let f = Fixture::new();
    let m = Model {
        apps: None,
        ..f.model()
    };
    let mut ui = Browser::default();
    assert_eq!(ui.input(X, m), Some(Effect::AddHost));
    assert_eq!(ui.input(MINUS, m), Some(Effect::Settings));
    assert_eq!(ui.input(Y, m), Some(Effect::Discover));
    let direct = DiscoveryCandidate::direct("10.0.0.1");
    let remote = DiscoveryCandidate {
        provider_id: "NetBird".into(),
        peer_id: "peer".into(),
        priority: -2,
        display_name: "Desk\n\x1b".into(),
        ..direct.clone()
    };
    ui.discovered(vec![direct.clone(), remote.clone(), remote.clone()]);
    assert!(!ui.render(m).contains('\x1b'));
    assert_eq!(ui.input(A, m), Some(Effect::SaveCandidate(remote)));
    ui.input(DOWN, m);
    assert_eq!(ui.input(A, m), Some(Effect::SaveCandidate(direct)));
    ui.input(B, m);
    assert_eq!(ui.page(), Page::Hosts);
    ui.input(UP, m);
    assert_eq!(ui.input(A, m), Some(Effect::Connect(1)));
    assert_eq!(ui.input(L, m), Some(Effect::Wake(1)));
    ui.saved(0);
    assert_eq!(ui.input(PLUS, m), Some(Effect::Exit));
    assert_eq!(ui.input(u64::MAX, m), Some(Effect::Exit));
}

#[test]
fn host_status_uses_active_address_and_only_focuses_wake_for_an_offline_host() {
    use artemis_display::Action;
    let f = Fixture::new();
    let m = Model {
        apps: None,
        ..f.model()
    };
    let mut ui = Browser::default();
    ui.input(DOWN, m);
    ui.input(R, m);
    assert_eq!(ui.input(ZL, m), Some(Effect::CheckHost(1)));
    assert_eq!(ui.touch(Action::Tab(5), m), Some(Effect::CheckHost(1)));
    ui.checked(m, 1, HostStatus::Offline);
    assert_eq!(ui.display(m, "").rows[1].label, "Addresses");
    assert_eq!(ui.display(m, "").selected, 2);
    assert_eq!(ui.input(A, m), Some(Effect::Wake(1)));
    ui.checked(m, 1, HostStatus::Unverified);
    assert_eq!(ui.display(m, "").selected, 0);
    assert_eq!(ui.input(A, m), Some(Effect::Connect(1)));
    ui.checked(m, 1, HostStatus::Ready("studio.local:52000".into()));
    assert_eq!(ui.display(m, "").rows[0].detail, "studio.local:52000");
    assert!(ui.render(m).contains("studio.local:52000"));
    ui.checked(m, 0, HostStatus::Offline);
    assert_eq!(ui.display(m, "").rows[0].label, "Connect  ·  Ready");
    ui.input(B, m);
    ui.input(UP, m);
    ui.input(R, m);
    ui.checked(m, 0, HostStatus::Offline);
    assert_eq!(ui.display(m, "").selected, 0);
    assert!(!ui.render(m).contains("studio.local"));
    let mut vpn = HostLibrary::default();
    let mut host = f.hosts.list()[1].clone();
    host.endpoints[0]
        .extra
        .insert("provider_id".into(), "netbird".into());
    host.endpoints[0]
        .extra
        .insert("peer_id".into(), "studio".into());
    vpn.upsert(host).unwrap();
    let vpn_model = Model { hosts: &vpn, ..m };
    ui.checked(vpn_model, 0, HostStatus::Offline);
    assert_eq!(ui.display(vpn_model, "").selected, 0);
}

#[test]
fn switch_host_with_vpn_route_has_a_touchable_explicit_check() {
    use artemis_display::{Action, Touch};
    let f = Fixture::new();
    let mut hosts = HostLibrary::default();
    let mut host = f.hosts.list()[1].clone();
    let route = &mut host.endpoints[0].extra;
    route.insert("provider_id".into(), "netbird".into());
    route.insert("peer_id".into(), "studio".into());
    hosts.upsert(host).unwrap();
    let m = Model {
        hosts: &hosts,
        apps: None,
        ..f.model()
    };
    let mut ui = Browser::default();
    ui.prepare_switch(m, false);
    assert_eq!(ui.touch(Action::Tab(0), m), Some(Effect::InspectHost(0)));
    let mut page = ui.display(m, "");
    let index = page
        .rows
        .iter()
        .position(|r| r.label == "Check host")
        .unwrap();
    let mut finger = Touch::default();
    assert_eq!(finger.sample(&mut page, Some((450, 600))), None);
    assert_eq!(finger.sample(&mut page, Some((450, 120))), None);
    let scroll = finger.sample(&mut page, None).unwrap();
    assert_eq!(ui.touch(scroll, m), None);
    let page = ui.display(m, "");
    assert!(page.visible_rows().contains(&index));
    let y = 140 + (index - page.visible_rows().start) * 75;
    assert_eq!(page.hit_test(450, y), Some(Action::Activate(index)));
    assert_eq!(
        ui.touch(page.hit_test(450, y).unwrap(), m),
        Some(Effect::CheckHost(0))
    );
    assert_eq!(pad(&mut ui, ZL, m), Some(Effect::CheckHost(0)));
    assert!(ui.display(m, "").confirmation.is_none());
}

#[test]
fn wake_checks_override_without_rendering_secure_on_secret() {
    let mut f = Fixture::new();
    let mut ui = Browser::default();
    assert_eq!(ui.input(L, f.model()), None);
    assert!(ui.render(f.model()).contains("Open Addresses"));
    f.wol.set(
        "pc.local",
        WakeOnLanOverride {
            mac: "aa:bb:cc:dd:ee:ff".into(),
            secure_on_password: "123456".into(),
            ..Default::default()
        },
    );
    assert_eq!(ui.input(L, f.model()), Some(Effect::Wake(0)));
    assert!(!ui.render(f.model()).contains("123456"));
}

#[test]
fn host_options_require_explicit_pair_and_removal_confirmation() {
    let f = Fixture::new();
    let m = Model {
        apps: None,
        ..f.model()
    };
    let mut ui = Browser::default();
    ui.input(R, m);
    assert_eq!(ui.page(), Page::HostOptions);
    ui.input(DOWN, m);
    ui.input(DOWN, m);
    ui.input(DOWN, m);
    assert_eq!(ui.input(A, m), None);
    assert!(ui.render(m).contains("Pair again"));
    assert_eq!(ui.input(A | B, m), None);
    assert_eq!(ui.input(A, m), None);
    assert_eq!(ui.input(A, m), Some(Effect::Pair(0)));
    ui.input(B, m);
    ui.input(R, m);
    for _ in 0..5 {
        ui.input(DOWN, m);
    }
    assert_eq!(ui.input(A, m), Some(Effect::RenameHost(0)));
    ui.input(DOWN, m);
    ui.input(A, m);
    assert!(ui.render(m).contains("Delete this saved host"));
    assert_eq!(ui.input(A, m), Some(Effect::DeleteHost(0)));
    assert_eq!(ui.page(), Page::Hosts);
}

#[test]
fn identity_import_requires_separate_consent_for_each_source_and_selected_host() {
    use artemis_display::Action;
    let mut f = Fixture::new();
    let mut ui = Browser::default();
    for (index, source, folder) in [
        (0, IdentitySource::Artemis, "Artemis-Switch"),
        (1, IdentitySource::Moonlight, "Moonlight-Switch"),
        (2, IdentitySource::AriaNxRust, "AriaNX-Rust"),
        (3, IdentitySource::ArtemisNx, "Artemis-NX"),
    ] {
        let m = Model {
            apps: None,
            ..f.model()
        };
        ui.saved(1);
        ui.input(R, m);
        // One entry on the host page opens the four sources.
        assert_eq!(ui.display(m, "").rows.len(), 8);
        assert_eq!(ui.touch(Action::Activate(7), m), None);
        assert!(ui.display(m, "").rows[index].label.contains(folder));
        assert_eq!(ui.touch(Action::Activate(index), m), None);
        assert!(ui.render(m).contains(folder));
        let message = ui.display(m, "").confirmation.unwrap().message;
        assert!(
            message.contains(folder) && message.contains("private key") && message.contains("PIN")
        );
        assert_eq!(ui.input(B, m), None);
        assert!(ui.display(m, "").confirmation.is_none());
        assert_eq!(ui.input(A, m), None);
        assert_eq!(
            ui.input(A, m),
            Some(Effect::ImportIdentity { host: 1, source })
        );
    }
    let m = Model {
        apps: None,
        ..f.model()
    };
    ui.saved(0);
    ui.input(R, m);
    ui.input(UP, m); // Import identity
    ui.input(A, m);
    ui.input(UP, m); // Last identity source
    assert_eq!(ui.input(A, m), None);
    let removed = f.hosts.list()[0].clone();
    assert!(f.hosts.remove(&removed));
    let changed = Model {
        apps: None,
        ..f.model()
    };
    assert_eq!(ui.input(A, changed), None);
    assert!(ui.render(changed).contains("changed"));
}

#[test]
fn route_review_requires_fresh_confirmation_for_the_exact_endpoint() {
    use artemis_display::Action;
    let mut f = Fixture::new();
    f.hosts
        .upsert(Host {
            address: "192.0.2.50:51000".into(),
            ..Default::default()
        })
        .unwrap();
    let m = Model {
        apps: None,
        ..f.model()
    };
    let mut ui = Browser::default();
    assert!(!ui.review_route(m, usize::MAX, "WireGuard", true));
    ui.saved(2);
    ui.input(R, m);
    assert!(!ui.render(m).contains("Verify VPN route"));
    assert!(ui.review_route(m, 0, "WireGuard", true));
    assert!(ui
        .display(m, "")
        .confirmation
        .unwrap()
        .message
        .contains("Pair by PIN"));
    assert_eq!(ui.input(B, m), None);
    assert_eq!(ui.touch(Action::Confirm, m), None);
    assert!(ui.review_route(m, 0, "WireGuard", false));
    assert!(ui.render(m).contains("saved certificate"));
    assert_eq!(
        ui.input(A, m),
        Some(Effect::VerifyRoute {
            host: 2,
            endpoint: 0,
            address: "192.0.2.50:51000".into(),
            provider: "WireGuard".into(),
            pair: false
        })
    );
}

#[test]
fn favorites_search_paging_and_apollo_order() {
    let mut f = Fixture::new();
    let mut ui = Browser::default();
    ui.connected(0);
    assert_eq!(ui.page(), Page::Applications);
    assert!(ui.render(f.model()).contains("Stream profile"));
    assert_eq!(ui.input(Y, f.model()), Some(Effect::Refresh(0)));
    assert_eq!(ui.input(ZL, f.model()), Some(Effect::Search));
    ui.search("Title 04");
    assert_eq!(
        ui.input(X, f.model()),
        Some(Effect::Favorite {
            host: 0,
            app: f.apps[3].clone(),
            on: true
        })
    );
    let h = f.hosts.list()[0].clone();
    f.hosts.set_favorite(&h, &f.apps[3], true);
    ui.search("");
    assert!(ui.render(f.model()).contains("> * Title 04"));
    f.info.kind = HostKind::Apollo;
    assert!(ui.render(f.model()).contains("> Title 01"));
    ui.input(UP, f.model());
    ui.input(UP, f.model());
    assert!(ui.render(f.model()).contains("> Load more"));
    ui.input(A, f.model());
    assert!(ui.render(f.model()).contains("> Title 26"));
    ui.search("missing");
    assert!(ui.render(f.model()).contains("No matching apps"));
}

#[test]
fn search_preserves_unicode_spaces_when_filtering_the_grid() {
    let mut f = Fixture::new();
    f.apps[1].name = "\u{3000}Title 02".into();
    let mut ui = Browser::default();
    ui.connected(0);
    ui.search(" \t\u{3000}Title\x0b");
    assert_eq!(ui.query(), "\u{3000}Title");
    assert_eq!(ui.display(f.model(), "").rows.len(), 2); // profile and one match
    assert!(matches!(ui.input(X, f.model()), Some(Effect::Favorite {app, ..}) if app.id == 2));
}

#[test]
fn stale_launch_quit_and_deleted_app_confirmations_are_rejected() {
    let mut f = Fixture::new();
    let mut ui = Browser::default();
    ui.connected(0);
    assert_eq!(ui.input(A, f.model()), None);
    assert!(ui.render(f.model()).contains("Launch Title 01?"));
    f.info.current_game = 2;
    assert_eq!(ui.input(A, f.model()), None);
    assert!(ui.render(f.model()).contains("changed"));
    ui.search("Title 01");
    assert_eq!(ui.input(A, f.model()), None);
    assert!(ui.render(f.model()).contains("Another app"));
    ui.input(MINUS, f.model());
    assert_eq!(ui.input(B, f.model()), None);
    ui.input(MINUS, f.model());
    f.info.current_game = 3;
    assert_eq!(ui.input(A, f.model()), None);
    ui.input(MINUS, f.model());
    assert_eq!(
        ui.input(A, f.model()),
        Some(Effect::Quit { host: 0, app_id: 3 })
    );
    f.info.current_game = 0;
    ui.input(A, f.model());
    f.apps.clear();
    assert_eq!(ui.input(A, f.model()), None);
    assert_eq!(ui.input(B, f.model()), None);
    assert_eq!(ui.input(A, f.model()), Some(Effect::Disconnect));
}

#[test]
fn refreshed_grid_cannot_change_what_the_user_confirmed() {
    use artemis_display::Action;
    // In a manual refresh the prompt can outlive the snapshot used to open it.
    for (key, running) in [(MINUS, 1), (A, 0), (A, 1)] {
        let mut f = Fixture::new();
        f.info.current_game = running;
        let original = f.apps[0].clone();
        let renamed = App {
            name: "Replacement".into(),
            ..original.clone()
        };
        let new_uuid = App {
            uuid: "different".into(),
            ..original.clone()
        };
        for replacement in [
            vec![],
            vec![renamed.clone()],
            vec![new_uuid],
            vec![App {
                id: 99,
                ..original.clone()
            }],
            vec![original.clone(), renamed.clone()],
            vec![original.clone(), original.clone()],
        ] {
            let mut ui = Browser::default();
            ui.connected(0);
            f.apps = vec![original.clone()];
            assert_eq!(ui.input(key, f.model()), None);
            let before = ui.display(f.model(), "").confirmation.unwrap().message;
            assert!(before.contains(&original.name));
            f.apps = replacement;
            assert_eq!(
                ui.display(f.model(), "").confirmation.unwrap().message,
                before
            );
            assert!(ui.render(f.model()).contains(&original.name));
            assert!(!ui.render_console(f.model()).contains(&renamed.name));
            assert_eq!(ui.touch(Action::Confirm, f.model()), None);
            assert!(ui.render(f.model()).contains("changed"));
            assert!(ui.display(f.model(), "").confirmation.is_none());
        }
    }
}

#[test]
fn reorder_alone_preserves_the_selected_app_and_uses_current_server_order() {
    for (key, running) in [(MINUS, 1), (A, 0), (A, 1)] {
        let mut f = Fixture::new();
        f.info.current_game = running;
        f.apps[0].uuid = "same".into();
        let mut ui = Browser::default();
        ui.connected(0);
        assert_eq!(ui.input(key, f.model()), None);
        f.apps.swap(0, 7);
        f.apps[7].server_order = 8;
        f.apps[0].server_order = 1;
        let app = f.apps[7].clone();
        let expected = match key {
            MINUS => Effect::Quit { host: 0, app_id: 1 },
            _ => Effect::Launch(LaunchAction {
                host: 0,
                app,
                resume: running != 0,
                input_only: false,
            }),
        };
        assert_eq!(ui.input(A, f.model()), Some(expected));
    }
}

#[test]
fn unknown_or_ambiguous_running_ids_show_an_error_instead_of_a_prompt() {
    let mut f = Fixture::new();
    let mut ui = Browser::default();
    ui.connected(0);
    f.info.current_game = 99;
    ui.input(MINUS, f.model());
    assert!(ui.display(f.model(), "").confirmation.is_none());
    assert!(ui.render(f.model()).contains("Invalid application ID."));
    f.info.current_game = 1;
    f.apps.push(f.apps[0].clone());
    for key in [MINUS, A] {
        ui.input(key, f.model());
        let page = ui.display(f.model(), "");
        assert!(page.confirmation.is_none());
        assert!(page.footer.contains("Invalid application ID."));
    }
}

#[test]
fn authenticated_app_launch_resume_and_input_only() {
    let mut f = Fixture::new();
    let mut ui = Browser::default();
    f.apps[0].uuid = "8CB5C136-DA67-4F99-B4A1-F9CD35005CF4".into();
    ui.connected(0);
    for resume in [false, true] {
        f.info.current_game = i32::from(resume);
        ui.input(A, f.model());
        assert_eq!(
            ui.input(A, f.model()),
            Some(Effect::Launch(LaunchAction {
                host: 0,
                app: f.apps[0].clone(),
                input_only: true,
                resume
            }))
        );
    }
    ui.input(A, f.model());
    f.info.paired = false;
    assert_eq!(ui.input(A, f.model()), Some(Effect::Disconnect));
}

#[test]
fn profile_picker_and_management_remain_host_scoped() {
    let mut f = Fixture::new();
    let mut ui = Browser::default();
    ui.connected(0);
    let action = |action| Some(Effect::Profile { host: 0, action });
    ui.input(UP, f.model());
    assert_eq!(ui.input(A, f.model()), action(ProfileAction::Pick));
    ui.input(R, f.model());
    assert_eq!(ui.page(), Page::HostSettings);
    assert_eq!(ui.input(Y, f.model()), action(ProfileAction::New));
    assert_eq!(ui.input(X, f.model()), None);
    let id = f.profiles.create("Handheld", None);
    f.profiles.select_for_host("pc.local", &id);
    let m = Model {
        show_web_config: false,
        ..f.model()
    };
    assert!(!ui.render(m).contains("Web configuration"));
    assert!(ui.render(m).contains("Handheld"));
    assert_eq!(ui.input(A, m), action(ProfileAction::Pick));
    assert_eq!(ui.input(Y, m), action(ProfileAction::Edit));
    assert_eq!(ui.input(ZR, m), action(ProfileAction::New));
    assert_eq!(ui.input(ZL, m), action(ProfileAction::Rename));
    ui.input(X, m);
    assert_eq!(ui.input(A, m), action(ProfileAction::Delete));
    ui.input(DOWN, m);
    assert_eq!(ui.input(A, m), Some(Effect::ConnectionTest(0)));
    ui.input(DOWN, m);
    assert_eq!(ui.input(A, m), Some(Effect::Disconnect));
}

#[test]
fn paired_identity_hint_selects_the_web_console_only() {
    let f = Fixture::new();
    let mut m = f.model();
    let hint = artemis_host::HostIdentity {
        kind: HostKind::Punktfunk,
        version: "0.21".into(),
    };
    m.apps.as_mut().unwrap().identity = Some(&hint);
    let mut ui = Browser::default();
    ui.connected(0);
    ui.input(RIGHT, m);
    assert_eq!(
        ui.input(A, m),
        Some(Effect::ShowWebConfig("https://pc.local:47992/".into()))
    );
    assert_ne!(f.info.kind, HostKind::Punktfunk);
}

#[test]
fn usb_session_opens_the_web_console_at_a_network_address() {
    const USB: &str = "usb-aaaaaaaaaaaaaaa1.invalid:48589";
    for network in [true, false] {
        let mut f = Fixture::new();
        let mut host = Host {
            hostname: "Home".into(),
            ..Default::default()
        };
        host.add_endpoint("", USB);
        if network {
            host.add_endpoint("", "192.0.2.7");
        }
        f.hosts = HostLibrary::default();
        f.hosts.upsert(host);
        let mut m = f.model();
        m.apps.as_mut().unwrap().address = USB;
        let mut ui = Browser::default();
        ui.connected(0);
        ui.input(RIGHT, m);
        let effect = ui.input(A, m);
        if network {
            assert!(
                matches!(&effect, Some(Effect::ShowWebConfig(url)) if url.contains("192.0.2.7"))
            );
        } else {
            assert_eq!(effect, None);
            assert!(ui.render(m).contains("network address"));
        }
        assert!(!ui.render(m).contains(".invalid"));
    }
}

#[test]
fn web_config_stays_visible_without_an_external_browser() {
    let mut f = Fixture::new();
    f.info.kind = HostKind::Punktfunk;
    let m = f.model();
    let mut ui = Browser::default();
    ui.connected(0);
    ui.input(RIGHT, m);
    let url = "https://pc.local:47992/";
    assert_eq!(ui.input(A, m), Some(Effect::ShowWebConfig(url.into())));
    assert!(ui.render(m).contains(url));
    assert!(ui.render(m).contains('#'));
    assert!(!ui.render(m).contains('\x1b'));
    assert!(ui.render_console(m).contains("\x1b[47m"));
    assert!(ui.render_console(m).lines().count() < 45);
    let qr = ui.web_config().unwrap();
    let reference = qrcodegen::QrCode::encode_text(url, qrcodegen::QrCodeEcc::Medium).unwrap();
    assert_eq!(qr.size(), reference.size() as usize + 8);
    for y in 0..qr.size() {
        for x in 0..qr.size() {
            let dark = qr
                .runs()
                .iter()
                .any(|r| r.y == y && (r.x..r.x + r.width).contains(&x));
            assert_eq!(dark, reference.get_module(x as i32 - 4, y as i32 - 4));
        }
    }
    ui.input(B, m);
    assert!(ui.web_config().is_none());
    ui.input(B, m);
    assert_eq!(ui.page(), Page::Applications);
}

#[test]
fn retry_web_config_requires_the_displayed_endpoint_and_a_paired_host() {
    let f = Fixture::new();
    let mut ui = Browser::default();
    ui.connected(0);
    let mut m = f.model();
    ui.input(RIGHT, m);
    let open = ui.input(A, m);
    assert!(matches!(open, Some(Effect::ShowWebConfig(_))));
    assert_eq!(ui.input(A, m), open);
    m.apps.as_mut().unwrap().address = "new.local";
    assert_eq!(ui.touch(artemis_display::Action::Activate(0), m), None);
    assert!(ui.web_config().is_none());
    assert!(ui.display(m, "").footer.contains("changed"));
    assert!(matches!(ui.input(A, m), Some(Effect::ShowWebConfig(_))));
    m.apps = None;
    assert_eq!(ui.input(A, m), Some(Effect::Disconnect));
    assert!(ui.web_config().is_none());
}

#[test]
fn url_authority_is_restricted_to_a_host_and_optional_game_port() {
    let url = |s| console_url(s, HostKind::Sunshine);
    for addr in ["::1", "[::1]", "[::1]:47989"] {
        assert_eq!(url(addr).as_deref(), Some("https://[::1]:47990/"));
    }
    for addr in ["2001:0DB8::00AB", "[2001:0DB8::00AB]:50000"] {
        assert_eq!(
            url(addr).as_deref(),
            Some("https://[2001:0DB8::00AB]:47990/")
        );
    }
    for bad in [
        "",
        "[2001:db8::GG]",
        "user@host",
        "a/b",
        "host:65536",
        "server:0",
        "[::1]bad",
        "host#fragment",
        "host\n",
        "https://other",
    ] {
        assert_eq!(url(bad), None);
    }
}

#[test]
fn confirmation_checks_stable_identity_and_game_uuid() {
    let mut f = Fixture::new();
    let mut ui = Browser::default();
    ui.connected(0);
    assert_eq!(
        ui.input(ZR, f.model()),
        Some(Effect::Profile {
            host: 0,
            action: ProfileAction::Manage
        })
    );
    f.info.current_game = 1;
    f.info.current_game_uuid = "first".into();
    f.apps[0].name = "x".repeat(1024);
    ui.input(MINUS, f.model());
    assert!(ui.render(f.model()).contains("Unsaved work"));
    f.info.current_game_uuid = "replacement".into();
    assert_eq!(ui.input(A, f.model()), None);
    ui.input(A, f.model());
    let previous = f.hosts.list()[0].clone();
    f.hosts.remove(&previous);
    assert_eq!(ui.input(A, f.model()), None);
    assert!(ui.render(f.model()).contains("changed"));
}

#[test]
fn empty_host_list_can_scan_and_add_but_cannot_connect() {
    let mut f = Fixture::new();
    f.hosts = HostLibrary::default();
    let mut ui = Browser::default();
    assert_eq!(ui.input(A, f.model()), None);
    assert_eq!(ui.input(Y, f.model()), Some(Effect::Discover));
    ui.discovered(Vec::new());
    assert_eq!(ui.input(A, f.model()), None);
    ui.input(B, f.model());
    assert_eq!(ui.input(X, f.model()), Some(Effect::AddHost));
}

mod graphics {
    use super::*;
    use artemis_display::{Action, Frame, Layout, Mode, Renderer, Touch};

    fn tap(ui: &mut Browser, model: Model<'_>, x: usize, y: usize) -> Option<Effect> {
        let mut page = ui.display(model, "");
        let mut screen = Touch::default();
        assert_eq!(screen.sample(&mut page, Some((x, y))), None);
        let action = screen
            .sample(&mut page, None)
            .unwrap_or_else(|| panic!("tap missed at ({x}, {y})"));
        ui.touch(action, model)
    }

    #[test]
    fn hosts_discovery_settings_and_confirmations_are_clickable() {
        let f = Fixture::new();
        let m = Model {
            apps: None,
            ..f.model()
        };
        let mut ui = Browser::default();
        let hosts = ui.display(m, "配对 0421\x1b\n");
        assert!(!hosts.rows[0].label.contains('\x1b'));
        assert!(hosts.footer.contains("配对 0421"));
        assert!(!hosts.footer.contains('\x1b'));
        assert_eq!(tap(&mut ui, m, 120, 227), Some(Effect::AddHost));
        assert_eq!(tap(&mut ui, m, 120, 297), Some(Effect::Discover));
        let remote = DiscoveryCandidate {
            provider_id: "VPN".into(),
            display_name: "Español".into(),
            ..DiscoveryCandidate::direct("pc.local")
        };
        ui.discovered(vec![remote.clone()]);
        assert!(ui.display(m, "").rows[0].label.contains("Español"));
        assert_eq!(
            tap(&mut ui, m, 507, 130),
            Some(Effect::SaveCandidate(remote))
        );
        tap(&mut ui, m, 60, 668);
        assert_eq!(tap(&mut ui, m, 120, 507), Some(Effect::Settings));
        assert_eq!(tap(&mut ui, m, 450, 210), Some(Effect::Connect(1)));
        assert_eq!(tap(&mut ui, m, 120, 437), Some(Effect::Wake(1)));
        tap(&mut ui, m, 120, 367);
        assert_eq!(ui.page(), Page::HostOptions);
        assert_eq!(
            tap(&mut ui, m, 450, 425),
            Some(Effect::Profile {
                host: 1,
                action: ProfileAction::Pick
            })
        );
        tap(&mut ui, m, 450, 353);
        assert!(ui.display(m, "").confirmation.is_some());
        assert!(ui.touch(Action::Activate(2), m).is_none());
        assert_eq!(tap(&mut ui, m, 805, 433), Some(Effect::Pair(1)));
        ui.touch(Action::Focus(6), m);
        ui.touch(Action::Activate(6), m);
        assert!(ui.display(m, "").confirmation.is_some());
        assert_eq!(tap(&mut ui, m, 505, 433), None);
        assert_eq!(ui.page(), Page::HostOptions);
        assert!(ui.display(m, "").confirmation.is_none());
    }

    #[test]
    fn duplicate_id_cannot_steal_focus_or_toggle_a_different_apps_favorite() {
        let mut f = Fixture::new();
        f.apps[1].id = f.apps[0].id;
        let m = f.model();
        let mut ui = Browser::default();
        ui.connected(0);
        let mut page = ui.display(m, "");
        assert_eq!(page.rows[2].label, "Title 02");
        let move_right = page.buttons(RIGHT).unwrap();
        ui.touch(move_right, m);
        assert_eq!(ui.display(m, "").selected, 2);
        assert_eq!(ui.input(X, m), None);
        assert!(ui.render(m).contains("Invalid application ID."));
        assert_eq!(page.hit_test(712, 194), Some(Action::Favorite(2)));
        assert_eq!(tap(&mut ui, m, 712, 194), None);
        assert_eq!(ui.display(m, "").selected, 2);
        assert!(ui.display(m, "").footer.contains("Invalid application ID."));
    }

    #[test]
    fn cancelling_launch_after_refresh_keeps_focus_on_the_prompted_app() {
        let mut f = Fixture::new();
        let mut ui = Browser::default();
        ui.connected(0);
        assert_eq!(ui.input(Y, f.model()), Some(Effect::Refresh(0)));
        ui.input(A, f.model());
        assert!(ui.render(f.model()).contains("Launch Title 01?"));
        f.apps.swap(0, 2);
        assert_eq!(tap(&mut ui, f.model(), 490, 440), None);
        assert_eq!(ui.display(f.model(), "").selected, 3);
        assert!(
            matches!(ui.input(X, f.model()), Some(Effect::Favorite {app, ..}) if app.name == "Title 01")
        );
        ui.connected(1);
        assert_eq!(ui.display(f.model(), "").selected, 1);
        assert!(
            matches!(ui.input(X, f.model()), Some(Effect::Favorite {host: 1, app, ..}) if app.name == "Title 03")
        );
    }

    #[test]
    fn grid_uses_sorted_ids_and_rechecks_confirmations() {
        let mut f = Fixture::new();
        let host = f.hosts.list()[0].clone();
        f.hosts.set_favorite(&host, &f.apps[7], true);
        f.info.current_game = 11;
        f.apps[10].name = "Écran 日本語".into();
        let mut ui = Browser::default();
        ui.connected(0);
        let m = f.model();
        let mut screen = ui.display(m, "");
        assert!(screen.layout == Layout::Grid);
        assert_eq!(screen.rows.len(), 27);
        assert!(screen.rows[1].running);
        assert!(screen.rows[2].favorite);
        assert_eq!(ui.grid_apps(m)[2].unwrap().id, 8);
        assert_eq!(screen.rows[1].label, "Écran 日本語");
        assert_eq!(screen.visible_rows(), 0..11);
        assert_eq!(screen.hit_test(1180, 245), Some(Action::Activate(5)));
        assert_eq!(screen.hit_test(1180, 520), Some(Action::Activate(10)));
        assert_eq!(
            tap(&mut ui, m, 712, 194),
            Some(Effect::Favorite {
                host: 0,
                app: f.apps[7].clone(),
                on: false
            })
        );
        assert_eq!(
            tap(&mut ui, m, 507, 125),
            Some(Effect::Profile {
                host: 0,
                action: ProfileAction::Pick
            })
        );
        assert_eq!(ui.touch(Action::Favorite(0), m), None);
        assert!(ui.touch(Action::Activate(usize::MAX), m).is_none());
        let down = screen.buttons(DOWN).unwrap();
        ui.touch(down, m);
        assert_eq!(ui.display(m, "").selected, 6);
        ui.touch(Action::Activate(26), m);
        assert_eq!(ui.display(m, "").rows.len(), 33);
        assert_eq!(tap(&mut ui, m, 120, 297), Some(Effect::Refresh(0)));
        assert_eq!(tap(&mut ui, m, 120, 367), Some(Effect::Search));
        ui.search("Écran");
        tap(&mut ui, m, 507, 248);
        let prompt = ui.display(m, "").confirmation.unwrap();
        assert!(prompt.message.contains("Écran 日本語"));
        assert_eq!(ui.touch(Action::Tab(1), m), None);
        assert_eq!(ui.page(), Page::Applications);
        f.info.current_game = 12;
        assert_eq!(tap(&mut ui, f.model(), 805, 433), None);
        assert!(ui.display(f.model(), "").footer.contains("changed"));
        assert!(!ui
            .display(f.model(), "")
            .tabs
            .iter()
            .any(|label| label.contains("Quit")));
        ui.search("");
        let page = ui.display(f.model(), "");
        let running = page.rows.iter().position(|row| row.running).unwrap();
        ui.touch(Action::Focus(running), f.model());
        tap(&mut ui, f.model(), 1170, 680);
        assert_eq!(
            tap(&mut ui, f.model(), 805, 433),
            Some(Effect::Quit {
                host: 0,
                app_id: 12
            })
        );
    }

    #[test]
    fn favorites_keep_host_identity_and_render_long_labels_at_both_resolutions() {
        let mut f = Fixture::new();
        let mut h = f.hosts.list()[0].clone();
        h.hostname = "Écran 日本語🚀\u{202e}".repeat(20);
        f.hosts.upsert(h.clone()).unwrap();
        let second = f.hosts.list()[1].clone();
        let mut game = f.apps[0].clone();
        game.name = "Приложение アプリ".repeat(25);
        for host in [&h, &second] {
            assert!(f.hosts.set_favorite(host, &game, true));
        }
        let m = Model {
            apps: None,
            ..f.model()
        };
        let mut ui = Browser::default();
        ui.touch(Action::Tab(7), m);
        assert_eq!(ui.page(), Page::Favorites);
        let page = ui.display(m, "");
        assert!(page.layout == Layout::Grid);
        assert_eq!(page.rows.len(), 2);
        assert!(page.rows[0].detail.starts_with("Écran 日本語"));
        assert!(!page.rows[0].detail.contains('\u{202e}'));
        assert_eq!(page.rows[1].detail, "Studio");
        assert_eq!(page.hit_test(507, 115), None); // First host header.
        assert_eq!(page.hit_test(507, 205), Some(Action::Activate(0)));
        assert_eq!(page.hit_test(600, 205), None);
        assert_eq!(page.hit_test(507, 380), None); // Second host header.
        assert_eq!(page.hit_test(507, 466), Some(Action::Activate(1)));
        assert!(ui.render(m).lines().all(|line| line.len() <= 78));
        let mut renderer = Renderer::default();
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut frame = Frame::new(mode);
            renderer.draw(&mut frame, &page);
            let original = frame.rgba().to_owned();
            let mut shorter = ui.display(m, "");
            shorter.rows[0].detail = "Home".into();
            renderer.draw(&mut frame, &shorter);
            let (width, _) = mode.dimensions();
            let mut changes = 0;
            for (i, (a, b)) in original
                .as_chunks::<4>()
                .0
                .iter()
                .zip(frame.rgba().as_chunks::<4>().0)
                .enumerate()
            {
                if a != b {
                    changes += 1;
                    let (x, y) = ((i % width) * 1280 / width, (i / width) * 1280 / width);
                    assert!((432..1234).contains(&x) && (96..136).contains(&y));
                }
            }
            assert!(changes > 0);
        }
        ui.touch(Action::Focus(1), m);
        assert_eq!(ui.input(X, m), None);
        assert!(ui.display(m, "").confirmation.is_none());
        assert!(matches!(
            ui.touch(Action::Favorite(0), m),
            Some(Effect::Favorite {
                host: 0,
                on: false,
                ..
            })
        ));
        ui.touch(Action::Activate(1), m);
        assert!(matches!(
            ui.input(A, m),
            Some(Effect::OpenFavorite { host: 1, .. })
        ));
        ui.input(A, m);
        assert!(f.hosts.set_favorite(&second, &game, false));
        let changed = Model {
            apps: None,
            ..f.model()
        };
        assert_eq!(ui.input(A, changed), None);
        assert!(ui.display(changed, "").footer.contains("changed"));
        assert_eq!(ui.display(changed, "").selected, 0);
        assert!(matches!(
            ui.input(Y, changed),
            Some(Effect::Favorite {
                host: 0,
                on: false,
                ..
            })
        ));
    }

    #[test]
    fn rendered_apps_prompts_and_qr_spans_at_both_resolutions() {
        let f = Fixture::new();
        let m = f.model();
        let mut renderer = Renderer::default();
        for mode in [Mode::Handheld, Mode::Docked] {
            let mut ui = Browser::default();
            ui.connected(0);
            let mut frame = Frame::new(mode);
            let (w, h) = mode.dimensions();
            renderer.draw(&mut frame, &ui.display(m, ""));
            assert_eq!(frame.rgba().len(), w * h * 4);
            let apps = frame.rgba().to_owned();
            tap(&mut ui, m, 507, 254);
            renderer.draw(&mut frame, &ui.display(m, ""));
            assert_ne!(
                apps[..4],
                frame.rgba()[..4],
                "background must dim on confirmation"
            );
            tap(&mut ui, m, 500, 430);
            tap(&mut ui, m, 120, 227);
            assert_eq!(ui.page(), Page::HostSettings);
            renderer.draw(&mut frame, &ui.display(m, ""));
            let open = tap(&mut ui, m, 440, 150);
            assert!(matches!(open, Some(Effect::ShowWebConfig(_))));
            assert_eq!(tap(&mut ui, m, 120, 136), open);
            let screen = ui.display(m, "Browser unavailable");
            assert!(screen.footer.contains("Browser unavailable"));
            renderer.draw(&mut frame, &screen);
            let qr = ui.web_config().unwrap();
            let scale = |n| n * w / 1280;
            let pitch = scale(368) / qr.size();
            let pad = (scale(368) - pitch * qr.size()) / 2;
            for y in 0..qr.size() {
                for x in 0..qr.size() {
                    let dark = qr
                        .runs()
                        .iter()
                        .any(|run| run.y == y && (run.x..run.x + run.width).contains(&x));
                    let u = scale(860) + pad + pitch * x + pitch / 2;
                    let v = scale(184) + pad + pitch * y + pitch / 2;
                    let i = (v * w + u) * 4;
                    assert_eq!(frame.rgba()[i..i + 3], if dark { [0; 3] } else { [255; 3] });
                }
            }
            tap(&mut ui, m, 72, 670);
            assert_eq!(tap(&mut ui, m, 450, 290), Some(Effect::ConnectionTest(0)));
            assert_eq!(tap(&mut ui, m, 450, 360), Some(Effect::Disconnect));
        }
    }
}

#[test]
fn application_and_favorite_menus_leave_shortcut_creation_to_the_launcher() {
    let mut f = Fixture::new();
    let host = f.hosts.list()[0].clone();
    assert!(f.hosts.set_favorite(&host, &f.apps[0], true));
    let mut grid = Browser::default();
    grid.connected(0);
    let mut favorites = Browser::default();
    let offline = Model {
        apps: None,
        ..f.model()
    };
    favorites.input(ZR, offline);
    assert_eq!(favorites.page(), Page::Favorites);
    for (mut ui, model, key) in [(grid, f.model(), STICK_R), (favorites, offline, X)] {
        assert_eq!(ui.input(key, model), None);
        let screen = ui.display(model, "");
        assert!(screen.confirmation.is_none());
        assert!(!screen.tabs.iter().any(|t| t == "Create shortcut"));
        assert!(!screen.footer.contains("Shortcut"));
        assert!(!ui.render(model).contains("Shortcut"));
    }
}

#[test]
fn minus_quits_only_the_selected_running_card_after_confirmation() {
    let mut f = Fixture::new();
    f.info.current_game = 1;
    f.apps[0].uuid = "original".into();
    f.info.current_game_uuid = "original".into();
    let mut ui = Browser::default();
    ui.connected(0);
    let mut page = ui.display(f.model(), "");
    assert!(page.footer.contains("-  End session"));
    assert_eq!(
        page.hit_test(1170, 680),
        Some(artemis_display::Action::Buttons(MINUS))
    );
    assert_eq!(ui.controller(MINUS, f.model(), &mut page), None);
    let mut prompt = ui.display(f.model(), "");
    assert!(prompt
        .confirmation
        .as_ref()
        .unwrap()
        .message
        .contains("Title 01"));
    assert_eq!(ui.controller(B, f.model(), &mut prompt), None);
    f.info.current_game_uuid = "reused".into();
    let mut page = ui.display(f.model(), "");
    assert!(!page.footer.contains("End session"));
    ui.controller(MINUS, f.model(), &mut page);
    assert!(ui.display(f.model(), "").confirmation.is_none());
    f.info.current_game_uuid.clear();
    f.info.current_game = 2;
    ui.controller(MINUS, f.model(), &mut page);
    assert!(ui.display(f.model(), "").confirmation.is_none());
    f.info.current_game = 1;
    let mut page = ui.display(f.model(), "");
    ui.controller(MINUS, f.model(), &mut page);
    assert_eq!(
        ui.controller(A, f.model(), &mut page),
        Some(Effect::Quit { host: 0, app_id: 1 })
    );
}

#[test]
fn benchmarks_follow_the_settings_only_where_the_client_has_the_page() {
    let f = Fixture::new();
    let m = Model {
        apps: None,
        ..f.model()
    };
    let mut b = Browser::default();
    b.prepare_switch(m, true);
    assert_eq!(b.switch_benchmarks_tab(), None);
    let settings = b.switch_settings_tabs().unwrap();
    let mut b = Browser::default();
    b.show_benchmarks(true);
    b.prepare_switch(m, true);
    assert_eq!(b.switch_settings_tabs(), Some(settings.clone()));
    assert_eq!(b.switch_benchmarks_tab(), Some(settings.end));
    let tabs = b.display(m, "").tabs;
    assert_eq!(tabs[settings.end..], ["Benchmarks", "About"]);
    assert_eq!(
        b.touch(artemis_display::Action::Tab(settings.end), m),
        Some(Effect::Benchmarks)
    );
    assert_eq!(
        b.touch(artemis_display::Action::Tab(settings.end + 1), m),
        Some(Effect::About)
    );
}

#[test]
fn shoulders_cycle_sections_without_profile_shortcuts() {
    let f = Fixture::new();
    let m = Model {
        apps: None,
        ..f.model()
    };
    let mut b = Browser::default();
    b.prepare_switch(m, true);
    assert_eq!(pad(&mut b, L, m), Some(Effect::About));
    assert_eq!(pad(&mut b, R, m), Some(Effect::InspectHost(1)));
    assert_eq!(pad(&mut b, R, m), None);
    assert_eq!(b.page(), Page::Discovery);
    assert_eq!(b.display(m, "").sidebar_separator, Some(2));
    assert_eq!(pad(&mut b, R, m), Some(Effect::SettingsTab(4)));
    assert_eq!(pad(&mut b, L, m), Some(Effect::InspectHost(1)));
    assert_eq!(pad(&mut b, Y, m), None);
    assert_eq!(pad(&mut b, X, m), None);
}

#[test]
fn connected_tabs_keep_the_same_sidebar_on_switch() {
    let f = Fixture::new();
    let m = f.model();
    let mut ui = Browser::default();
    ui.connected(0);
    ui.prepare_switch(m, false);
    let apps = ui.display(m, "");
    assert_eq!(apps.tabs.len(), 5);
    assert!(apps.footer.contains("L/R  Tabs"));
    assert_eq!(pad(&mut ui, R, m), None);
    let settings = ui.display(m, "");
    assert_eq!(ui.page(), Page::HostSettings);
    assert_eq!(settings.tabs, apps.tabs);
    assert_eq!(settings.tab, 1);
    assert!(settings.footer.contains("L/R  Tabs"));
    assert_eq!(pad(&mut ui, L, m), None);
    // The app list entries still work from Host settings.
    for (index, effect) in [(2, Effect::Refresh(0)), (3, Effect::Search)] {
        assert_eq!(pad(&mut ui, R, m), None);
        assert_eq!(ui.page(), Page::HostSettings);
        assert_eq!(
            ui.touch(artemis_display::Action::Tab(index), m),
            Some(effect)
        );
        assert_eq!(ui.page(), Page::Applications);
    }
    assert_eq!(pad(&mut ui, R, m), None);
    assert_eq!(ui.touch(artemis_display::Action::Tab(0), m), None);
    assert_eq!(ui.page(), Page::Applications);
}
