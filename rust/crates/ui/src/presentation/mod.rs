//! Text presentation for the Switch console and keyboard-driven hosts.
//!
//! Keep one menu per open screen. Pass newly pressed keys to [Menu::input].
//! Supply results only for a matching request. Back cancels a pending
//! request, closes a modal, or asks before discarding global edits. Save commits
//! the draft to disk before publishing its values through the caller's state.
mod form;
mod profiles;
mod render;

use crate::{Capabilities, Effect, Field, MeshStatus, Page, ProfileEditor, SettingsPage};
use artemis_locale::Catalog;
use artemis_settings::{MappingLayout, ProfileStore, Settings};
pub use profiles::{profile_export_allowed, settings_document};
pub use render::{Item, View};
use render::{Op, Panel};
use std::{
    io,
    path::{Path, PathBuf},
};

/// Pinned Borealis ControllerButton ordinals, including the Guide override.
pub const BUTTON_NAMES: [&str; 17] = [
    "ZL", "L", "LS", "Up", "Right", "Down", "Left", "Minus", "Guide", "Plus", "RS", "Y", "B", "A",
    "X", "R", "ZR",
];

/// Input events can carry a setup key and intentionally omit Debug.
pub enum Command {
    Idle,
    Up,
    Down,
    Left,
    Right,
    Accept,
    /// Explicit acceptance of a two-button confirmation dialog.
    Confirm,
    Back,
    Edit,
    Delete,
    Save,
    Previous,
    Next,
    PageUp,
    PageDown,
    Text(String),
    Buttons(Vec<i32>),
    /// The platform must validate VPN configuration and auth key files
    /// before supplying their paths. Import/export paths must end in .json.
    File(PathBuf),
}
impl Command {
    /// libnx HidNpadButton downs. A device-disconnect sentinel is inert.
    pub fn pad(keys: u64) -> Self {
        if keys == u64::MAX {
            return Self::Idle;
        }
        let pressed = |mask: u64| keys & mask != 0;
        if pressed(2) {
            Self::Back
        } else if pressed(1 << 10) {
            Self::Save
        } else if pressed(4) {
            Self::Delete
        } else if pressed(8) {
            Self::Edit
        } else if pressed(1) {
            Self::Accept
        } else if pressed(1 << 6) {
            Self::Previous
        } else if pressed(1 << 7) {
            Self::Next
        } else if pressed(1 << 8) {
            Self::PageUp
        } else if pressed(1 << 9) {
            Self::PageDown
        } else if pressed((1 << 13) | (1 << 17)) {
            Self::Up
        } else if pressed((1 << 15) | (1 << 19)) {
            Self::Down
        } else if pressed((1 << 12) | (1 << 16)) {
            Self::Left
        } else if pressed((1 << 14) | (1 << 18)) {
            Self::Right
        } else {
            Self::Idle
        }
    }
    pub fn key(name: &str) -> Self {
        match name {
            "ArrowUp" | "Up" => Self::Up,
            "ArrowDown" | "Down" => Self::Down,
            "ArrowLeft" | "Left" => Self::Left,
            "ArrowRight" | "Right" => Self::Right,
            "Enter" | " " => Self::Accept,
            "Escape" => Self::Back,
            "PageUp" => Self::PageUp,
            "PageDown" => Self::PageDown,
            "Tab" => Self::Next,
            "Shift+Tab" => Self::Previous,
            "F2" | "y" | "Y" => Self::Edit,
            "Delete" | "x" | "X" => Self::Delete,
            "+" | "Ctrl+Enter" => Self::Save,
            _ => Self::Idle,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct KeyboardRequest {
    pub title: String,
    pub hint: String,
    pub initial: String,
    pub limit: usize,
    pub numeric: bool,
    /// The number pad also offers a minus and a decimal point.
    pub signed: bool,
    pub sensitive: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Import,
    Export,
    WireGuard,
    Tailscale,
    NetBird,
}
#[derive(Debug, PartialEq, Eq)]
pub struct FileRequest {
    pub kind: FileKind,
    pub title: String,
    pub extensions: &'static [&'static str],
    pub suggested: &'static str,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ButtonRequest {
    pub title: String,
    pub prompt: String,
    pub current: Option<Vec<i32>>,
    pub can_clear: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Signal {
    Stay,
    /// Dismiss the menu without saving a draft.
    Close,
    Keyboard(KeyboardRequest),
    File(FileRequest),
    /// Open a bounded redacted read-only view of the configured WireGuard file.
    Preview(PathBuf),
    Buttons(ButtonRequest),
    /// Open an auxiliary action such as a mapping editor or update dialog.
    Effect(Effect),
    /// Dismiss and dispatch the deferred platform effects. A save inside
    /// profile management instead returns Stay so the list stays usable.
    Saved(Vec<Effect>),
}

enum Pending {
    Text(Field),
    Rename(String),
    Buttons(Field),
    File(FileKind),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileStart {
    Pick,
    Manage,
    New,
    Edit,
}

enum Source {
    Global {
        draft: Box<Settings>,
        page: Page,
        effects: Vec<Effect>,
    },
    Host {
        host: String,
        fallback: Option<String>,
        start: ProfileStart,
        manage: bool,
        editor: Option<Box<ProfileEditor>>,
    },
}

pub struct Menu {
    read_only_profiles: bool,
    show_developer_options: bool,
    original_fps: (bool, Option<u8>),
    source: Source,
    buttons: [&'static str; 4],
    caps: Capabilities,
    catalog: Catalog,
    mesh: MeshStatus,
    panel: Panel,
    pointer_options_open: bool,
    modal: Option<Panel>,
    pending: Option<Pending>,
    message: String,
    closed: bool,
}

struct Live<'a> {
    settings: &'a mut Settings,
    store: &'a mut ProfileStore,
    home: &'a Path,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "Invalid menu action")
}

impl Menu {
    /// An unsaved device palette is visible only while its settings menu is open.
    pub fn draft_theme(&self) -> Option<artemis_settings::Theme> {
        match &self.source {
            Source::Global { draft, .. } if !self.closed => Some(draft.global.theme),
            _ => None,
        }
    }

    pub fn settings(
        settings: &Settings,
        caps: Capabilities,
        system_locale: &str,
    ) -> io::Result<Self> {
        let source = Source::Global {
            draft: Box::new(settings.clone()),
            page: Page::Video,
            effects: Vec::new(),
        };
        let mut menu = Self::new(settings, caps, system_locale, source)?;
        menu.form(None);
        Ok(menu)
    }
    pub fn profiles(
        settings: &Settings,
        store: &ProfileStore,
        host_key: &str,
        caps: Capabilities,
        system_locale: &str,
    ) -> io::Result<Self> {
        Self::profiles_at(
            settings,
            store,
            host_key,
            caps,
            system_locale,
            ProfileStart::Pick,
        )
    }

    pub fn profiles_at(
        settings: &Settings,
        store: &ProfileStore,
        host_key: &str,
        caps: Capabilities,
        system_locale: &str,
        start: ProfileStart,
    ) -> io::Result<Self> {
        if host_key.is_empty() {
            return Err(invalid());
        }
        let selected = store.selected_for_host(host_key).map(|p| p.id.as_str());
        let editor = match start {
            ProfileStart::Edit => Some(
                ProfileEditor::edit(settings, store, selected.ok_or_else(invalid)?, caps)
                    .map_err(|_| invalid())?,
            ),
            ProfileStart::New => Some(ProfileEditor::create(settings, caps)),
            _ => None,
        };
        let source = Source::Host {
            host: host_key.into(),
            fallback: None,
            start,
            manage: start == ProfileStart::Manage,
            editor: editor.map(Box::new),
        };
        let mut menu = Self::new(settings, caps, system_locale, source)?;
        if matches!(start, ProfileStart::New | ProfileStart::Edit) {
            menu.form(None);
        } else {
            menu.browser(store, selected);
        }
        Ok(menu)
    }
    /// When an authenticated MAC selects a different binding, the saved
    /// address remains the fallback. Explicit Global must clear both.
    pub fn set_profile_fallback(&mut self, saved: &str) {
        if let Source::Host { host, fallback, .. } = &mut self.source {
            *fallback = (!saved.is_empty() && host != saved).then(|| saved.to_owned());
        }
    }

    fn new(
        settings: &Settings,
        caps: Capabilities,
        system_locale: &str,
        source: Source,
    ) -> io::Result<Self> {
        let [a, b] = if settings.stream.swap_ui_ab {
            ["B", "A"]
        } else {
            ["A", "B"]
        };
        let [x, y] = if settings.stream.swap_ui_xy {
            ["Y", "X"]
        } else {
            ["X", "Y"]
        };
        Ok(Self {
            read_only_profiles: false,
            show_developer_options: settings.global.show_developer_options,
            original_fps: (settings.show_fps, settings.fps_position),
            source,
            buttons: [a, b, x, y],
            caps,
            catalog: Catalog::new(&settings.global.app_locale, system_locale)?,
            panel: Panel::default(),
            pointer_options_open: false,
            modal: None,
            pending: None,
            mesh: MeshStatus::default(),
            message: String::new(),
            closed: false,
        })
    }
    fn active(&self) -> &Panel {
        self.modal.as_ref().unwrap_or(&self.panel)
    }
    pub fn focused_field(&self) -> Option<Field> {
        match self.panel.selected() {
            Some(Op::Field(f)) => Some(*f),
            _ => None,
        }
    }
    pub fn pending_file(&self) -> Option<FileKind> {
        match self.pending {
            Some(Pending::File(kind)) => Some(kind),
            _ => None,
        }
    }
    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }
    /// Native resolution follows the dock while settings are open.
    pub fn set_screen(&mut self, screen: (i32, i32)) -> bool {
        if self.caps.screen == screen {
            return false;
        }
        self.caps.screen = screen;
        if let Source::Host {
            editor: Some(editor),
            ..
        } = &mut self.source
        {
            editor.set_screen(screen);
        }
        if self
            .panel
            .rows
            .iter()
            .any(|row| matches!(row.op, Op::Field(Field::RecommendedBitrate)))
        {
            self.form(self.focused_field());
            return true;
        }
        false
    }
    pub fn set_external_nx(&mut self, ready: bool) -> bool {
        if self.caps.external_nx == ready {
            return false;
        }
        // The list of available scenarios changes when a mesh provider comes or goes.
        if self.focused_field() == Some(Field::PerformanceProfile) {
            self.modal = None;
        }
        self.caps.external_nx = ready;
        if let Source::Host {
            editor: Some(editor),
            ..
        } = &mut self.source
        {
            editor.set_external_nx(ready);
        }
        if self.panel.rows.iter().any(|row| {
            matches!(
                row.op,
                Op::Field(Field::AdaptiveSocketBuffer | Field::PerformanceProfile)
            )
        }) {
            self.form(self.focused_field());
            return true;
        }
        false
    }

    /// Inline VPN actions commit settings before opening their own dialogs.
    pub fn resume_mesh(&mut self, status: MeshStatus) -> bool {
        if !matches!(
            self.source,
            Source::Global {
                page: Page::Mesh,
                ..
            }
        ) {
            return false;
        }
        self.closed = false;
        self.set_mesh_status(status);
        true
    }
    pub fn set_mesh_status(&mut self, status: MeshStatus) {
        self.mesh = status;
        if matches!(
            self.source,
            Source::Global {
                page: Page::Mesh,
                ..
            }
        ) {
            self.form(self.focused_field());
        }
    }
    /// Effect::EditLayout uses the absolute index, including the two built-ins.
    pub fn layout_mut(&mut self, index: usize) -> Option<&mut MappingLayout> {
        let Source::Global { draft, .. } = &mut self.source else {
            return None;
        };
        draft.mapping_layouts.get_mut(index.checked_sub(2)?)
    }
    pub fn layout(&self, index: usize) -> Option<&MappingLayout> {
        let Source::Global { draft, .. } = &self.source else {
            return None;
        };
        draft.mapping_layouts.get(index.checked_sub(2)?)
    }
    /// Keep the current layout's identity when removing an earlier user layout.
    pub fn remove_layout(&mut self, index: usize) -> io::Result<()> {
        if self.layout(index).is_none() {
            return Err(invalid());
        }
        let Source::Global { draft, .. } = &mut self.source else {
            return Err(invalid());
        };
        draft.mapping_layouts.remove(index - 2);
        let current = &mut draft.global.current_mapping_layout;
        if *current == index as i32 {
            *current = 0;
        } else if *current > index as i32 {
            *current -= 1;
        }
        self.refresh_layouts();
        Ok(())
    }
    pub fn refresh_layouts(&mut self) {
        if matches!(
            self.source,
            Source::Global {
                page: Page::Controls,
                ..
            }
        ) {
            self.form(Some(Field::MappingLayout))
        }
    }

    pub fn input(
        &mut self,
        cmd: Command,
        settings: &mut Settings,
        store: &mut ProfileStore,
        home: &Path,
    ) -> io::Result<Signal> {
        if self.closed {
            return Ok(Signal::Close);
        }
        if matches!(cmd, Command::Idle) {
            return Ok(Signal::Stay);
        }
        let mut live = Live {
            settings,
            store,
            home,
        };
        self.message.clear();
        let signal = if self.pending.is_some() {
            self.reply(cmd, &mut live)?
        } else if self.discard_prompt() && matches!(cmd, Command::Confirm | Command::Save) {
            // "Save changes?" takes yes to mean save.
            self.modal = None;
            self.save(&mut live)?
        } else if self.discard_prompt() && matches!(cmd, Command::Delete) {
            self.modal = None;
            Signal::Close
        } else if matches!(cmd, Command::Confirm) {
            if !self.confirming() {
                return Ok(Signal::Stay);
            }
            let dialog = self.modal.take().ok_or_else(invalid)?;
            self.activate(dialog.rows[1].op.clone(), &mut live)?
        } else if matches!(cmd, Command::Back) {
            if self.modal.take().is_some() {
                Signal::Stay
            } else {
                self.back(&live)
            }
        } else if matches!(
            cmd,
            Command::Up | Command::Down | Command::PageUp | Command::PageDown
        ) {
            let panel = self.modal.as_mut().unwrap_or(&mut self.panel);
            panel.advance(
                matches!(cmd, Command::Down | Command::PageDown),
                if matches!(cmd, Command::PageUp | Command::PageDown) {
                    10
                } else {
                    1
                },
            );
            Signal::Stay
        } else if let Some(panel) = self.modal.as_ref() {
            let op = panel.selected().cloned().ok_or_else(invalid)?;
            if matches!(cmd, Command::Accept) {
                self.modal = None;
                self.activate(op, &mut live)?
            } else if matches!(cmd, Command::Edit)
                && matches!(op, Op::Select(Field::MappingLayout, _))
            {
                self.edit_layout(op)?
            } else {
                Signal::Stay
            }
        } else if matches!(
            self.source,
            Source::Global { .. }
                | Source::Host {
                    editor: Some(_),
                    ..
                }
        ) {
            self.form_command(cmd, &mut live)?
        } else {
            self.browser_command(cmd, &mut live)?
        };
        self.closed = matches!(signal, Signal::Close | Signal::Saved(_));
        Ok(signal)
    }
    fn discard_prompt(&self) -> bool {
        matches!(
            self.modal
                .as_ref()
                .and_then(|p| p.rows.last())
                .map(|i| &i.op),
            Some(Op::Discard)
        )
    }

    fn back(&mut self, live: &Live<'_>) -> Signal {
        if let Source::Global { draft, effects, .. } = &self.source {
            // Compare only the values committed by save(). Link status can
            // change independently while this menu is open.
            let mut global = live.settings.global.clone();
            global.wireguard_enabled = draft.global.wireguard_enabled;
            let pending_connection = effects.iter().any(|effect| match effect {
                Effect::Connect(id) => self.mesh.active_provider != Some(*id),
                Effect::Disconnect => self.mesh.active_provider.is_some(),
                _ => false,
            });
            if pending_connection
                || draft.global != global
                || draft.stream != live.settings.stream
                || (draft.show_fps, draft.fps_position) != self.original_fps
                || draft.zoom_pan != live.settings.zoom_pan
                || draft.mapping_layouts != live.settings.mapping_layouts
            {
                self.modal = Some(Panel::new(
                    self.catalog.frontend("Save changes?"),
                    vec![
                        Item::new(Op::Cancel, self.catalog.frontend("Keep editing")),
                        Item::new(Op::Discard, self.catalog.frontend("Don't save")),
                    ],
                ));
                return Signal::Stay;
            }
        }
        let store = &*live.store;
        if let Source::Host {
            editor,
            manage,
            start,
            ..
        } = &mut self.source
        {
            if matches!(start, ProfileStart::New | ProfileStart::Edit) {
                return Signal::Close;
            }
            if let Some(ed) = editor.take() {
                self.browser(store, Some(&ed.draft().id));
                return Signal::Stay;
            }
            if *manage && *start == ProfileStart::Pick {
                *manage = false;
                self.browser(store, None);
                return Signal::Stay;
            }
        }
        Signal::Close
    }
}
