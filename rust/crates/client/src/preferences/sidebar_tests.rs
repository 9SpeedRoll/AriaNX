use super::*;
use crate::console::Console;
use artemis_host_ui::keys::{A, B, DOWN, LEFT, PLUS, RIGHT, UP};

fn shell(f: &Test, extra_hosts: usize) -> Console {
    let mut library = Library::open(f.lib.home()).unwrap();
    library.settings.global.app_locale = "en-US".into();
    for i in 0..extra_hosts {
        library
            .remember(artemis_library::Host {
                hostname: "Video & Performance".into(),
                address: format!("desk-{i}.local"),
                ..Default::default()
            })
            .unwrap();
    }
    let mut ui = Console::with_locale(library, "en-US".into());
    ui.graphical_page();
    ui
}

#[test]
fn every_saved_host_and_root_tab_stays_reachable_from_video() {
    let fixture = Test::new("sidebar-hosts");
    let mut ui = shell(&fixture, 10);
    ui.library_mut()
        .favorite(
            0,
            &artemis_host::App {
                id: 7,
                name: "Arcade".into(),
                uuid: "app".into(),
                server_order: 0,
            },
            true,
        )
        .unwrap();
    let browser = ui.graphical_page();
    let video = browser
        .tabs
        .iter()
        .rposition(|s| s == "Video & Performance")
        .unwrap();
    assert_eq!(browser.tabs[0], "Favorites");
    assert_eq!(browser.tabs[12], "Add host");
    assert_eq!(browser.tabs[video], "Video & Performance");
    for i in 0..browser.tabs.len() {
        ui.touch(Action::Tab(video)).unwrap();
        assert!(matches!(
            ui.take_action(),
            Some(crate::console::Action::Preferences { host: None })
        ));
        assert_eq!(ui.take_settings_tab(), Some(0));
        let mut sidebar = Sidebar::new(&ui);
        let mut menu = Preferences::settings(ui.library_mut()).unwrap();
        let page = sidebar.display(&menu);
        assert_eq!(page.tabs, browser.tabs);
        assert_eq!(page.sidebar_separator, browser.sidebar_separator);
        assert_eq!(page.tab, video);
        assert_eq!(page.tab_focus, None);
        assert!(page.footer.starts_with("B Tabs"));
        let action = sidebar.route(Action::Tab(i), &page, ui.library_mut());
        #[cfg(feature = "switch-usb-probe")]
        if i == 13 {
            assert_eq!(page.tabs[i], "Aria Link");
            assert_eq!(action, None);
            assert!(sidebar.open_aria_link);
            assert_eq!(sidebar.destination, None);
            ui.touch(Action::Tab(i)).unwrap();
            assert!(matches!(
                ui.take_action(),
                Some(crate::console::Action::AriaLink)
            ));
            continue;
        }
        let action = action.unwrap();
        let home = fixture.lib.home();
        let outcome = menu.touch(action, ui.library_mut(), home).unwrap();
        if i <= 12 {
            assert_eq!(outcome, Outcome::Close);
            assert_eq!(sidebar.destination, Some(Destination::Browser(i)));
            ui.touch(Action::Tab(i)).unwrap();
            assert_eq!(ui.graphical_page().tab, i);
            if (1..12).contains(&i) {
                assert_eq!(ui.host_index(), i - 1);
            }
            assert!(ui.take_action().is_none());
        } else if i + 2 == page.tabs.len() {
            assert_eq!(page.tabs[i], "Benchmarks");
            assert_eq!(outcome, Outcome::Close);
            assert_eq!(sidebar.destination, Some(Destination::Benchmarks));
            ui.touch(Action::Tab(i)).unwrap();
            assert!(matches!(
                ui.take_action(),
                Some(crate::console::Action::Benchmarks)
            ));
        } else if i + 1 == page.tabs.len() {
            assert_eq!(outcome, Outcome::Close);
            assert_eq!(sidebar.destination, Some(Destination::About));
        } else {
            assert_eq!(outcome, Outcome::Stay);
            assert_eq!(sidebar.destination, None);
            assert_eq!(sidebar.display(&menu).tab, i);
        }
    }
}

#[test]
fn connection_tabs_match_the_real_settings_forms_with_or_without_mesh() {
    let mut fixture = Test::new("sidebar-form-order");
    let model = artemis_host_ui::Model {
        hosts: &fixture.lib.hosts,
        profiles: &fixture.lib.profiles,
        apps: None,
        wol: None,
        show_web_config: false,
    };
    for (mesh, developer) in [(false, false), (false, true), (true, false), (true, true)] {
        fixture.lib.settings.global.show_developer_options = developer;
        let caps = Capabilities {
            netbird: mesh,
            ..Default::default()
        };
        let mut menu = Preferences::settings_with(&fixture.lib, caps, "en-US").unwrap();
        let mut browser = artemis_host_ui::Browser::default();
        browser.prepare_switch_with_options(
            model,
            mesh,
            cfg!(feature = "switch-usb-probe"),
            developer,
        );
        let tabs = browser.display(model, "").tabs;
        assert_eq!(tabs.iter().any(|s| s == "Developer Options"), developer);
        assert_eq!(tabs.iter().any(|s| s == "Mesh Network"), mesh);
        assert_eq!(
            tabs.iter().any(|s| s == "Aria Link"),
            cfg!(feature = "switch-usb-probe")
        );
        let range = browser.switch_settings_tabs().unwrap();
        let order = browser.switch_settings_order();
        assert_eq!(range.len(), menu.display().tabs.len());
        assert_eq!(range.len(), order.len());
        for (index, tab) in range.zip(order) {
            menu.menu.select_tab(tab);
            let form = menu.display();
            assert_eq!(tabs[index], form.tabs[form.tab]);
        }
    }
}

#[test]
fn developer_visibility_tracks_saved_settings_without_moving_the_open_draft() {
    let fixture = Test::new("sidebar-developer");
    let mut ui = shell(&fixture, 1);
    let home = fixture.lib.home();
    let visible = |tabs: &[String]| tabs.iter().any(|s| s == "Developer Options");
    assert!(!visible(&ui.graphical_page().tabs));
    let link = ui.browser().switch_aria_link_tab();
    for (before, save) in [(false, false), (false, true), (true, false), (true, true)] {
        let root = ui.graphical_page();
        assert_eq!(visible(&root.tabs), before);
        let mut menu = Preferences::settings(ui.library_mut()).unwrap();
        menu.menu.select_tab(3);
        let mut sidebar = Sidebar::new(&ui);
        let page = sidebar.display(&menu);
        assert_eq!(page.tabs, root.tabs);
        assert_eq!(page.tabs[page.tab], "General");
        for _ in 0..page.rows.len() {
            if menu.menu.focused_field() == Some(Field::ShowDeveloperOptions) {
                break;
            }
            menu.dispatch(Command::Down, ui.library_mut(), home, &mut Native)
                .unwrap();
        }
        assert_eq!(menu.menu.focused_field(), Some(Field::ShowDeveloperOptions));
        assert_eq!(
            menu.touch(Action::Buttons(A), ui.library_mut(), home)
                .unwrap(),
            Outcome::Stay
        );
        assert_eq!(sidebar.display(&menu).tabs, root.tabs);
        assert_eq!(
            ui.library_mut().settings.global.show_developer_options,
            before
        );
        if save {
            assert_eq!(
                menu.touch(Action::Buttons(PLUS), ui.library_mut(), home)
                    .unwrap(),
                Outcome::Saved(vec![])
            );
        } else {
            assert_eq!(
                menu.touch(Action::Back, ui.library_mut(), home).unwrap(),
                Outcome::Stay
            );
            assert_eq!(
                menu.touch(Action::Buttons(1 << 11), ui.library_mut(), home)
                    .unwrap(),
                Outcome::Close
            );
        }
        let expected = if save { !before } else { before };
        let updated = ui.graphical_page();
        assert_eq!(visible(&updated.tabs), expected);
        assert_eq!(
            Settings::load(home).unwrap().global.show_developer_options,
            expected
        );
        assert_eq!(ui.browser().switch_aria_link_tab(), link);
        let reopened = Preferences::settings(ui.library_mut()).unwrap();
        assert_eq!(Sidebar::new(&ui).display(&reopened).tabs, updated.tabs);
    }
}

#[test]
fn sidebar_swipes_scroll_hosts_without_selecting_or_editing_settings() {
    let fixture = Test::new("sidebar-swipes");
    let mut ui = shell(&fixture, 11);
    let mut sidebar = Sidebar::new(&ui);
    let menu = Preferences::settings(ui.library_mut()).unwrap();
    let mut page = sidebar.display(&menu);
    let initial = page.tab;
    assert_eq!(
        initial,
        page.tabs
            .iter()
            .rposition(|s| s == "Video & Performance")
            .unwrap()
    );
    let mut touch = artemis_display::Touch::default();
    for _ in 0..2 {
        assert_eq!(touch.sample(&mut page, Some((120, 140))), None);
        assert_eq!(touch.sample(&mut page, Some((120, 560))), None);
        let swipe = touch.sample(&mut page, None).unwrap();
        assert!(matches!(swipe, Action::ScrollTabs(_)));
        assert_eq!(sidebar.route(swipe, &page, ui.library_mut()), None);
        page = sidebar.display(&menu);
        assert_eq!(page.tab, initial);
        assert!(page.tab_focus.is_some());
        assert_eq!(sidebar.destination, None);
    }
    assert_eq!(touch.sample(&mut page, Some((120, 140))), None);
    let tap = touch.sample(&mut page, None).unwrap();
    assert_eq!(tap, Action::Tab(0));
    assert_eq!(
        sidebar.route(tap, &page, ui.library_mut()),
        Some(Action::Back)
    );
    assert_eq!(sidebar.destination, Some(Destination::Browser(0)));
}

#[test]
fn opening_settings_keeps_the_tapped_tab_in_place() {
    let fixture = Test::new("sidebar-open-position");
    let mut ui = shell(&fixture, 8);
    let root = ui.graphical_page();
    let last = root.tabs.len() - 1;
    ui.touch(Action::ScrollTabs(last)).unwrap();
    let root = ui.graphical_page();
    let video = root
        .tabs
        .iter()
        .rposition(|s| s == "Video & Performance")
        .unwrap();
    ui.touch(Action::Tab(video)).unwrap();
    ui.take_action();
    assert_eq!(ui.take_settings_tab(), Some(0));
    let menu = Preferences::settings(ui.library_mut()).unwrap();
    let page = Sidebar::new(&ui).display(&menu);
    assert_eq!(page.tab, video);
    assert_eq!(page.hit_test(120, 560), Some(Action::Tab(last)));
}

#[test]
fn selecting_a_settings_section_keeps_the_swiped_sidebar_in_place() {
    let fixture = Test::new("sidebar-section-position");
    let mut ui = shell(&fixture, 8);
    let mut menu = Preferences::settings(ui.library_mut()).unwrap();
    let mut sidebar = Sidebar::new(&ui);
    let page = sidebar.display(&menu);
    let last = page.tabs.len() - 1;
    sidebar.route(Action::ScrollTabs(last), &page, ui.library_mut());
    let page = sidebar.display(&menu);
    let tap = page.hit_test(120, 420).unwrap();
    assert_eq!(tap, Action::Tab(last - 2));
    let action = sidebar.route(tap, &page, ui.library_mut()).unwrap();
    menu.touch(action, ui.library_mut(), fixture.lib.home())
        .unwrap();
    let page = sidebar.display(&menu);
    assert_eq!((page.tab, page.tab_focus), (last - 2, None));
    assert_eq!(page.hit_test(120, 420), Some(tap));

    // The browser was paused at the top of the list while Settings scrolled.
    let host = 5;
    sidebar.route(Action::ScrollTabs(host + 4), &page, ui.library_mut());
    let page = sidebar.display(&menu);
    let tap = page.hit_test(120, 280).unwrap();
    assert_eq!(tap, Action::Tab(host));
    let leave = sidebar.route(tap, &page, ui.library_mut()).unwrap();
    assert_eq!(
        menu.touch(leave, ui.library_mut(), fixture.lib.home())
            .unwrap(),
        Outcome::Close
    );
    assert_eq!(sidebar.destination, Some(Destination::Browser(host)));
    ui.return_to_browser_tab(host, sidebar.bottom).unwrap();
    let root = ui.graphical_page();
    assert_eq!(root.tab, host);
    assert_eq!(root.hit_test(120, 280), Some(tap));
}

#[test]
fn settings_back_focus_and_swapped_buttons_route_without_touching_form() {
    let fixture = Test::new("sidebar-buttons");
    let mut ui = shell(&fixture, 1);
    ui.library_mut().settings.stream.swap_ui_ab = true;
    let mut sidebar = Sidebar::new(&ui);
    let menu = Preferences::settings(ui.library_mut()).unwrap();
    let page = sidebar.display(&menu);
    let initial = page.tab;
    assert_eq!(
        sidebar.route(Action::Buttons(A), &page, ui.library_mut()),
        None
    );
    let page = sidebar.display(&menu);
    assert_eq!(page.tab_focus, Some(initial));
    assert!(page.footer.starts_with("A Back  L/R Sections  B Select"));
    for key in [LEFT, DOWN, UP]
        .into_iter()
        .chain(std::iter::repeat_n(UP, initial - 1))
    {
        assert_eq!(
            sidebar.route(Action::Buttons(key), &page, ui.library_mut()),
            None
        );
    }
    assert_eq!(sidebar.display(&menu).tab_focus, Some(1));
    assert_eq!(
        sidebar.route(Action::Buttons(B), &page, ui.library_mut()),
        Some(Action::Back)
    );
    assert_eq!(sidebar.destination, Some(Destination::Browser(1)));
}

#[test]
fn discard_popup_keeps_sidebar_geometry_and_hides_its_targets() {
    let fixture = Test::new("sidebar-modal");
    let mut ui = shell(&fixture, 10);
    let mut sidebar = Sidebar::new(&ui);
    let mut menu = Preferences::settings(ui.library_mut()).unwrap();
    let home = fixture.lib.home();
    let bitrate = menu
        .display()
        .rows
        .iter()
        .position(|r| r.percent.is_some())
        .unwrap();
    menu.touch(Action::Slide(bitrate, 100), ui.library_mut(), home)
        .unwrap();
    let page = sidebar.display(&menu);
    assert_eq!(sidebar.route(Action::Back, &page, ui.library_mut()), None);
    for _ in 1..page.tab {
        let page = sidebar.display(&menu);
        assert_eq!(
            sidebar.route(Action::Buttons(UP), &page, ui.library_mut()),
            None
        );
    }
    let page = sidebar.display(&menu);
    assert!(page.save_touch && page.footer.ends_with("+ Save"));
    assert_eq!(page.hit_test(120, 210), Some(Action::Tab(1)));
    let leave = sidebar
        .route(Action::Buttons(A), &page, ui.library_mut())
        .unwrap();
    assert_eq!(
        menu.touch(leave, ui.library_mut(), home).unwrap(),
        Outcome::Stay
    );
    let prompt = sidebar.display(&menu);
    assert!(prompt.confirmation.is_some());
    assert_eq!(prompt.tabs, page.tabs);
    assert_eq!(prompt.tab, page.tab);
    assert_eq!(prompt.tab_focus, page.tab_focus);
    assert!(prompt.save_touch);
    assert_eq!(prompt.hit_test(640, 353), Some(Action::Buttons(1 << 11)));
    assert_eq!(prompt.hit_test(120, 210), None);
    assert_eq!(
        sidebar.route(Action::Buttons(B), &prompt, ui.library_mut()),
        Some(Action::Buttons(B))
    );
    assert_eq!(sidebar.destination, Some(Destination::Browser(1)));
}

#[test]
fn host_handoff_waits_for_discard_or_save_and_forgets_cancelled_requests() {
    for (reply, destination, saved) in [
        (
            vec![Action::Buttons(1 << 11)],
            Some(Destination::Browser(1)),
            false,
        ),
        (
            vec![Action::Buttons(PLUS)],
            Some(Destination::Browser(1)),
            true,
        ),
        (vec![Action::Back, Action::Buttons(PLUS)], None, true),
    ] {
        let fixture = Test::new("sidebar-leave");
        let mut ui = shell(&fixture, 1);
        let original = ui.library_mut().settings.stream.bitrate_kbps;
        let mut sidebar = Sidebar::new(&ui);
        let mut menu = Preferences::settings(ui.library_mut()).unwrap();
        let bitrate = menu
            .display()
            .rows
            .iter()
            .position(|r| r.percent.is_some())
            .unwrap();
        let mut screen = FakeWindow::new(
            [Action::Slide(bitrate, 100), Action::Tab(1), Action::Tab(0)]
                .into_iter()
                .chain(reply),
        );
        assert!(drive_with_sidebar(
            &mut menu,
            ui.library_mut(),
            &mut screen,
            None,
            &mut |_, _, _| Ok(true),
            &mut sidebar,
        )
        .unwrap());
        assert!(screen.actions.is_empty());
        assert_eq!(sidebar.destination, destination);
        let expected = if saved { 10500 } else { original };
        assert_eq!(ui.library_mut().settings.stream.bitrate_kbps, expected);
        assert_eq!(
            Settings::load(fixture.lib.home())
                .unwrap()
                .stream
                .bitrate_kbps,
            expected
        );
    }
}

#[test]
fn sidebar_does_not_lose_draft_or_intercept_plus_and_back() {
    let fixture = Test::new("sidebar-drive");
    let mut ui = shell(&fixture, 1);
    let mut sidebar = Sidebar::new(&ui);
    let mut menu = Preferences::settings(ui.library_mut()).unwrap();
    let bitrate = menu
        .display()
        .rows
        .iter()
        .position(|r| r.percent.is_some())
        .unwrap();
    let video = sidebar.display(&menu).tab;
    let mut screen = FakeWindow::new([
        Action::Slide(bitrate, 100),
        Action::Back,
        Action::Buttons(DOWN),
        Action::Buttons(RIGHT),
        Action::Tab(video),
        Action::Buttons(B),
        Action::Buttons(PLUS),
    ]);
    assert!(drive_with_sidebar(
        &mut menu,
        ui.library_mut(),
        &mut screen,
        None,
        &mut |_, _, _| Ok(true),
        &mut sidebar
    )
    .unwrap());
    assert_eq!(sidebar.destination, None);
    assert!(screen.actions.is_empty());
    assert_eq!(ui.library_mut().settings.stream.bitrate_kbps, 10500);
    assert_eq!(
        Settings::load(fixture.lib.home())
            .unwrap()
            .stream
            .bitrate_kbps,
        10500
    );
    let mut menu = Preferences::settings(ui.library_mut()).unwrap();
    let mut sidebar = Sidebar::new(&ui);
    let mut screen = FakeWindow::new([Action::Back, Action::Back]);
    assert!(drive_with_sidebar(
        &mut menu,
        ui.library_mut(),
        &mut screen,
        None,
        &mut |_, _, _| Ok(true),
        &mut sidebar
    )
    .unwrap());
    assert!(screen.actions.is_empty());
    assert_eq!(sidebar.destination, None);
}

#[cfg(all(feature = "switch-usb-probe", not(target_os = "horizon")))]
#[test]
fn aria_link_back_keeps_unsaved_video_changes() {
    let fixture = Test::new("aria-link-draft");
    let mut ui = shell(&fixture, 1);
    let mut sidebar = Sidebar::new(&ui);
    let mut menu = Preferences::settings(ui.library_mut()).unwrap();
    let bitrate = menu
        .display()
        .rows
        .iter()
        .position(|r| r.percent.is_some())
        .unwrap();
    let link = ui.browser().switch_aria_link_tab().unwrap();
    let before = ui.library_mut().settings.stream.bitrate_kbps;
    let mut screen = FakeWindow::new([
        Action::Slide(bitrate, 100),
        Action::Tab(link),
        Action::Back,
        Action::Buttons(PLUS),
    ]);
    let mut visits = 0;
    assert!(drive_with_sidebar(
        &mut menu,
        ui.library_mut(),
        &mut screen,
        None,
        &mut |effect, library, screen| {
            assert_eq!(effect, Effect::Action(Field::UsbProbe));
            visits += 1;
            assert_eq!(library.settings.stream.bitrate_kbps, before);
            let mut bulk = [0; 16];
            bulk[15] = 1;
            assert_eq!(
                usb_probe::drive(library, screen, library.settings.global.theme, || bulk),
                usb_probe::Next::Stop
            );
            Ok(true)
        },
        &mut sidebar,
    )
    .unwrap());
    assert_eq!(visits, 1);
    assert_eq!(sidebar.destination, None);
    assert!(screen.actions.is_empty());
    assert_eq!(ui.library_mut().settings.stream.bitrate_kbps, 10500);
}

#[test]
fn shoulders_from_settings_reach_previous_connection_and_about() {
    use artemis_host_ui::keys::{L, R};
    let fixture = Test::new("shoulder-nav");
    let mut ui = shell(&fixture, 1);
    let mut menu = Preferences::settings(ui.library_mut()).unwrap();
    let mut sidebar = Sidebar::new(&ui);
    let order = ui.browser().switch_settings_order();
    menu.menu.select_tab(order[0]);
    let first = sidebar.display(&menu);
    let previous = first.tab - 1;
    let action = sidebar.route(Action::Buttons(L), &first, ui.library_mut());
    #[cfg(feature = "switch-usb-probe")]
    {
        assert_eq!(first.tabs[previous], "Aria Link");
        assert_eq!(action, None);
        assert!(sidebar.open_aria_link);
    }
    #[cfg(not(feature = "switch-usb-probe"))]
    {
        assert_eq!(first.tabs[previous], "Add host");
        assert_eq!(action, Some(Action::Back));
        assert_eq!(sidebar.destination, Some(Destination::Browser(previous)));
    }
    let mut sidebar = Sidebar::new(&ui);
    menu.menu.select_tab(*order.last().unwrap());
    let last = sidebar.display(&menu);
    assert_eq!(
        sidebar.route(Action::Buttons(R), &last, ui.library_mut()),
        Some(Action::Back)
    );
    assert_eq!(sidebar.destination, Some(Destination::Benchmarks));
}

#[test]
fn dark_sidebar_renders_in_handheld_and_docked_modes() {
    use artemis_display::{Frame, Mode, Renderer};
    let fixture = Test::new("dark-sidebar");
    let mut ui = shell(&fixture, 0);
    ui.library_mut().settings.global.theme = artemis_settings::Theme::SwitchDark;
    let menu = Preferences::settings(ui.library_mut()).unwrap();
    let page = Sidebar::new(&ui).display(&menu);
    assert_eq!(page.theme, artemis_settings::Theme::SwitchDark);
    let mut renderer = Renderer::default();
    for mode in [Mode::Handheld, Mode::Docked] {
        let mut frame = Frame::new(mode);
        renderer.draw(&mut frame, &page);
        let pixels = frame.rgba();
        assert_eq!(pixels[..4], [45, 45, 45, 255]);
        assert!(pixels.as_chunks::<4>().0.contains(&[0, 232, 213, 255]));
        if let Some(directory) = std::env::var_os("ARIANX_UI_REVIEW") {
            std::fs::write(
                std::path::Path::new(&directory).join(format!("dark-{mode:?}.rgba")),
                pixels,
            )
            .unwrap();
        }
    }
}
