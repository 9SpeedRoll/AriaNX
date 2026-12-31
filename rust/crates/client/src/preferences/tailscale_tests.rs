use super::*;
use crate::preferences::tests::Test;
use std::{cell::Cell, collections::VecDeque};

#[derive(Default)]
struct Screen {
    events: VecDeque<Action>,
    wake: bool,
    answers: VecDeque<Reply<String>>,
    frames: Vec<String>,
    themes: Vec<artemis_settings::Theme>,
    console: bool,
    codes: Vec<bool>,
}
impl Screen {
    fn new(events: impl IntoIterator<Item = Action>) -> Self {
        Self {
            events: events.into_iter().collect(),
            ..Default::default()
        }
    }
    fn enter(&mut self, values: &[&str]) {
        self.answers
            .extend(values.iter().map(|v| Reply::Submitted((*v).into())));
    }
}
impl Surface for Screen {
    fn show_page(&mut self, page: &Page) -> bool {
        let text = console_page(page);
        assert!(!text.contains("private-fixture"));
        self.codes.push(page.qr_code().is_some());
        self.frames.push(text);
        self.themes.push(page.theme);
        !self.console
    }
    fn print_console(&self, text: &str) -> bool {
        assert!(!text.contains("private-fixture"));
        true
    }
    fn needs_resize(&self) -> bool {
        false
    }
    fn next(&mut self, page: &mut Page) -> Option<Action> {
        if page.title == "Tailscale device" || page.title == "Tailscale / Requesting sign-in" {
            thread::sleep(Duration::from_millis(1));
            return None;
        }
        if std::mem::take(&mut self.wake) {
            crate::app_lifecycle::artemis_lifecycle_notify(crate::app_lifecycle::BACKGROUND);
        }
        Some(self.events.pop_front().expect("unexpected input request"))
    }
}
impl Applets for Screen {
    fn keyboard(&mut self, request: &KeyboardRequest) -> Result<Reply<String>> {
        assert!(request.sensitive && request.initial.is_empty() && request.hint.is_empty());
        self.answers
            .pop_front()
            .ok_or_else(|| "private-fixture keyboard error".into())
    }
    fn capture(&mut self) -> Result<Reply<u64>> {
        unreachable!()
    }
}

#[test]
fn wake_during_sign_in_neither_cancels_nor_grants_consent() {
    let t = Test::new("ts-wake");
    for stale in [Action::Back, Action::Activate(0)] {
        let mut screen = Screen::new([stale, Action::Back]);
        screen.wake = true;
        let mut p = page(&t.lib, "Sign in", &["Open browser"]);
        assert_eq!(input(&t.lib, &mut screen, &mut p), Ok(None));
        assert_eq!(input(&t.lib, &mut screen, &mut p), Err(Stop::Back));
        assert!(crate::app_lifecycle::take_wake());
    }
}

#[test]
fn settings_save_opens_local_choices_before_any_connection() {
    let mut t = Test::new("ts-connect-menu");
    t.lib.settings.global.theme = artemis_settings::Theme::BorealisGrey;
    t.lib.settings.global.remote_access_provider = 4;
    let mut menu = Preferences::settings_with(&t.lib, t.lib.mesh.capabilities(), "en-US").unwrap();
    menu.menu_mut().select_tab(2);
    let connect = menu
        .display()
        .rows
        .iter()
        .position(|r| r.label == "Sign in / Sign out")
        .unwrap();
    let mut screen = Screen::new([Action::Activate(connect), Action::Activate(1), Action::Back]);
    screen.answers.push_back(Reply::Cancelled);
    assert!(drive(
        &mut menu,
        &mut t.lib,
        &mut screen,
        None,
        &mut |_, _, _| unreachable!()
    )
    .unwrap());
    assert!(screen.frames.iter().any(|s| s.contains("New device")));
    assert!(screen
        .themes
        .iter()
        .all(|&theme| theme == artemis_settings::Theme::BorealisGrey));
    assert!(!screen.console && screen.answers.is_empty());
    assert!(!t.lib.mesh.pending() && t.lib.mesh.status().active_provider.is_none());
    assert_eq!(artemis_tsnx::saved_protection(t.lib.home()), Ok(None));
}

#[test]
fn credentials_are_masked_and_dropped_on_mismatch_or_keyboard_error() {
    let t = Test::new("ts-mismatch");
    let mut screen = Screen::new([Action::Activate(1), Action::Activate(0)]);
    screen.enter(&[
        "private-fixture-key",
        "private-fixture-password",
        "different",
    ]);
    assert!(
        matches!(options(&t.lib, &mut screen, false), Err(Stop::Error(msg)) if msg.contains("did not match"))
    );
    assert!(
        matches!(new_password(&mut screen), Err(Stop::Error(msg)) if !msg.contains("private-fixture"))
    );
    assert_eq!(artemis_tsnx::saved_protection(t.lib.home()), Ok(None));
}

#[test]
fn connect_with_saved_device_keeps_settings_visible() {
    let t = Test::new("ts-fast-connect");
    let dir = t.lib.home().join("tailscale");
    std::fs::create_dir_all(&dir).unwrap();
    let state = dir.join("state.bin");
    std::fs::write(&state, b"ARTTS01\0\x01\0\0\0").unwrap();
    let mut screen = Screen::new([]);
    let result = options(&t.lib, &mut screen, true);
    std::fs::remove_file(state).unwrap();
    std::fs::remove_dir(dir).unwrap();
    let (_, challenge) = result.unwrap();
    assert!(challenge.is_none());
    assert!(screen.frames.is_empty(), "{:?}", screen.frames);
}

#[test]
fn protected_device_requires_unlock_and_explicit_removal() {
    let t = Test::new("ts-protected");
    let dir = t.lib.home().join("tailscale");
    std::fs::create_dir_all(&dir).unwrap();
    let state = dir.join("state.bin");
    // Only the header is needed to choose the dialog. A truncated identity
    // must never be silently replaced when a protection change is requested.
    let header = b"ARTTS01\0\x01\0\x01\0";
    std::fs::write(&state, header).unwrap();
    let mut screen = Screen::new([Action::Activate(0)]);
    screen.answers.push_back(Reply::Cancelled);
    assert!(matches!(
        options(&t.lib, &mut screen, false),
        Err(Stop::Back)
    ));
    assert!(screen.answers.is_empty());
    assert!(screen
        .frames
        .iter()
        .any(|s| s.contains("Change passphrase")));

    let mut direct = Screen::new([]);
    direct.answers.push_back(Reply::Cancelled);
    assert!(matches!(
        options(&t.lib, &mut direct, true),
        Err(Stop::Back)
    ));
    assert!(direct.answers.is_empty());
    assert!(direct.frames.is_empty());
    let mut cancel = Screen::new([Action::Activate(5), Action::Activate(0)]);
    assert!(matches!(
        options(&t.lib, &mut cancel, false),
        Err(Stop::Back)
    ));
    assert!(state.exists());
    let mut screen = Screen::new([Action::Activate(4), Action::Activate(0), Action::Back]);
    assert!(matches!(
        options(&t.lib, &mut screen, false),
        Err(Stop::Back)
    ));
    let mut screen = Screen::new([Action::Activate(4), Action::Activate(1)]);
    screen.enter(&["private-fixture-password"]);
    assert!(
        matches!(options(&t.lib, &mut screen, false), Err(Stop::Error(msg)) if !msg.contains("private-fixture"))
    );
    assert!(screen.answers.is_empty());
    assert_eq!(std::fs::read(&state).unwrap(), header);
    std::fs::remove_file(state).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn offline_unlock_failure_stops_interactive_launch_before_approval() {
    let mut t = Test::new("ts-unlock-failure");
    t.lib.settings.global.remote_access_provider = 4;
    // The provider rejects this truncated file before constructing a network.
    let dir = t.lib.home().join("tailscale");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("state.bin"), b"ARTTS01\0\x01\0\x01\0").unwrap();
    let mut screen = Screen::new([Action::Activate(2)]);
    screen.enter(&["private-fixture-password"]);
    assert!(matches!(connect(&mut t.lib, &mut screen, false),
        Err(Stop::Error(msg)) if msg.contains("sign-in failed")));
    assert!(screen
        .frames
        .iter()
        .any(|s| s.contains("Requesting sign-in")));
    assert!(!screen
        .frames
        .iter()
        .any(|s| s.contains("Approve this device")));
    t.lib.mesh.shutdown();
    std::fs::remove_file(dir.join("state.bin")).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

#[test]
fn new_sign_in_choices_are_local_until_launch() {
    let t = Test::new("ts-methods");
    for method in 0..3 {
        let mut screen = Screen::new([Action::Activate(method), Action::Activate(0)]);
        if method == 1 {
            screen.enter(&["private-fixture-key"]);
        }
        screen.enter(&["private-fixture-password", "private-fixture-password"]);
        let (_launch, handle) = options(&t.lib, &mut screen, false).unwrap();
        assert_eq!(handle.is_some(), method == 2);
        assert!(screen.answers.is_empty());
        assert_eq!(artemis_tsnx::saved_protection(t.lib.home()), Ok(None));
    }
}

#[derive(Default)]
struct Pending {
    polls: Cell<usize>,
    replace: bool,
}
impl Challenge for Pending {
    fn status(&self) -> LoginStatus {
        LoginStatus::Waiting
    }
    fn take_url(&self) -> Option<Zeroizing<String>> {
        let i = self.polls.get();
        self.polls.set(i + 1);
        (i == 0 || (i == 2 && self.replace))
            .then(|| Zeroizing::new(format!("https://example.invalid/private-fixture/{i}")))
    }
}

#[test]
fn approval_needs_separate_consent_for_browser_and_qr() {
    let t = Test::new("ts-approval");
    for (events, opens, scan) in [
        (vec![Action::Focus(1), Action::Buttons(5)], 0, false),
        (vec![Action::Activate(1)], 1, false),
        (vec![Action::Activate(2)], 0, true),
    ] {
        let mut screen = Screen::new(events.into_iter().chain([Action::Back]));
        let mut count = 0;
        assert_eq!(
            approve(&t.lib, &mut screen, &Pending::default(), false, |url| {
                assert!(url.ends_with("/private-fixture/0"));
                count += 1;
                false
            }),
            Err(Stop::Back)
        );
        assert_eq!(count, opens);
        assert_eq!(screen.frames.iter().any(|s| s.contains(SCAN)), scan);
    }
}

#[test]
fn new_challenge_discards_consent_from_previous_frame() {
    let t = Test::new("ts-replace");
    let mut screen = Screen::new([Action::Focus(1), Action::Buttons(1), Action::Back]);
    let pending = Pending {
        replace: true,
        ..Default::default()
    };
    assert_eq!(
        approve(&t.lib, &mut screen, &pending, false, |_| unreachable!()),
        Err(Stop::Back)
    );
    assert!(screen.frames.last().unwrap().contains("> Cancel"));
}

#[test]
fn swapped_buttons_and_console_fallback_still_require_consent() {
    let mut t = Test::new("ts-swap");
    t.lib.settings.stream.swap_ui_ab = true;
    let mut screen = Screen::new([
        Action::Focus(1),
        Action::Buttons(2),
        Action::Activate(2),
        Action::Buttons(1),
    ]);
    screen.console = true;
    let mut opened = 0;
    assert_eq!(
        approve(&t.lib, &mut screen, &Pending::default(), false, |_| {
            opened += 1;
            true
        }),
        Err(Stop::Back)
    );
    assert_eq!(opened, 1);
    assert!(screen.events.is_empty());
}

#[test]
fn mesh_qr_shortcut_saves_before_storage_prompt_and_can_cancel() {
    let mut t = Test::new("ts-qr-setup");
    let mut menu = Preferences::settings_with(&t.lib, t.lib.mesh.capabilities(), "en-US").unwrap();
    menu.menu_mut().select_tab(2);
    let setup = menu
        .display()
        .rows
        .iter()
        .position(|r| r.label == "Set Up Connection")
        .unwrap();
    let mut screen = Screen::new([
        Action::Activate(setup),
        Action::Activate(2),
        Action::Activate(setup + 1),
        Action::Back,
        Action::Back,
    ]);
    assert!(drive(
        &mut menu,
        &mut t.lib,
        &mut screen,
        None,
        &mut |_, _, _| unreachable!()
    )
    .unwrap());
    assert_eq!(t.lib.settings.global.remote_access_provider, 4);
    assert!(screen
        .frames
        .iter()
        .any(|s| s.contains("Save Tailscale device")));
    assert!(!screen.frames.iter().any(|s| s.contains("Use key file")));
    assert!(!t.lib.mesh.pending());
    assert!(screen
        .frames
        .last()
        .unwrap()
        .contains("Connect to Tailscale"));
    assert!(screen.events.is_empty());
}

#[test]
fn qr_shortcut_only_shows_first_challenge() {
    let t = Test::new("ts-qr-first");
    let mut screen = Screen::new([Action::Focus(0), Action::Back]);
    let pending = Pending {
        replace: true,
        ..Default::default()
    };
    assert_eq!(
        approve(&t.lib, &mut screen, &pending, true, |_| unreachable!()),
        Err(Stop::Back)
    );
    assert_eq!(screen.codes, [false, true, false]);
}
