use super::super::tests::Test;
use super::*;
use artemis_settings::Settings;
use artemis_ui::Field;
use std::{cell::Cell, collections::VecDeque};

#[path = "held_tests.rs"]
mod held_tests;
#[path = "sidebar_tests.rs"]
mod sidebar_tests;

#[test]
fn slider_hold_accelerates_and_never_replays_a_stall() {
    for key in [1, 1 << 12, 1 << 14, 1 << 16, 1 << 22] {
        let mut hold = SliderHold::default();
        let action = Some(Action::Buttons(key));
        assert_eq!(hold.poll(action, key, 0), action);
        for (time, due) in [
            (349, false),
            (350, true),
            (449, false),
            (450, true),
            (700, true),
            (799, false),
            (800, true),
            (1600, true),
            (1659, false),
            (1660, true),
            (9000, true),
            (9001, false),
        ] {
            assert_eq!(hold.poll(None, key, time).is_some(), due);
        }
        assert_eq!(hold.poll(None, 0, 9010), None);
        assert_eq!(hold.poll(None, key, 9500), None);
        assert_eq!(hold.poll(action, key, 9510), action);
        assert_eq!(hold.poll(None, key, 9600), None);
    }
}

#[derive(Default)]
struct FakeWindow {
    graphics: bool,
    detached: bool,
    resized: Cell<bool>,
    frames: Vec<String>,
    /// Any confirmation that offered + Save.
    confirmed_with_save: bool,
    themes: Vec<artemis_settings::Theme>,
    slider_values: Vec<Option<u8>>,
    writes: Cell<usize>,
    wake_at_remaining: Option<usize>,
    actions: VecDeque<Action>,
}
impl FakeWindow {
    fn new(actions: impl IntoIterator<Item = Action>) -> Self {
        Self {
            graphics: true,
            actions: actions.into_iter().collect(),
            ..Default::default()
        }
    }
}

impl Applets for FakeWindow {
    fn keyboard(&mut self, _: &KeyboardRequest) -> Result<Reply<String>> {
        Err("IME failed".into())
    }
    fn capture(&mut self) -> Result<Reply<u64>> {
        panic!("unexpected capture")
    }
}
impl Surface for FakeWindow {
    fn show_page(&mut self, page: &Page) -> bool {
        self.frames.push(page.title.clone());
        self.confirmed_with_save |= page.confirmation.is_some() && page.save_touch;
        self.themes.push(page.theme);
        self.graphics
    }
    fn redraw_slider(&mut self, page: &Page) -> bool {
        self.slider_values.push(page.rows[page.selected].percent);
        self.graphics
    }
    fn print_console(&self, text: &str) -> bool {
        assert!(!self.graphics);
        assert!(text.starts_with("\x1b[2J"));
        if self.detached {
            return false;
        }
        self.writes.set(self.writes.get() + 1);
        true
    }
    fn needs_resize(&self) -> bool {
        self.resized.replace(false)
    }
    fn next(&mut self, page: &mut Page) -> Option<Action> {
        if matches!(
            page.title.as_str(),
            "Preparing log preview" | "Clearing local logs"
        ) {
            std::thread::sleep(Duration::from_millis(1));
            return None;
        }
        if self.wake_at_remaining == Some(self.actions.len()) {
            crate::app_lifecycle::artemis_lifecycle_notify(crate::app_lifecycle::BACKGROUND);
        }
        Some(self.actions.pop_front().expect("unexpected extra input"))
    }
}

#[test]
fn wake_keeps_progress_open_but_a_fresh_back_or_exit_still_works() {
    let fixture = Test::new("wake-progress");
    let mut page = Preferences::settings(&fixture.lib).unwrap().display();
    let mut screen = FakeWindow::new([Action::Back, Action::Back, Action::Buttons(u64::MAX)]);
    screen.wake_at_remaining = Some(3);
    assert!(screen.next_continuing(&mut page).is_none());
    assert!(matches!(
        screen.next_continuing(&mut page),
        Some(Action::Back)
    ));
    screen.wake_at_remaining = Some(1);
    assert!(matches!(
        screen.next_continuing(&mut page),
        Some(Action::Buttons(u64::MAX))
    ));
    assert!(crate::app_lifecycle::take_wake());
}

#[test]
fn sleep_during_dirty_settings_confirmation_discards_the_tap_not_the_draft() {
    let mut fixture = Test::new("wake-slider");
    let mut menu = Preferences::settings(&fixture.lib).unwrap();
    let original = fixture.lib.settings.stream.bitrate_kbps;
    let row = menu
        .display()
        .rows
        .iter()
        .position(|r| r.percent.is_some())
        .unwrap();
    let mut w = FakeWindow::new([
        Action::Slide(row, 100),
        Action::Back,
        Action::Confirm,
        Action::Buttons(u64::MAX),
    ]);
    w.wake_at_remaining = Some(2);
    assert!(!drive(
        &mut menu,
        &mut fixture.lib,
        &mut w,
        None,
        &mut |_, _, _| unreachable!()
    )
    .unwrap());
    assert!(crate::app_lifecycle::take_wake());
    assert!(w.actions.is_empty());
    assert_eq!(fixture.lib.settings.stream.bitrate_kbps, original);
    assert!(menu.display().confirmation.is_none());
    assert_eq!(menu.display().rows[row].percent, Some(10));
}

#[test]
fn keyboard_and_mapping_capture_discard_sleep_results_but_exit_wins() {
    use crate::app_lifecycle::*;
    let before = generation();
    artemis_lifecycle_notify(LIBRARY_APPLET);
    assert!(matches!(
        after_applet(before, Reply::Submitted(1)),
        Reply::Submitted(1)
    ));
    artemis_lifecycle_notify(LIBRARY_APPLET | RESUME);
    assert!(matches!(
        after_applet(before, Reply::Submitted("text")),
        Reply::Cancelled
    ));
    assert!(matches!(
        after_applet(before, Reply::Submitted(42u64)),
        Reply::Cancelled
    ));
    assert!(matches!(
        after_applet::<u64>(before, Reply::Exit),
        Reply::Exit
    ));
    assert!(take_wake());
}

fn developer_settings(lib: &Library) -> Preferences {
    let mut menu = Preferences::settings(lib).unwrap();
    let tab = artemis_ui::Page::visible(
        lib.mesh.capabilities(),
        lib.settings.global.show_developer_options,
    )
    .position(|p| p == artemis_ui::Page::Developer)
    .unwrap();
    menu.menu_mut().select_tab(tab);
    menu
}

#[cfg(feature = "switch-usb-probe")]
#[test]
fn aria_link_uses_the_unsaved_theme_and_returns_to_the_same_draft() {
    use artemis_settings::Theme::{AriaDark, AriaLight};
    let mut fixture = Test::new("link-theme-draft");
    let mut menu = Preferences::settings(&fixture.lib).unwrap();
    let home = fixture.lib.home().to_owned();
    menu.menu_mut().select_tab(3);
    for cmd in [Command::Down, Command::Right] {
        assert_eq!(
            menu.dispatch(cmd, &mut fixture.lib, &home, &mut Native)
                .unwrap(),
            Outcome::Stay
        );
    }
    let mut bulk = [0; 16];
    bulk[15] = 1;
    let mut screen = FakeWindow::new([Action::Back]);
    assert_eq!(
        usb_probe::drive(&fixture.lib, &mut screen, menu.theme(), || bulk),
        usb_probe::Next::Stop
    );
    assert_eq!(screen.themes, [AriaLight]);
    assert_eq!(menu.display().theme, AriaLight);
    assert_eq!(fixture.lib.settings.global.theme, AriaDark);
}

#[cfg(feature = "switch-usb-probe")]
#[test]
fn usb_link_returns_to_settings_except_on_applet_exit() {
    let mut fixture = Test::new("usb-link");
    fixture.lib.settings.global.show_developer_options = true;
    let menu = developer_settings(&fixture.lib);
    assert!(menu.render().contains("Test USB display link"));
    for (action, keep_running) in [
        (Action::Back, true),
        (Action::Activate(0), true),
        (Action::Buttons(u64::MAX), false),
    ] {
        let mut screen = FakeWindow::new([action]);
        assert_eq!(
            usb_probe::drive(&fixture.lib, &mut screen, menu.theme(), || [0; 16])
                != usb_probe::Next::Exit,
            keep_running
        );
        assert_eq!(screen.frames, ["USB display link"]);
        assert_eq!(screen.themes, [artemis_settings::Theme::AriaDark]);
        let mut bulk_screen = FakeWindow::new([Action::Back, action]);
        bulk_screen.wake_at_remaining = Some(2);
        let mut values = [0; 16];
        values[0] = 5;
        values[15] = 1;
        assert_eq!(
            usb_probe::drive(&fixture.lib, &mut bulk_screen, menu.theme(), || values)
                != usb_probe::Next::Exit,
            keep_running
        );
        assert!(bulk_screen.actions.is_empty());
        assert!(crate::app_lifecycle::take_wake());
        assert_eq!(bulk_screen.frames, ["Aria Link"]);
        assert_eq!(bulk_screen.themes, [artemis_settings::Theme::AriaDark]);
    }
}

#[test]
fn video_and_other_tabs_return_the_browsers_live_window() {
    let mut fixture = Test::new("runner-handoff");
    let mut screen = FakeWindow::new([]);
    for tab in [0, 1, 0] {
        let mut menu = Preferences::settings(&fixture.lib).unwrap();
        menu.menu_mut().select_tab(tab);
        screen.actions.push_back(Action::Back);
        assert!(drive(
            &mut menu,
            &mut fixture.lib,
            &mut screen,
            None,
            &mut |_, _, _| unreachable!()
        )
        .unwrap());
        assert!(screen.graphics);
        assert_eq!(screen.writes.get(), 0);
    }
    assert!(screen.frames[0].starts_with("Video"));
    assert_ne!(screen.frames[0], screen.frames[1]);
    assert_eq!(screen.frames[0], screen.frames[2]);
}

#[test]
fn live_drag_redraws_in_place_and_saves_the_last_value() {
    let mut fixture = Test::new("runner-slider");
    let mut menu = Preferences::settings(&fixture.lib).unwrap();
    let index = menu
        .display()
        .rows
        .iter()
        .position(|r| r.percent.is_some())
        .unwrap();
    assert!(menu.menu_mut().focus_row(index));
    assert_eq!(menu.menu_mut().focused_field(), Some(Field::Bitrate));
    let mut w = FakeWindow::new([
        Action::Slide(index, 0),
        Action::Slide(index, 1000),
        Action::Slide(index, 100),
        Action::Buttons(1 << 10),
    ]);
    let result = drive(&mut menu, &mut fixture.lib, &mut w, None, &mut |_, _, _| {
        Ok(true)
    });
    assert!(result.unwrap());
    assert!(w.graphics);
    assert_eq!(w.frames.len(), 1);
    assert_eq!(w.slider_values, [Some(0), Some(100), Some(10)]);
    assert_eq!(fixture.lib.settings.stream.bitrate_kbps, 10500);
}

#[test]
fn applet_errors_keep_the_window_and_detached_console_writes_are_blocked() {
    let mut fixture = Test::new("runner-exit");
    for detached in [true, false] {
        let mut menu = Preferences::settings(&fixture.lib).unwrap();
        let mut w = FakeWindow::new([Action::Buttons(u64::MAX)]);
        w.graphics = false;
        w.detached = detached;
        assert!(!drive(
            &mut menu,
            &mut fixture.lib,
            &mut w,
            None,
            &mut |_, _, _| unreachable!()
        )
        .unwrap());
        assert_eq!(w.writes.get(), usize::from(!detached));
        assert_eq!(w.actions.len(), usize::from(detached));
    }
    let mut menu = Preferences::profiles_at(&fixture.lib, 0, ProfileAction::New).unwrap();
    let mut w = FakeWindow::new([Action::Activate(0)]);
    assert!(drive(
        &mut menu,
        &mut fixture.lib,
        &mut w,
        None,
        &mut |_, _, _| unreachable!()
    )
    .is_err());
    assert!(w.graphics);
    assert_eq!(w.writes.get(), 0);

    let mut menu = Preferences::settings(&fixture.lib).unwrap();
    let mut w = FakeWindow::new([Action::Back]);
    w.detached = true;
    assert!(drive(
        &mut menu,
        &mut fixture.lib,
        &mut w,
        None,
        &mut |_, _, _| unreachable!()
    )
    .unwrap());
    assert_eq!(w.writes.get(), 0);
}

#[test]
fn countdown_keeps_one_deadline_and_allows_app_exit() {
    let request = ButtonRequest {
        title: "Chord".into(),
        prompt: "Press buttons".into(),
        current: None,
        can_clear: false,
    };
    let mut w = FakeWindow::new([]);
    let elapsed = Cell::new(0);
    let mut samples = [1, 2, 1 << 10, 1 << 19].into_iter();
    let result = countdown(
        &mut w,
        &request,
        artemis_settings::Theme::BorealisGrey,
        || {
            // Each redraw consumes 10 ms of the current second.
            elapsed.set(elapsed.get() + 5);
            Duration::from_millis(elapsed.get())
        },
        |ms| {
            assert_eq!(ms, 990);
            elapsed.set(elapsed.get() + u64::from(ms));
            samples.next().unwrap()
        },
    );
    let Reply::Submitted(mask) = result else {
        panic!("missing mask")
    };
    assert_eq!(mask, 3 | (1 << 10));
    assert_eq!(elapsed.get(), 4000);
    assert_eq!(w.frames.len(), 4);
    assert_eq!(w.themes, [artemis_settings::Theme::BorealisGrey; 4]);
    assert_eq!(w.writes.get(), 0);
    w.graphics = false;
    assert!(matches!(
        countdown(
            &mut w,
            &request,
            artemis_settings::Theme::Pink,
            || Duration::ZERO,
            |_| u64::MAX
        ),
        Reply::Exit
    ));
    assert_eq!(w.writes.get(), 1);
    w.detached = true;
    assert!(matches!(
        countdown(
            &mut w,
            &request,
            artemis_settings::Theme::Pink,
            || Duration::ZERO,
            |_| unreachable!()
        ),
        Reply::Exit
    ));
    assert_eq!(w.writes.get(), 1);
}

#[test]
fn recording_uses_commit_and_review_stays_local() {
    let mut fixture = Test::new("logging-ui");
    fixture.lib.settings.global.show_developer_options = true;
    let mut logging = Logging::open(&fixture.lib).unwrap();
    for save in [false, true] {
        let mut menu = developer_settings(&fixture.lib);
        let index = menu
            .display()
            .rows
            .iter()
            .position(|r| r.label == "Record Diagnostic Logs")
            .unwrap();
        let mut w = FakeWindow::new([
            Action::Activate(index),
            if save {
                Action::Buttons(1 << 10)
            } else {
                Action::Back
            },
        ]);
        if !save {
            w.actions.push_back(Action::Buttons(1 << 11));
        }
        assert!(drive(
            &mut menu,
            &mut fixture.lib,
            &mut w,
            Some(&mut logging),
            &mut |_, _, _| unreachable!()
        )
        .unwrap());
        assert_eq!(logging.enabled(), save);
    }
    fs::write(
        fixture.lib.home().join("stream_diag.log"),
        "stream sample\ntoken=fixture-secret\n",
    )
    .unwrap();
    fs::write(fixture.lib.home().join("vpn.log"), "tunnel sample\n").unwrap();
    let mut menu = Preferences::settings(&fixture.lib).unwrap();
    let home = fixture.lib.home().to_owned();
    menu.menu_mut().select_tab(3);
    // The worker progress page follows the uncommitted theme preview.
    for cmd in [Command::Down, Command::Right] {
        assert_eq!(
            menu.dispatch(cmd, &mut fixture.lib, &home, &mut Native)
                .unwrap(),
            Outcome::Stay
        );
    }
    assert_eq!(menu.display().theme, artemis_settings::Theme::AriaLight);
    assert_eq!(
        fixture.lib.settings.global.theme,
        artemis_settings::Theme::AriaDark
    );
    let mut w = FakeWindow::new([]);
    assert!(maintenance::open(
        &mut menu,
        &mut w,
        Field::UploadLogs,
        Some(&logging)
    ));
    assert_eq!(w.themes, [artemis_settings::Theme::AriaLight]);
    assert_eq!(menu.display().theme, artemis_settings::Theme::AriaLight);
    assert_eq!(menu.display().tabs, ["stream_diag.log", "vpn.log"]);
    assert!(menu.render().contains("stream sample"));
    assert!(menu.render().contains("<redacted>"));
    assert!(!menu.render().contains("fixture-secret"));
    assert!(menu.display().footer.contains("Upload unavailable"));
    let home = fixture.lib.home().to_owned();
    assert_eq!(
        menu.touch(Action::Tab(1), &mut fixture.lib, &home).unwrap(),
        Outcome::Stay
    );
    assert!(menu.render().contains("tunnel sample"));
    assert_eq!(
        menu.input(2, &mut fixture.lib, &home).unwrap(),
        Outcome::Stay
    );
    assert!(menu.dialog.is_none());
    assert!(home.join("stream_diag.log").exists());
    assert!(home.join("vpn.log").exists());
    assert_eq!(w.writes.get(), 0);
}

#[cfg(feature = "switch-tls")]
#[test]
fn publishing_requires_full_review_and_two_distinct_choices() {
    let mut fixture = Test::new("publish-consent");
    fixture.lib.settings.stream.swap_ui_xy = true;
    fixture.lib.settings.stream.swap_ui_ab = true;
    let mut logging = Logging::open(&fixture.lib).unwrap();
    let home = fixture.lib.home();
    // Generated fixture only. The consent test replaces the entire job queue.
    fs::write(home.join("diagnostics.token"), "fixture".repeat(6)).unwrap();
    fs::write(home.join("stream_diag.log"), "frames=999\n日").unwrap();
    fs::write(home.join("vpn.log"), "latency=88").unwrap();

    for reply in [
        Action::Buttons(1),
        Action::Back,
        Action::Buttons(u64::MAX),
        Action::Buttons(4),
        Action::Confirm,
    ] {
        let mut menu = Preferences::settings(&fixture.lib).unwrap();
        let snapshot = logging.review("1").unwrap();
        let title = snapshot.title().to_owned();
        let body = snapshot.body().to_owned();
        let mut reader = Reader::logs(snapshot).unwrap();
        assert_eq!(reader.display(&menu.menu).tabs[2], "Public issue");
        assert!(reader.prepare(Action::Buttons(8), &menu.menu).is_none());
        assert!(reader.touch(Action::Tab(2)));
        assert!(reader.prepare(Action::Buttons(8), &menu.menu).is_none());
        // One step can pass a whole wrapped line. Collect every row shown.
        let mut shown = std::collections::BTreeMap::new();
        for _ in 0..100 {
            let page = reader.display(&menu.menu);
            let position = page.title.rsplit_once("  ").unwrap().1;
            let row: usize = position.split_once('/').unwrap().0.parse().unwrap();
            for (i, r) in page.rows[..=page.selected].iter().enumerate() {
                shown.insert(row + i - page.selected, r.label.replace('\n', ""));
            }
            if page.footer.contains("Prepare public issue") {
                break;
            }
            assert!(reader.prepare(Action::Buttons(8), &menu.menu).is_none());
            assert!(reader.respond(Command::Down));
        }
        assert!(shown.keys().copied().eq(1..=shown.len()));
        let labels: String = shown.into_values().collect();
        assert!(labels.contains("PUBLIC GitHub issue"));
        assert!(labels.contains("9SpeedRoll/AriaNX"));
        assert!(labels.contains("Anyone can read both logs."));
        assert!(labels.contains(&format!("TITLE{title}BODY{}", body.replace('\n', ""))));
        for action in [
            Action::Buttons(4),
            Action::Buttons(12),
            Action::Buttons(2),
            Action::Activate(0),
            Action::Confirm,
        ] {
            assert!(reader.prepare(action, &menu.menu).is_none());
        }
        let first = if reply == Action::Confirm {
            Action::Activate(reader.display(&menu.menu).selected)
        } else {
            Action::Buttons(8)
        };
        let review = reader.prepare(first, &menu.menu).unwrap();
        assert!(reader.prepare(first, &menu.menu).is_none());
        menu.dialog = Some(Dialog::Reader(reader));
        let mut w = FakeWindow::new([
            Action::Buttons(2),
            Action::Buttons(8),
            Action::Buttons(12),
            reply,
        ]);
        if reply == Action::Buttons(4) {
            w.graphics = false;
        }
        let mut enqueued = false;
        let keep = maintenance::publish(&mut menu, &mut w, review, |approved| {
            assert!(matches!(reply, Action::Buttons(4) | Action::Confirm));
            enqueued = true;
            assert_eq!(approved.title(), title);
            assert_eq!(approved.body(), body);
            let (tx, rx) = std::sync::mpsc::channel();
            let result = if reply == Action::Confirm {
                Err(std::io::ErrorKind::TimedOut.into())
            } else {
                Ok(artemis_diagnostics::Issue {
                    number: 9,
                    url: "https://github.com/9SpeedRoll/AriaNX/issues/9".into(),
                })
            };
            tx.send(result).unwrap();
            Ok(rx)
        });
        assert!(w.actions.is_empty());
        assert_eq!(keep, reply != Action::Buttons(u64::MAX));
        assert_eq!(
            enqueued,
            matches!(reply, Action::Buttons(4) | Action::Confirm)
        );
        match reply {
            Action::Buttons(4) => {
                assert!(menu.render().contains("Public issue created"));
                assert!(w.writes.get() >= 2);
            }
            Action::Confirm => assert!(menu.render().contains("issue may already exist")),
            _ if keep => assert!(menu.render().contains("Nothing sent")),
            _ => {}
        }
    }
}

#[cfg(not(feature = "switch-tls"))]
#[test]
fn token_never_enables_publishing_in_local_builds() {
    let fixture = Test::new("local-build");
    fs::write(
        fixture.lib.home().join("diagnostics.token"),
        "fixture".repeat(6),
    )
    .unwrap();
    let mut logging = Logging::open(&fixture.lib).unwrap();
    let menu = Preferences::settings(&fixture.lib).unwrap();
    let page = Reader::logs(logging.review("1").unwrap())
        .unwrap()
        .display(&menu.menu);
    assert_eq!(page.tabs.len(), 2);
    assert!(page.footer.contains("Upload unavailable"));
}

#[test]
fn local_log_reader_opens_at_latest_attempt_after_redacted_history() {
    let fixture = Test::new("log-tail");
    let old = "[2026-12-21 14:21:02] [INFO] [Stream] <redacted>\n".repeat(30);
    let latest = "[2026-12-21 14:26:50] [INFO] [Stream] Pairing attempt 0 PC check failed last_stage=HTTP transport elapsed_ms=27\n";
    fs::write(
        fixture.lib.home().join("stream_diag.log"),
        format!("{old}{latest}"),
    )
    .unwrap();
    fs::write(
        fixture.lib.home().join("vpn.log"),
        format!("{old}latest VPN event\n"),
    )
    .unwrap();
    let mut logging = Logging::open(&fixture.lib).unwrap();
    let menu = Preferences::settings(&fixture.lib).unwrap();
    let mut reader = Reader::logs(logging.review("1").unwrap()).unwrap();
    let page = reader.display(&menu.menu);
    let text = page
        .rows
        .iter()
        .map(|r| r.label.replace('\n', ""))
        .collect::<String>();
    assert!(text.ends_with(latest.trim_end()));
    assert!(reader.respond(Command::PageUp));
    assert!(reader
        .display(&menu.menu)
        .rows
        .iter()
        .any(|r| r.label.contains("<redacted>")));
    assert!(reader.touch(Action::Tab(1)));
    let page = reader.display(&menu.menu);
    assert_eq!(page.rows[page.selected].label, "latest VPN event");
}

#[test]
fn clear_requires_separate_unambiguous_confirmation_and_honors_swaps() {
    let mut fixture = Test::new("logging-clear");
    fixture.lib.settings.stream.swap_ui_xy = true;
    let logging = Logging::open(&fixture.lib).unwrap();
    let mut menu = Preferences::settings(&fixture.lib).unwrap();
    let files = [
        "stream_diag.log",
        "vpn.log",
        "stream_diag.log.1",
        "vpn.log.1",
    ]
    .map(|file| fixture.lib.home().join(file));
    for file in &files {
        fs::write(file, "sample").unwrap();
    }
    let mut w = FakeWindow::new([
        Action::Buttons(1),
        Action::Buttons(4),
        Action::Buttons(9),
        Action::Back,
    ]);
    assert!(maintenance::open(
        &mut menu,
        &mut w,
        Field::ClearLogs,
        Some(&logging)
    ));
    assert!(menu.dialog.is_none());
    assert!(!w.confirmed_with_save);
    assert!(files.iter().all(|p| p.exists()));
    let mut w = FakeWindow::new([Action::Buttons(u64::MAX)]);
    assert!(!maintenance::open(
        &mut menu,
        &mut w,
        Field::ClearLogs,
        Some(&logging)
    ));
    assert!(files.iter().all(|p| p.exists()));
    for confirm in [Action::Buttons(8), Action::Confirm] {
        for file in &files {
            fs::write(file, "sample").unwrap();
        }
        let mut w = FakeWindow::new([confirm]);
        assert!(maintenance::open(
            &mut menu,
            &mut w,
            Field::ClearLogs,
            Some(&logging)
        ));
        assert!(menu.render().contains("Local logs cleared"));
        assert!(files.iter().all(|p| !p.exists()));
        assert!(fixture.lib.home().join("settings.json").is_file());
        menu.dialog = None;
    }
}

#[test]
fn dirty_mesh_status_refreshes_the_visible_page_before_next_input() {
    let mut fixture = Test::new("runner-status");
    fixture.lib.settings.global.remote_access_provider = 1;
    let caps = Capabilities {
        wireguard: Some(true),
        ..Default::default()
    };
    let mut menu = Preferences::settings_with(&fixture.lib, caps, "en-US").unwrap();
    menu.menu_mut().select_tab(4);
    let status = "Connection";
    let detail = |menu: &Preferences| {
        menu.display()
            .rows
            .into_iter()
            .find(|r| r.label == status)
            .unwrap()
            .detail
    };
    let before = detail(&menu);
    fixture.lib.mesh_effect(&Effect::Connect(1)).unwrap();
    let mut w = FakeWindow::new([Action::Back]);
    assert!(drive(
        &mut menu,
        &mut fixture.lib,
        &mut w,
        None,
        &mut |_, _, _| unreachable!()
    )
    .unwrap());
    assert!(w.frames.len() >= 2);
    assert_ne!(detail(&menu), before);
}

#[test]
fn mesh_runs_only_after_commit_even_when_restart_notice_fails() {
    let mut fixture = Test::new("runner-mesh");
    let caps = Capabilities {
        wireguard: Some(true),
        ..Default::default()
    };
    let mut menu = Preferences::settings_with(&fixture.lib, caps, "en-US").unwrap();
    let mut w = FakeWindow::new([
        Action::Tab(4),
        Action::Adjust(1, -1),
        Action::Back,
        Action::Buttons(1 << 11),
    ]);
    assert!(drive(
        &mut menu,
        &mut fixture.lib,
        &mut w,
        None,
        &mut |_, _, _| unreachable!()
    )
    .unwrap());
    assert_eq!(fixture.lib.settings.global.remote_access_provider, 0);
    assert!(fixture.lib.mesh.status().status.is_none());

    let home = fixture.lib.home().to_owned();
    let mut menu = Preferences::settings_with(&fixture.lib, caps, "en-US").unwrap();
    let mut w = FakeWindow::new([
        Action::Tab(3),
        Action::Activate(0),
        Action::Activate(2),
        Action::Tab(4),
        Action::Adjust(1, -1),
        Action::Buttons(1 << 10),
    ]);
    let mut called = false;
    let err = drive(
        &mut menu,
        &mut fixture.lib,
        &mut w,
        None,
        &mut |effect, _, _| {
            assert_eq!(effect, Effect::Restart);
            assert_eq!(Settings::load(&home)?.global.remote_access_provider, 1);
            called = true;
            Err("restart notice".into())
        },
    )
    .unwrap_err();
    assert!(called);
    assert_eq!(err.to_string(), "restart notice");
    assert!(fixture.lib.mesh.status().status.is_some());
    assert!(w.graphics);
}

#[cfg(feature = "switch-usb-probe")]
#[test]
fn link_details_and_console_respect_swapped_buttons() {
    let mut fixture = Test::new("usb-details");
    fixture.lib.settings.stream.swap_ui_ab = true;
    fixture.lib.settings.stream.swap_ui_xy = true;
    let mut ready = [0; 16];
    ready[0] = 5;
    ready[5] = 48589;
    ready[15] = 1;
    let mut screen = FakeWindow::new([Action::Buttons(8), Action::Buttons(2)]);
    screen.graphics = false;
    let theme = artemis_settings::Theme::Pink;
    assert_eq!(
        usb_probe::drive(&fixture.lib, &mut screen, theme, || ready),
        usb_probe::Next::Connect
    );
    assert_eq!(screen.writes.get(), 2);
    assert_eq!(screen.themes, [theme; 2]);
    let mut stop = FakeWindow::new([Action::Buttons(1)]);
    assert_eq!(
        usb_probe::drive(&fixture.lib, &mut stop, theme, || ready),
        usb_probe::Next::Stop
    );
    for (field, value) in [(6, 0x828c), (14, 1), (14, 2)] {
        let mut failed = ready;
        failed[field] = value;
        let mut screen = FakeWindow::new([Action::Activate(0)]);
        assert_eq!(
            usb_probe::drive(&fixture.lib, &mut screen, theme, || failed),
            usb_probe::Next::Stop
        );
    }
}

#[cfg(feature = "switch-usb-probe")]
#[test]
fn only_explicit_connect_keeps_the_ready_bulk_link() {
    let fixture = Test::new("usb-ready");
    let theme = fixture.lib.settings.global.theme;
    for (action, next) in [
        (Action::Activate(0), usb_probe::Next::Connect),
        (Action::Back, usb_probe::Next::Stop),
        (Action::Buttons(u64::MAX), usb_probe::Next::Exit),
    ] {
        let mut screen = FakeWindow::new([action]);
        let mut ready = [0; 16];
        ready[0] = 5;
        ready[5] = 47989;
        ready[15] = 1;
        assert_eq!(
            usb_probe::drive(&fixture.lib, &mut screen, theme, || ready),
            next
        );
    }
}
