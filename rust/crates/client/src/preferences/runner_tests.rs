use super::super::tests::Test;
use super::*;
use artemis_settings::Settings;
use artemis_ui::Field;
use std::{cell::Cell, collections::VecDeque, rc::Rc};

#[derive(Default)]
struct FakeWindow {
    graphics: Rc<Cell<bool>>,
    detached: bool,
    resized: Cell<bool>,
    frames: Vec<String>,
    writes: Cell<usize>,
    actions: VecDeque<Action>,
}
impl FakeWindow {
    fn new(actions: impl IntoIterator<Item = Action>) -> Self {
        let w = Self {
            actions: actions.into_iter().collect(),
            ..Default::default()
        };
        w.graphics.set(true);
        w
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
        self.graphics.get()
    }
    fn print_console(&self, text: &str) -> bool {
        assert!(!self.graphics.get());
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
    fn next(&mut self, _: &mut Page) -> Option<Action> {
        Some(self.actions.pop_front().expect("unexpected extra input"))
    }
    fn restore_console(&mut self) -> bool {
        self.graphics.set(false);
        !self.detached
    }
    fn reopen(&mut self) {
        assert!(!self.graphics.replace(true));
    }
}

#[test]
fn switch_to_console_for_effects_then_return_to_touch_input() {
    let mut fixture = Test::new("runner-effect");
    let mut menu = Preferences::settings(&fixture.lib).unwrap();
    menu.menu_mut().select_tab(2);
    let i = menu
        .display()
        .rows
        .iter()
        .position(|r| r.label == "Check for Updates")
        .unwrap();
    let mut w = FakeWindow::new([Action::Activate(i), Action::Tab(0), Action::Back]);
    w.resized.set(true);
    let graphics = w.graphics.clone();
    let mut effects = Vec::new();
    assert!(drive(&mut menu, &mut fixture.lib, &mut w, &mut |effect| {
        assert!(!graphics.get());
        effects.push(effect);
        Ok(())
    })
    .unwrap());
    assert_eq!(effects, [Effect::Action(Field::CheckUpdate)]);
    assert!(!graphics.get());
    assert_eq!(w.writes.get(), 0);
    assert_eq!(w.frames.len(), 4);
    assert!(w.frames.last().unwrap().starts_with("Video"));
}

#[test]
fn exit_and_errors_never_leave_display_owned_or_print_after_restore_failure() {
    let mut fixture = Test::new("runner-exit");
    for detached in [true, false] {
        let mut menu = Preferences::settings(&fixture.lib).unwrap();
        let mut w = FakeWindow::new([Action::Buttons(u64::MAX)]);
        w.graphics.set(false);
        w.detached = detached;
        assert!(!drive(&mut menu, &mut fixture.lib, &mut w, &mut |_| unreachable!()).unwrap());
        assert_eq!(w.writes.get(), usize::from(!detached));
        assert_eq!(w.actions.len(), usize::from(detached));
    }
    let mut menu = Preferences::profiles_at(&fixture.lib, 0, ProfileAction::New).unwrap();
    let mut w = FakeWindow::new([Action::Activate(0)]);
    assert!(drive(&mut menu, &mut fixture.lib, &mut w, &mut |_| unreachable!()).is_err());
    assert!(!w.graphics.get());
    assert_eq!(w.writes.get(), 0);

    let mut menu = Preferences::settings(&fixture.lib).unwrap();
    let mut w = FakeWindow::new([Action::Back]);
    w.detached = true;
    assert!(!drive(&mut menu, &mut fixture.lib, &mut w, &mut |_| unreachable!()).unwrap());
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
    assert_eq!(w.writes.get(), 0);
    w.graphics.set(false);
    assert!(matches!(
        countdown(&mut w, &request, || Duration::ZERO, |_| u64::MAX),
        Reply::Exit
    ));
    assert_eq!(w.writes.get(), 1);
    w.detached = true;
    assert!(matches!(
        countdown(&mut w, &request, || Duration::ZERO, |_| unreachable!()),
        Reply::Exit
    ));
    assert_eq!(w.writes.get(), 1);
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
    menu.menu_mut().select_tab(2);
    let status = menu.menu.text("settings/wireguard_status").to_owned();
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
    assert!(drive(&mut menu, &mut fixture.lib, &mut w, &mut |_| unreachable!()).unwrap());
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
    let mut w = FakeWindow::new([Action::Tab(2), Action::Adjust(0, 1), Action::Back]);
    assert!(drive(&mut menu, &mut fixture.lib, &mut w, &mut |_| unreachable!()).unwrap());
    assert_eq!(fixture.lib.settings.global.remote_access_provider, 0);
    assert!(fixture.lib.mesh.status().status.is_none());

    let home = fixture.lib.home().to_owned();
    let mut menu = Preferences::settings_with(&fixture.lib, caps, "en-US").unwrap();
    let mut w = FakeWindow::new([
        Action::Activate(0),
        Action::Activate(2),
        Action::Tab(2),
        Action::Adjust(0, 1),
        Action::Buttons(1 << 10),
    ]);
    let mut called = false;
    let err = drive(&mut menu, &mut fixture.lib, &mut w, &mut |effect| {
        assert_eq!(effect, Effect::Restart);
        assert_eq!(Settings::load(&home)?.global.remote_access_provider, 1);
        called = true;
        Err("restart notice".into())
    })
    .unwrap_err();
    assert!(called);
    assert_eq!(err.to_string(), "restart notice");
    assert!(fixture.lib.mesh.status().status.is_some());
    assert!(!w.graphics.get());
}
