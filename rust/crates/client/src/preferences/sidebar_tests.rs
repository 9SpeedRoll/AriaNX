use super::*;
use crate::console::Console;
use artemis_host_ui::keys::{A, B, DOWN, LEFT, PLUS, RIGHT, UP};

fn shell(f: &Test, extra_hosts: usize) -> Console {
    let mut library = Library::open(f.lib.home()).unwrap();
    library.settings.global.app_locale = "en-US".into();
    for i in 0..extra_hosts {
        library
            .remember(artemis_library::Host {
                hostname: "Video".into(),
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
    let video = 13;
    assert_eq!(browser.tabs[0], "Favorites");
    assert_eq!(browser.tabs[12], "Add host");
    assert_eq!(browser.tabs[video], "Video");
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
        assert_eq!(page.tab, video);
        assert_eq!(page.tab_focus, None);
        assert!(page.footer.starts_with("B Tabs"));
        let action = sidebar
            .route(Action::Tab(i), &page, ui.library_mut())
            .unwrap();
        let home = fixture.lib.home();
        let outcome = menu.touch(action, ui.library_mut(), home).unwrap();
        if i < video {
            assert_eq!(outcome, Outcome::Close);
            assert_eq!(sidebar.destination, Some(Destination::Browser(i)));
            ui.touch(Action::Tab(i)).unwrap();
            assert_eq!(ui.graphical_page().tab, i);
            if (1..12).contains(&i) {
                assert_eq!(ui.host_index(), i - 1);
            }
            assert!(ui.take_action().is_none());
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
fn sidebar_swipes_scroll_hosts_without_selecting_or_editing_settings() {
    let fixture = Test::new("sidebar-swipes");
    let mut ui = shell(&fixture, 11);
    let mut sidebar = Sidebar::new(&ui);
    let menu = Preferences::settings(ui.library_mut()).unwrap();
    let mut page = sidebar.display(&menu);
    let initial = page.tab;
    assert_eq!(initial, 13);
    let mut touch = artemis_display::Touch::default();
    for _ in 0..2 {
        assert_eq!(touch.sample(&mut page, Some((120, 140))), None);
        assert_eq!(touch.sample(&mut page, Some((120, 560))), None);
        let swipe = touch.sample(&mut page, None).unwrap();
        assert!(matches!(swipe, Action::FocusTab(_)));
        assert_eq!(sidebar.route(swipe, &page, ui.library_mut()), None);
        page = sidebar.display(&menu);
        assert_eq!(page.tab, initial);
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
    assert!(page.footer.starts_with("A Back  B Select"));
    for key in [LEFT, DOWN, UP, UP, UP] {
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
    let mut screen = FakeWindow::new([
        Action::Slide(bitrate, 100),
        Action::Back,
        Action::Buttons(DOWN),
        Action::Buttons(RIGHT),
        Action::Tab(3),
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
