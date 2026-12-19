//! Console adapter for settings and per-host profile menus. All applet calls
//! are synchronous on the application's input thread. The caller owns services.
use crate::{control::Result, hosts::Library};
use artemis_remote::config::{parse_auth_key, WireGuardConfig};
use artemis_ui::{
    presentation::{ButtonRequest, Command, FileKind, FileRequest, KeyboardRequest, Menu, Signal},
    Capabilities, Effect,
};
use std::{
    fmt::Write,
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use zeroize::{Zeroize, Zeroizing};

const WIDTH: usize = 76;
const HEIGHT: usize = 21;
const MAX_PATH_BYTES: usize = 767;
const MAX_ENTRIES: usize = 2048;

#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Stay,
    Close,
    /// Exit the application's event loop immediately.
    Exit,
    Effect(Effect),
    /// Saved and closed. The caller dispatches platform effects once.
    Saved(Vec<Effect>),
}

pub enum Reply<T> {
    Submitted(T),
    Cancelled,
    Exit,
}

/// Implementations must never echo a sensitive keyboard request or response.
pub trait Applets {
    fn keyboard(&mut self, request: &KeyboardRequest) -> Result<Reply<String>>;
    fn capture(&mut self) -> Result<Reply<u64>>;
}

struct Native;
#[cfg(not(target_os = "horizon"))]
impl Applets for Native {
    fn keyboard(&mut self, _: &KeyboardRequest) -> Result<Reply<String>> {
        Err("Software keyboard unavailable".into())
    }
    fn capture(&mut self) -> Result<Reply<u64>> {
        Err("Pad capture unavailable".into())
    }
}

#[cfg(any(test, target_os = "horizon"))]
fn bounded_text(value: &str, limit: usize) -> String {
    let mut units = 0;
    value
        .chars()
        .filter(|c| !c.is_control())
        .take_while(|c| {
            units += c.len_utf16();
            units <= limit
        })
        .collect()
}

#[cfg(target_os = "horizon")]
mod native {
    use super::*;
    use std::ffi::{c_char, CStr, CString};
    extern "C" {
        fn artemis_preferences_keyboard(
            title: *const c_char,
            guide: *const c_char,
            initial: *const c_char,
            limit: u32,
            flags: u32,
            out: *mut c_char,
            capacity: usize,
        ) -> i32;
        fn artemis_preferences_capture() -> u64;
        fn artemis_preferences_language() -> u64;
    }
    pub(super) fn locale() -> String {
        // SAFETY: set service use is scoped to the synchronous call.
        let language = unsafe { artemis_preferences_language() }.to_le_bytes();
        language
            .into_iter()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == b'-')
            .map(char::from)
            .collect()
    }
    impl Applets for Native {
        fn keyboard(&mut self, r: &KeyboardRequest) -> Result<Reply<String>> {
            if !(1..=120).contains(&r.limit) {
                return Err("Invalid keyboard limit".into());
            }
            let title = CString::new(bounded_text(&r.title, 64))?;
            let guide = CString::new(bounded_text(&r.hint, 256))?;
            let initial = CString::new(if r.sensitive {
                String::new()
            } else {
                bounded_text(&r.initial, r.limit)
            })?;
            let flags = u32::from(r.numeric) | (u32::from(r.sensitive) << 1);
            let mut output = Zeroizing::new([0u8; 4096]);
            // SAFETY: UTF-8 strings are NUL terminated and borrowed only for
            // this call. The output buffer covers libnx's full UTF-16 response.
            let status = unsafe {
                artemis_preferences_keyboard(
                    title.as_ptr(),
                    guide.as_ptr(),
                    initial.as_ptr(),
                    r.limit as u32,
                    flags,
                    output.as_mut_ptr().cast(),
                    output.len(),
                )
            };
            match status {
                -2 => Ok(Reply::Exit),
                0 => Ok(Reply::Cancelled),
                1 => {
                    let text = CStr::from_bytes_until_nul(&output[..])?.to_str()?;
                    Ok(Reply::Submitted(text.into()))
                }
                _ => Err("Software keyboard failed".into()),
            }
        }
        fn capture(&mut self) -> Result<Reply<u64>> {
            // SAFETY: called by the console input loop with the pad initialized.
            match unsafe { artemis_preferences_capture() } {
                u64::MAX => Ok(Reply::Exit),
                mask => Ok(Reply::Submitted(mask)),
            }
        }
    }
}
#[cfg(not(target_os = "horizon"))]
mod native {
    pub(super) fn locale() -> String {
        "en-US".into()
    }
}

fn keyboard(applets: &mut impl Applets, r: &KeyboardRequest) -> Result<Reply<String>> {
    let mut response = applets.keyboard(r)?;
    if let Reply::Submitted(text) = &mut response {
        if text.is_empty() {
            return Ok(Reply::Cancelled);
        }
        if text.len() > 4 * r.limit
            || text.chars().count() > r.limit
            || text.chars().any(char::is_control)
            || (r.numeric && !text.bytes().all(|b| b.is_ascii_digit()))
        {
            text.zeroize();
            return Err("Invalid keyboard entry".into());
        }
    }
    Ok(response)
}

fn label(value: &str, width: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(width)
        .map(|c| if c.is_ascii() { c } else { '?' })
        .collect()
}

// Pinned Borealis 8c1f1093 ControllerButton enum and Switch full-pad mapping.
// Slot 8 is the dedicated Guide/system override, not a physical button.
const KEYS: [(u64, &str); 17] = [
    (1 << 8, "ZL"),
    (1 << 6, "L"),
    (1 << 4, "LS"),
    (1 << 13, "Up"),
    (1 << 14, "Right"),
    (1 << 15, "Down"),
    (1 << 12, "Left"),
    (1 << 11, "Minus"),
    (0, "Guide"),
    (1 << 10, "Plus"),
    (1 << 5, "RS"),
    (8, "Y"),
    (2, "B"),
    (1, "A"),
    (4, "X"),
    (1 << 7, "R"),
    (1 << 9, "ZR"),
];
fn captured(mask: u64) -> Vec<i32> {
    KEYS.iter()
        .enumerate()
        .filter(|(_, key)| mask & key.0 != 0)
        .map(|(i, _)| i as i32)
        .collect()
}
fn names(keys: &[i32]) -> String {
    if keys.is_empty() {
        return "Off".into();
    }
    keys.iter()
        .take(KEYS.len())
        .map(|&i| KEYS.get(i as usize).map_or("?", |k| k.1))
        .collect::<Vec<_>>()
        .join(" + ")
}

fn physical_command(mut keys: u64, library: &Library) -> Command {
    let p = &library.settings.stream;
    for (low, swap) in [(1u64, p.swap_ui_ab), (4, p.swap_ui_xy)] {
        if swap && (keys & low != 0) != (keys & (low << 1) != 0) {
            keys ^= low | (low << 1)
        }
    }
    Command::pad(keys)
}

struct Chord {
    request: ButtonRequest,
    next: Option<Vec<i32>>,
}
impl Chord {
    fn draw(&self) -> String {
        let current = self.request.current.as_deref().unwrap_or(&[7, 9]);
        let mut s = format!(
            "{}\n\n{}\n\nCurrent  {}\n",
            label(&self.request.title, WIDTH),
            label(&self.request.prompt, WIDTH),
            names(current)
        );
        if let Some(next) = &self.next {
            let _ = write!(s, "New      {}\n\nA  Confirm    Y  Retry", names(next));
        } else {
            s.push_str("\nA  Record for 4 seconds")
        }
        if self.request.can_clear {
            s.push_str("    X  Clear")
        }
        s.push_str("    B  Cancel");
        s
    }
    fn respond(
        &mut self,
        cmd: Command,
        applets: &mut impl Applets,
    ) -> Result<Option<Reply<Command>>> {
        match cmd {
            Command::Back => return Ok(Some(Reply::Cancelled)),
            Command::Accept if self.next.is_some() => {
                return Ok(self
                    .next
                    .take()
                    .map(|v| Reply::Submitted(Command::Buttons(v))))
            }
            Command::Delete if self.request.can_clear => self.next = Some(Vec::new()),
            Command::Accept | Command::Edit => match applets.capture()? {
                Reply::Exit | Reply::Submitted(u64::MAX) => return Ok(Some(Reply::Exit)),
                Reply::Cancelled => return Ok(Some(Reply::Cancelled)),
                Reply::Submitted(mask) => {
                    let keys = captured(mask);
                    self.next = (!keys.is_empty()).then_some(keys);
                }
            },
            _ => {}
        }
        Ok(None)
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && !name.ends_with([' ', '.'])
        && !name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|'])
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}
fn check_path(path: &Path) -> Result<()> {
    if !path
        .to_str()
        .is_some_and(|v| v.len() <= MAX_PATH_BYTES && !v.chars().any(char::is_control))
    {
        return Err("Invalid or overlong file path".into());
    }
    Ok(())
}

// Keep global settings and sidecar documents out of the profile picker.
fn settings_document(lower: &str) -> bool {
    matches!(
        lower,
        "settings.json"
            | "artemis_stream.json"
            | "artemis_input.json"
            | "artemis_advanced_stream.json"
            | "artemis_motion.json"
            | "artemis_video_scale.json"
            | "artemis_zoom_pan.json"
    )
}

fn export_path(dir: &Path, name: &str) -> Result<PathBuf> {
    if !valid_name(name) || name.chars().count() > 64 {
        return Err("Invalid profile filename".into());
    }
    let mut filename = name.to_owned();
    if !name.to_ascii_lowercase().ends_with(".json") {
        filename.push_str(".json")
    }
    if settings_document(&filename.to_ascii_lowercase()) {
        return Err("Choose a filename outside the settings documents".into());
    }
    let path = dir.join(filename);
    check_path(&path)?;
    match fs::symlink_metadata(&path) {
        Ok(meta) if !meta.is_file() => return Err("Export target is not a regular file".into()),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    Ok(path)
}

fn check_file(kind: FileKind, path: &Path) -> Result<()> {
    check_path(path)?;
    let meta = fs::symlink_metadata(path)?;
    let limit = match kind {
        FileKind::Import => artemis_settings::MAX_SETTINGS_BYTES as u64,
        FileKind::Tailscale => 4096,
        _ => 65536,
    };
    if !meta.is_file() || meta.len() == 0 || meta.len() > limit {
        return Err("Invalid or oversized file".into());
    }
    if matches!(kind, FileKind::WireGuard | FileKind::Tailscale) {
        let mut data = Zeroizing::new(Vec::new());
        fs::File::open(path)?
            .take(limit + 1)
            .read_to_end(&mut data)?;
        if data.len() as u64 > limit {
            return Err("Oversized configuration file".into());
        }
        let text = std::str::from_utf8(&data).map_err(|_| "Invalid configuration encoding")?;
        if kind == FileKind::WireGuard {
            WireGuardConfig::parse(text)
                .validate()
                .map_err(|_| "Invalid WireGuard configuration")?;
        } else {
            parse_auth_key(text).map_err(|_| "Invalid Tailscale key file")?;
        }
    }
    Ok(())
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Entry {
    Parent,
    Export,
    Folder(String),
    File(String),
}
struct Picker {
    request: FileRequest,
    root: PathBuf,
    dir: PathBuf,
    entries: Vec<Entry>,
    row: usize,
}
impl Picker {
    fn open(request: FileRequest, home: &Path) -> Result<Self> {
        #[cfg(target_os = "horizon")]
        let root = PathBuf::from("sdmc:/");
        #[cfg(not(target_os = "horizon"))]
        let root = home.to_owned();
        let mut picker = Self {
            request,
            root,
            dir: home.into(),
            entries: Vec::new(),
            row: 0,
        };
        picker.list(home.to_owned())?;
        Ok(picker)
    }
    fn list(&mut self, dir: PathBuf) -> Result<()> {
        check_path(&dir)?;
        if !dir.starts_with(&self.root)
            || dir
                .components()
                .any(|part| matches!(part, std::path::Component::ParentDir))
        {
            return Err("Invalid directory".into());
        }
        let mut entries = vec![];
        if dir != self.root {
            entries.push(Entry::Parent)
        }
        let export = self.request.kind == FileKind::Export;
        if export {
            entries.push(Entry::Export)
        }
        for (index, item) in fs::read_dir(&dir)?.enumerate() {
            if index >= MAX_ENTRIES {
                return Err("Folder contains too many entries".into());
            }
            let item = item?;
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            if !valid_name(&name) {
                continue;
            }
            let ty = item.file_type()?;
            if ty.is_dir() {
                entries.push(Entry::Folder(name))
            } else if !export && ty.is_file() {
                let lower = name.to_ascii_lowercase();
                if settings_document(&lower) {
                    continue;
                }
                if self
                    .request
                    .extensions
                    .iter()
                    .any(|ext| lower.ends_with(ext))
                {
                    entries.push(Entry::File(name))
                }
            }
        }
        entries.sort_unstable();
        self.entries = entries;
        self.dir = dir;
        self.row =
            usize::from(self.entries.first() == Some(&Entry::Parent) && self.entries.len() > 1);
        Ok(())
    }

    fn draw(&self) -> String {
        let mut s = format!(
            "{}\n{}\n\n",
            label(&self.request.title, WIDTH),
            label(&self.dir.to_string_lossy(), WIDTH)
        );
        let first = self.row.saturating_sub(7);
        for (i, entry) in self.entries.iter().enumerate().skip(first).take(14) {
            let title = match entry {
                Entry::Parent => "..".into(),
                Entry::Export => "Save here...".into(),
                Entry::Folder(name) => format!("{}/", label(name, WIDTH - 3)),
                Entry::File(name) => label(name, WIDTH - 2),
            };
            let _ = writeln!(s, "{} {title}", if i == self.row { ">" } else { " " });
        }
        if self.entries.is_empty() {
            s.push_str("No matching files\n")
        }
        s.push_str("\nA  Select    B  Cancel    ZL/ZR  Page");
        s
    }

    fn respond(
        &mut self,
        cmd: Command,
        applets: &mut impl Applets,
    ) -> Result<Option<Reply<Command>>> {
        if matches!(cmd, Command::Back) {
            return Ok(Some(Reply::Cancelled));
        }
        let count = self.entries.len();
        if count == 0 {
            return Ok(None);
        }
        match cmd {
            Command::Up => self.row = (self.row + count - 1) % count,
            Command::Down => self.row = (self.row + 1) % count,
            Command::PageUp => self.row = self.row.saturating_sub(12),
            Command::PageDown => self.row = (self.row + 12).min(count - 1),
            Command::Accept => match &self.entries[self.row] {
                Entry::Parent => {
                    let parent = self.dir.parent().ok_or("No parent directory")?;
                    let parent = if parent == self.root {
                        self.root.clone()
                    } else {
                        parent.to_owned()
                    };
                    self.list(parent)?;
                }
                Entry::Folder(name) => self.list(self.dir.join(name))?,
                Entry::File(name) => {
                    let path = self.dir.join(name);
                    check_file(self.request.kind, &path)?;
                    return Ok(Some(Reply::Submitted(Command::File(path))));
                }
                Entry::Export => {
                    let request = KeyboardRequest {
                        title: self.request.title.clone(),
                        hint: "Filename (.json)".into(),
                        initial: self.request.suggested.into(),
                        limit: 64,
                        numeric: false,
                        sensitive: false,
                    };
                    match keyboard(applets, &request)? {
                        Reply::Exit => return Ok(Some(Reply::Exit)),
                        Reply::Cancelled => {}
                        Reply::Submitted(name) => {
                            return Ok(Some(Reply::Submitted(Command::File(export_path(
                                &self.dir, &name,
                            )?))))
                        }
                    }
                }
            },
            _ => {}
        }
        Ok(None)
    }
}

enum Dialog {
    Files(Picker),
    Buttons(Chord),
}
pub struct Preferences {
    menu: Menu,
    dialog: Option<Dialog>,
}

impl Preferences {
    pub fn settings(library: &Library) -> Result<Self> {
        Self::settings_with(library, Capabilities::default(), &native::locale())
    }
    pub fn settings_with(library: &Library, caps: Capabilities, locale: &str) -> Result<Self> {
        Ok(Self {
            menu: Menu::settings(&library.settings, caps, locale)?,
            dialog: None,
        })
    }
    pub fn profiles(library: &Library, host_index: usize) -> Result<Self> {
        let host = library.hosts.list().get(host_index).ok_or("Unknown host")?;
        Ok(Self {
            menu: Menu::profiles(
                &library.settings,
                &library.profiles,
                host.profile_key(""),
                Capabilities::default(),
                &native::locale(),
            )?,
            dialog: None,
        })
    }
    /// For live status snapshots and auxiliary layout-editing effects.
    pub fn menu_mut(&mut self) -> &mut Menu {
        &mut self.menu
    }

    pub fn render(&self) -> String {
        let text = match &self.dialog {
            Some(Dialog::Files(picker)) => picker.draw(),
            Some(Dialog::Buttons(chord)) => chord.draw(),
            None => self.menu.render_ascii(WIDTH, HEIGHT),
        };
        format!("\x1b[2J\x1b[HArtemis Switch\n\n{text}\n")
    }

    /// Supply raw libnx button downs before handling global exit shortcuts.
    pub fn input(&mut self, keys: u64, library: &mut Library, home: &Path) -> Result<Outcome> {
        self.input_with(keys, library, home, &mut Native)
    }
    pub fn input_with(
        &mut self,
        keys: u64,
        library: &mut Library,
        home: &Path,
        applets: &mut impl Applets,
    ) -> Result<Outcome> {
        if keys == u64::MAX {
            return Ok(Outcome::Exit);
        }
        let result = self.dispatch(physical_command(keys, library), library, home, applets);
        if result.is_err() {
            self.dialog = None;
            if self.menu.waiting() {
                // Never strand the menu in a cancelled file or keyboard request.
                let _ = self.menu.input(
                    Command::Back,
                    &mut library.settings,
                    &mut library.profiles,
                    home,
                );
            }
        }
        result
    }

    fn dispatch(
        &mut self,
        mut cmd: Command,
        library: &mut Library,
        home: &Path,
        applets: &mut impl Applets,
    ) -> Result<Outcome> {
        if let Some(dialog) = &mut self.dialog {
            let reply = match dialog {
                Dialog::Files(picker) => picker.respond(cmd, applets)?,
                Dialog::Buttons(chord) => chord.respond(cmd, applets)?,
            };
            cmd = match reply {
                None => return Ok(Outcome::Stay),
                Some(Reply::Exit) => return Ok(Outcome::Exit),
                Some(Reply::Cancelled) => Command::Back,
                Some(Reply::Submitted(reply)) => reply,
            };
            self.dialog = None;
        }
        loop {
            let signal =
                self.menu
                    .input(cmd, &mut library.settings, &mut library.profiles, home)?;
            match signal {
                Signal::Stay => return Ok(Outcome::Stay),
                Signal::Close => return Ok(Outcome::Close),
                Signal::Effect(effect) => return Ok(Outcome::Effect(effect)),
                Signal::Saved(effects) => return Ok(Outcome::Saved(effects)),
                Signal::Keyboard(req) => {
                    cmd = match keyboard(applets, &req)? {
                        Reply::Cancelled => Command::Back,
                        Reply::Exit => return Ok(Outcome::Exit),
                        Reply::Submitted(text) => Command::Text(text),
                    };
                }
                Signal::Buttons(request) => {
                    self.dialog = Some(Dialog::Buttons(Chord {
                        request,
                        next: None,
                    }));
                    return Ok(Outcome::Stay);
                }
                Signal::File(request) => {
                    self.dialog = Some(Dialog::Files(Picker::open(request, home)?));
                    return Ok(Outcome::Stay);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_library::Host;
    use artemis_settings::{ProfileStore, Settings};
    use artemis_ui::Field;

    const A: u64 = 1;
    const B: u64 = 2;
    const X: u64 = 4;
    const Y: u64 = 8;
    const R: u64 = 1 << 7;
    const PLUS: u64 = 1 << 10;
    const UP: u64 = 1 << 13;
    const DOWN: u64 = 1 << 15;

    #[derive(Default)]
    struct Fake {
        keyboard: Option<Reply<String>>,
        capture: Option<Reply<u64>>,
    }
    impl Applets for Fake {
        fn keyboard(&mut self, request: &KeyboardRequest) -> Result<Reply<String>> {
            assert!(!request.sensitive || request.initial.is_empty());
            self.keyboard.take().ok_or("Keyboard unavailable".into())
        }
        fn capture(&mut self) -> Result<Reply<u64>> {
            self.capture.take().ok_or("Pad unavailable".into())
        }
    }
    struct Test {
        home: PathBuf,
        lib: Library,
        platform: Fake,
    }
    impl Test {
        fn new(tag: &str) -> Self {
            let home = std::env::temp_dir().join(format!("prefs-{tag}-{}", std::process::id()));
            fs::create_dir(&home).unwrap();
            let mut lib = Library::open(&home).unwrap();
            lib.remember(Host {
                hostname: "Work".into(),
                address: "pc.local".into(),
                ..Default::default()
            })
            .unwrap();
            Self {
                home,
                lib,
                platform: Fake::default(),
            }
        }
        fn send(&mut self, p: &mut Preferences, keys: u64) -> Result<Outcome> {
            p.input_with(keys, &mut self.lib, &self.home, &mut self.platform)
        }
        fn stay(&mut self, p: &mut Preferences, buttons: &[u64]) {
            for &key in buttons {
                assert_eq!(self.send(p, key).unwrap(), Outcome::Stay)
            }
        }
        fn focus(&mut self, p: &mut Preferences, f: Field) {
            for _ in 0..70 {
                if p.menu.focused_field() == Some(f) {
                    return;
                }
                self.stay(p, &[DOWN]);
            }
            panic!("missing {f:?}");
        }
    }
    impl Drop for Test {
        fn drop(&mut self) {
            for f in fs::read_dir(&self.home).unwrap().flatten() {
                if f.file_type().unwrap().is_file() {
                    fs::remove_file(f.path()).unwrap()
                }
            }
            fs::remove_dir(&self.home).unwrap()
        }
    }

    #[test]
    fn pad_capture_uses_borealis_ordinals_and_requires_confirmation() {
        let mut t = Test::new("keys");
        let mut p = Preferences::settings(&t.lib).unwrap();
        t.stay(&mut p, &[R]);
        t.focus(&mut p, Field::OverlayButtons);
        t.stay(&mut p, &[A]);
        t.platform.capture = Some(Reply::Submitted(PLUS | (1 << 11) | A | Y | (1 << 19)));
        t.stay(&mut p, &[A]);
        assert!(p.render().contains("Minus + Plus + Y + A"));
        assert!(t.lib.settings.global.overlay_buttons.is_none());
        t.stay(&mut p, &[A]);
        assert_eq!(t.send(&mut p, PLUS).unwrap(), Outcome::Saved(vec![]));
        assert_eq!(
            Settings::load(&t.home).unwrap().global.overlay_buttons,
            Some(vec![7, 9, 11, 13])
        );
        assert_eq!(
            captured(0xffff),
            [0, 1, 2, 3, 4, 5, 6, 7, 9, 10, 11, 12, 13, 14, 15, 16]
        );
        let mut p = Preferences::settings(&t.lib).unwrap();
        t.stay(&mut p, &[R]);
        t.focus(&mut p, Field::GuideButtons);
        t.stay(&mut p, &[A, X, B, A]);
        t.platform.capture = Some(Reply::Exit);
        assert_eq!(t.send(&mut p, A).unwrap(), Outcome::Exit);
        assert_eq!(t.send(&mut p, u64::MAX).unwrap(), Outcome::Exit);
    }

    #[test]
    fn malformed_replies_recover_and_keyboard_exit_drops_draft() {
        let mut t = Test::new("ime");
        let mut p = Preferences::settings(&t.lib).unwrap();
        t.focus(&mut p, Field::CustomResolution);
        t.stay(&mut p, &[A, DOWN]);
        for invalid in ["12345", "12x", "12\0", "1\n"] {
            t.platform.keyboard = Some(Reply::Submitted(invalid.into()));
            assert!(t.send(&mut p, A).is_err());
            assert!(!p.menu.waiting());
        }
        t.platform.keyboard = Some(Reply::Cancelled);
        t.stay(&mut p, &[A]);
        t.platform.keyboard = Some(Reply::Exit);
        assert_eq!(t.send(&mut p, A).unwrap(), Outcome::Exit);
        assert!(!t.lib.settings.stream.custom_resolution_enabled);
        assert_eq!(bounded_text("a😀b", 2), "a");
        assert_eq!(bounded_text("a😀b", 3), "a😀");
    }

    #[test]
    fn profile_rename_export_and_import_roundtrip() {
        let mut t = Test::new("files");
        let mut p = Preferences::profiles(&t.lib, 0).unwrap();
        t.stay(&mut p, &[DOWN, Y]);
        t.platform.keyboard = Some(Reply::Submitted("Custom".into()));
        t.stay(&mut p, &[A, PLUS]);
        assert_eq!(
            t.lib.profiles.selected_for_host("pc.local").unwrap().name,
            "Custom"
        );
        let mut p = Preferences::profiles(&t.lib, 0).unwrap();
        t.stay(&mut p, &[UP, UP, A, UP, UP, A]);
        assert!(p.render().contains("Save here"));
        t.platform.keyboard = Some(Reply::Submitted("copies".into()));
        t.stay(&mut p, &[A, DOWN, A]);
        assert!(t.home.join("copies.json").is_file());
        assert!(p.render().contains("> copies.json"));
        assert!(!p.render().contains("settings.json"));
        let before = t.lib.profiles.list().len();
        t.stay(&mut p, &[A]);
        assert_eq!(t.lib.profiles.list().len(), before * 2);
        assert_eq!(ProfileStore::load(&t.home).unwrap(), t.lib.profiles);
    }

    #[test]
    fn filenames_and_vpn_inputs_are_bounded() {
        let t = Test::new("paths");
        for bad in [
            "../settings.json",
            "foo\\bar",
            "sdmc:/test",
            ".hidden",
            "bad\n",
            "SETTINGS.JSON",
            "artemis_input",
            "..",
        ] {
            assert!(export_path(&t.home, bad).is_err(), "{bad}");
        }
        assert!(export_path(&t.home, &"x".repeat(65)).is_err());
        assert!(check_path(Path::new(&"x".repeat(768))).is_err());
        let file = t.home.join("sample.conf");
        fs::write(&file, include_str!("../../remote/tests/fixtures/wg0.conf")).unwrap();
        check_file(FileKind::WireGuard, &file).unwrap();
        fs::write(&file, "secret").unwrap();
        assert!(check_file(FileKind::WireGuard, &file).is_err());
        assert!(check_file(FileKind::Tailscale, &file).is_err());
        fs::write(&file, "key=0123456789abcdef").unwrap();
        check_file(FileKind::Tailscale, &file).unwrap();
        fs::write(&file, vec![b'x'; 4097]).unwrap();
        assert!(check_file(FileKind::Tailscale, &file).is_err());
    }

    #[test]
    fn raw_input_respects_swaps_and_propagates_effects() {
        let mut t = Test::new("swap");
        t.lib.settings.stream.swap_ui_ab = true;
        let mut p = Preferences::settings(&t.lib).unwrap();
        t.stay(&mut p, &[R, R]);
        t.focus(&mut p, Field::CheckUpdate);
        assert_eq!(
            t.send(&mut p, B).unwrap(),
            Outcome::Effect(Effect::Action(Field::CheckUpdate))
        );
        assert_eq!(t.send(&mut p, A).unwrap(), Outcome::Close);
    }
}
