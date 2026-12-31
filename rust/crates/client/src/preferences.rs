//! Display and console adapter for settings and per-host profile menus. All applet calls
//! are synchronous on the application's input thread. The caller owns services.
use crate::{control::Result, hosts::Library};
use artemis_display::{Action, Confirmation, Page, Row, LIST_SLOTS};
use artemis_host_ui::ProfileAction;
use artemis_remote::config::{parse_auth_key, WireGuardConfig};
use artemis_ui::presentation::BUTTON_NAMES;
use artemis_ui::{
    presentation::{
        profile_export_allowed, settings_document, ButtonRequest, Command, FileKind, FileRequest,
        KeyboardRequest, Menu, ProfileStart, Signal,
    },
    Capabilities, Effect,
};
use std::{
    fmt::Write,
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use zeroize::{Zeroize, Zeroizing};

mod browser;
mod reader;
use browser::Entry;
use reader::Reader;

#[cfg(any(test, target_os = "horizon"))]
mod runner;
#[cfg(all(feature = "switch-usb-probe", target_os = "horizon"))]
pub(crate) use runner::aria_link;
#[cfg(target_os = "horizon")]
pub(crate) use runner::run;

pub fn locale() -> String {
    native::locale()
}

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
    fn capture_prompt(&mut self, _: &ButtonRequest) -> Result<Reply<u64>> {
        self.capture()
    }
    fn capture_prompt_themed(
        &mut self,
        request: &ButtonRequest,
        _theme: artemis_settings::Theme,
    ) -> Result<Reply<u64>> {
        self.capture_prompt(request)
    }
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
        fn artemis_preferences_capture(millis: u32) -> u64;
        fn artemis_preferences_language() -> u64;
    }
    pub(super) fn capture(millis: u32) -> u64 {
        // SAFETY: synchronous on the applet thread with main.c's shared pad.
        unsafe { artemis_preferences_capture(millis) }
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
            let flags =
                u32::from(r.numeric) | (u32::from(r.sensitive) << 1) | (u32::from(r.signed) << 2);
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
            match capture(4000) {
                u64::MAX => Ok(Reply::Exit),
                mask => Ok(Reply::Submitted(mask)),
            }
        }
    }
}
#[cfg(not(target_os = "horizon"))]
mod native {
    pub(super) fn locale() -> String {
        resolve(|key| std::env::var(key).ok())
    }

    pub(super) fn resolve(mut lookup: impl FnMut(&str) -> Option<String>) -> String {
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .find_map(|key| lookup(key).filter(|tag| !tag.is_empty()))
            .unwrap_or_else(|| "en-US".into())
    }
}

fn keyboard(applets: &mut impl Applets, r: &KeyboardRequest) -> Result<Reply<String>> {
    match keyboard_text(applets, r)? {
        Reply::Submitted(text) if text.is_empty() => Ok(Reply::Cancelled),
        response => Ok(response),
    }
}

fn keyboard_text(applets: &mut impl Applets, r: &KeyboardRequest) -> Result<Reply<String>> {
    let mut response = applets.keyboard(r)?;
    if let Reply::Submitted(text) = &mut response {
        if text.len() > 4 * r.limit
            || text.chars().count() > r.limit
            || text.chars().any(char::is_control)
            || (r.numeric
                && !text
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (r.signed && b"-.".contains(&b))))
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
pub const KEYS: [u64; BUTTON_NAMES.len()] = [
    1 << 8,
    1 << 6,
    1 << 4,
    1 << 13,
    1 << 14,
    1 << 15,
    1 << 12,
    1 << 11,
    0,
    1 << 10,
    1 << 5,
    8,
    2,
    1,
    4,
    1 << 7,
    1 << 9,
];
fn captured(mask: u64) -> Vec<i32> {
    KEYS.iter()
        .enumerate()
        .filter(|(_, key)| mask & **key != 0)
        .map(|(i, _)| i as i32)
        .collect()
}
fn names(keys: &[i32]) -> String {
    if keys.is_empty() {
        return "Off".into();
    }
    keys.iter()
        .take(KEYS.len())
        .map(|&i| BUTTON_NAMES.get(i as usize).copied().unwrap_or("?"))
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
    // Fold the right stick into directional navigation only, never into capture.
    Command::pad(keys | ((keys >> 8) & 0xf000))
}

struct Chord {
    request: ButtonRequest,
    next: Option<Vec<i32>>,
    row: usize,
}
impl Chord {
    fn respond(
        &mut self,
        cmd: Command,
        applets: &mut impl Applets,
        theme: artemis_settings::Theme,
    ) -> Result<Option<Reply<Command>>> {
        let cmd = if matches!(cmd, Command::Accept) {
            let cmd = match (self.next.is_some(), self.row) {
                (true, 0) => Command::Accept,
                (true, 1) | (false, 0) => Command::Edit,
                _ => Command::Delete,
            };
            self.row = 0;
            cmd
        } else {
            cmd
        };
        match cmd {
            Command::Up => self.row = self.row.saturating_sub(1),
            Command::Down => {
                self.focus(self.row + 1);
            }
            Command::Back => return Ok(Some(Reply::Cancelled)),
            Command::Accept if self.next.is_some() => {
                return Ok(self
                    .next
                    .take()
                    .map(|v| Reply::Submitted(Command::Buttons(v))))
            }
            Command::Delete if self.request.can_clear => {
                self.row = 0;
                self.next = Some(Vec::new())
            }
            Command::Accept | Command::Edit => {
                match applets.capture_prompt_themed(&self.request, theme)? {
                    Reply::Exit | Reply::Submitted(u64::MAX) => return Ok(Some(Reply::Exit)),
                    Reply::Cancelled => return Ok(Some(Reply::Cancelled)),
                    Reply::Submitted(mask) => {
                        let keys = captured(mask);
                        self.row = 0;
                        self.next = (!keys.is_empty()).then_some(keys);
                    }
                }
            }
            _ => {}
        }
        Ok(None)
    }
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

fn export_path(dir: &Path, name: &str, suggested: &str) -> Result<PathBuf> {
    let filename = browser::export_name(name, suggested);
    if (!name.is_empty() && !browser::valid_name(name))
        || name.chars().count() > 64
        || !browser::valid_name(&filename)
    {
        return Err("Invalid profile filename".into());
    }
    let path = dir.join(filename);
    check_path(&path)?;
    if !profile_export_allowed(&path) {
        return Err(
            "Choose a file outside legacy clients, shortcuts and settings documents".into(),
        );
    }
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

struct Picker {
    request: FileRequest,
    root: PathBuf,
    dir: PathBuf,
    entries: Vec<Entry>,
    row: usize,
}
fn picker_root(home: &Path) -> PathBuf {
    if cfg!(target_os = "horizon") {
        PathBuf::from("sdmc:/")
    } else {
        home.to_owned()
    }
}
impl Picker {
    fn open(request: FileRequest, home: &Path) -> Result<Self> {
        let root = picker_root(home);
        let dir = if cfg!(target_os = "horizon") {
            browser::switch_start(home)
        } else {
            home.to_owned()
        };
        let mut picker = Self {
            request,
            root,
            dir: PathBuf::new(),
            entries: Vec::new(),
            row: 0,
        };
        picker.list(dir)?;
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
        self.entries = browser::list(
            &dir,
            self.request.kind == FileKind::Export,
            self.request.extensions,
            settings_document,
            MAX_ENTRIES,
        )?;
        self.dir = dir;
        self.row = 0;
        Ok(())
    }

    fn respond(
        &mut self,
        cmd: Command,
        applets: &mut impl Applets,
        menu: &Menu,
    ) -> Result<Option<Reply<Command>>> {
        if matches!(cmd, Command::Back) {
            return Ok(Some(Reply::Cancelled));
        }
        // Even an empty folder has the parent/refresh entry.
        let count = self.entries.len();
        match cmd {
            Command::Up => self.row = (self.row + count - 1) % count,
            Command::Down => self.row = (self.row + 1) % count,
            Command::PageUp => self.row = self.row.saturating_sub(12),
            Command::PageDown => self.row = (self.row + 12).min(count - 1),
            Command::Accept => match &self.entries[self.row] {
                Entry::Parent => self.list(browser::parent(&self.dir, &self.root))?,
                Entry::Folder(name) => self.list(self.dir.join(name))?,
                Entry::File(name) => {
                    let path = self.dir.join(name);
                    check_file(self.request.kind, &path)?;
                    return Ok(Some(Reply::Submitted(Command::File(path))));
                }
                Entry::Export => {
                    let request = KeyboardRequest {
                        signed: false,
                        title: menu.text("artemis/settings/export_filename").into(),
                        hint: String::new(),
                        initial: self.request.suggested.into(),
                        limit: 64,
                        numeric: false,
                        sensitive: false,
                    };
                    match keyboard_text(applets, &request)? {
                        Reply::Exit => return Ok(Some(Reply::Exit)),
                        Reply::Cancelled => {}
                        Reply::Submitted(name) => {
                            return Ok(Some(Reply::Submitted(Command::File(export_path(
                                &self.dir,
                                &name,
                                self.request.suggested,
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

// Clean names from external settings without reducing translated text to ASCII.
fn clean(value: &str) -> String {
    value
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
        .take(256)
        .collect()
}

fn menu_display(menu: &Menu) -> Page {
    let view = menu.view();
    let mut page = Page::rows(
        view.title,
        view.rows.iter().map(|item| Row {
            label: item.title.clone(),
            detail: item.value.clone(),
            help: item.help.clone(),
            disabled: !item.enabled,
            percent: item.percent,
            toggle: item.toggle,
            section: item.section.clone(),
            ..Row::default()
        }),
    );
    page.slider_touch = true;
    page.selected = view.selected;
    page.tabs = view.tabs.into_iter().map(String::from).collect();
    page.tab = view.tab;
    page.footer = view.footer;
    page.save_touch = view.save_shortcut;
    page.choice = view.choice;
    if let Some((message, cancel, accept)) = view.confirm {
        page.confirmation = Some(Confirmation {
            message: message.replacen(" / ", "\n", 1),
            cancel: cancel.into(),
            accept: accept.into(),
        });
        let [a, b, ..] = menu.buttons();
        page.footer = format!("{b} {cancel}    {a} {accept}");
        if let Some(discard) = menu.discard_answer() {
            page.save_touch = true;
            page.footer.push_str(&format!("    - {discard}"));
        }
    }
    page
}

impl Picker {
    fn display(&self, menu: &Menu) -> Page {
        let mut page = Page::rows(
            format!(
                "{} / {}",
                self.request.title,
                clean(&self.dir.to_string_lossy())
            ),
            self.entries.iter().map(|entry| match entry {
                Entry::Parent => "..".into(),
                Entry::Export => format!(
                    "{}  {}",
                    menu.text("artemis/settings/export_here"),
                    self.request.suggested
                ),
                Entry::Folder(name) => format!("{name}/"),
                Entry::File(name) => name.clone(),
            }),
        );
        page.selected = self.row;
        let [a, b, ..] = menu.buttons();
        page.footer = format!(
            "{b} {}    {a} {}    ZL/ZR",
            menu.text("common/cancel"),
            menu.text("common/confirm")
        );
        page
    }
}
impl Chord {
    fn display(&self, menu: &Menu) -> Page {
        let mut record = Row::new(format!("{} (4 s)", self.request.prompt.trim()));
        record.detail = names(self.request.current.as_deref().unwrap_or(&[7, 9]));
        let mut page = Page::rows(&self.request.title, [record]);
        if let Some(next) = &self.next {
            let mut r = Row::new(menu.text("common/confirm"));
            r.detail = names(next);
            page.rows.insert(0, r);
        }
        if self.request.can_clear {
            page.rows.push(Row::new(menu.text("hints/off")));
        }
        let [a, b, x, y] = menu.buttons();
        page.footer = format!(
            "{b} {}    {a} {}    {y} {} (4 s)",
            menu.text("common/cancel"),
            menu.text("common/confirm"),
            menu.text("common/edit")
        );
        if self.request.can_clear {
            page.footer
                .push_str(&format!("    {x} {}", menu.text("hints/off")));
        }
        page.selected = self.row;
        page
    }
    fn focus(&mut self, row: usize) -> bool {
        if row > usize::from(self.next.is_some()) + usize::from(self.request.can_clear) {
            return false;
        }
        self.row = row;
        true
    }
}

fn console_page(page: &Page) -> String {
    let mut text = format!("{}\n", label(&page.title, WIDTH));
    if let Some(tab) = page.tabs.get(page.tab) {
        let _ = writeln!(text, "{}", label(tab, WIDTH));
    }
    if let Some(confirm) = &page.confirmation {
        for line in confirm.message.lines().take(3) {
            let _ = writeln!(text, "{}", label(line, WIDTH));
        }
    } else {
        let start = page.selected.saturating_sub(HEIGHT / 2);
        for (i, row) in page.rows.iter().enumerate().skip(start).take(HEIGHT - 3) {
            let _ = writeln!(
                text,
                "{} {}",
                if page.selected == i { ">" } else { " " },
                label(&format!("{}  {}", row.label, row.detail), WIDTH - 2)
            );
        }
    }
    text.push_str(&label(&page.footer, WIDTH));
    text
}

// Original MappingLayoutEditor order (columns of four). The stored keys and
// values are decimal Borealis ordinals, never libnx bit positions.
const LAYOUT_KEYS: [usize; 16] = [0, 1, 7, 2, 6, 3, 4, 5, 13, 12, 14, 11, 16, 15, 9, 10];
const RENAME: usize = LAYOUT_KEYS.len();
const REMOVE: usize = RENAME + 1;

enum LayoutMode {
    List,
    Binding { source: usize },
    ConfirmRemove,
}

struct LayoutEditor {
    index: usize,
    row: usize,
    mode: LayoutMode,
}

impl LayoutEditor {
    fn display(&self, menu: &Menu) -> Page {
        let Some(layout) = menu.layout(self.index) else {
            return Page::rows("Layout", ["Unavailable"]);
        };
        let title = format!(
            "{} / {}",
            menu.text("mapping_layout_editor/title"),
            clean(&layout.title)
        );
        let cancel = menu.text("common/cancel");
        if let LayoutMode::Binding { source } = self.mode {
            let mut p = Page::rows(
                format!(
                    "{} {}",
                    menu.text("mapping_layout_editor/selection_dialog_title"),
                    BUTTON_NAMES[source]
                ),
                LAYOUT_KEYS.map(|i| {
                    let mut r = Row::new(BUTTON_NAMES[i]);
                    if source == i {
                        r.detail = menu.text("mapping_layout_editor/reset").into();
                    }
                    r
                }),
            );
            p.footer = cancel.into();
            p.selected = self.row;
            return p;
        }
        let mut p = Page::rows(
            title,
            LAYOUT_KEYS.map(|i| {
                let mut r = Row::new(BUTTON_NAMES[i]);
                if let Some(mapped) = layout.mapping.get(&i.to_string()) {
                    r.detail = mapped
                        .parse::<usize>()
                        .ok()
                        .and_then(|n| BUTTON_NAMES.get(n))
                        .copied()
                        .unwrap_or("?")
                        .into();
                }
                r
            }),
        );
        let rename = menu.text("host/rename");
        let remove = menu.text("mapping_layout_editor/remove");
        p.rows.push(Row::new(rename));
        p.rows.push(Row::new(remove));
        p.selected = self.row;
        let [a, b, _, y] = menu.buttons();
        p.footer = format!(
            "{b} {}    {a} {}    R {rename}    {y} {}    − {remove}",
            menu.text("hints/back"),
            menu.text("common/edit"),
            menu.text("mapping_layout_editor/reset")
        );
        if matches!(self.mode, LayoutMode::ConfirmRemove) {
            p.confirmation = Some(Confirmation {
                message: format!(
                    "{}\n{}",
                    menu.text("mapping_layout_editor/remove_dialog_title"),
                    clean(&layout.title)
                ),
                cancel: cancel.into(),
                accept: menu.text("common/remove").into(),
            });
            p.footer = format!("{b} {cancel}    {a} {remove}");
        }
        p
    }

    fn focus(&mut self, row: usize) -> bool {
        let valid = match self.mode {
            LayoutMode::List => row <= REMOVE,
            LayoutMode::Binding { .. } => row < LAYOUT_KEYS.len(),
            LayoutMode::ConfirmRemove => false,
        };
        if valid {
            self.row = row;
        }
        valid
    }

    fn bind(&mut self, menu: &mut Menu, source: usize, target: usize) -> Result<()> {
        let layout = menu.layout_mut(self.index).ok_or("Layout unavailable")?;
        let key = source.to_string();
        if source == target {
            layout.mapping.remove(&key);
        } else {
            layout.mapping.insert(key, target.to_string());
        }
        self.row = LAYOUT_KEYS
            .iter()
            .position(|&i| i == source)
            .ok_or("Invalid source button")?;
        self.mode = LayoutMode::List;
        Ok(())
    }

    fn respond(
        &mut self,
        menu: &mut Menu,
        cmd: Command,
        applets: &mut impl Applets,
    ) -> Result<Outcome> {
        match self.mode {
            LayoutMode::Binding { source } => match cmd {
                Command::Back => {
                    self.mode = LayoutMode::List;
                    self.row = LAYOUT_KEYS
                        .iter()
                        .position(|&i| i == source)
                        .ok_or("Invalid source button")?;
                }
                Command::Accept => self.bind(menu, source, LAYOUT_KEYS[self.row])?,
                _ => {}
            },
            LayoutMode::ConfirmRemove => match cmd {
                Command::Back => self.mode = LayoutMode::List,
                Command::Accept | Command::Confirm => {
                    menu.remove_layout(self.index)?;
                    return Ok(Outcome::Close);
                }
                _ => {}
            },
            LayoutMode::List => match cmd {
                Command::Back => return Ok(Outcome::Close),
                Command::Up => self.row = (self.row + REMOVE) % (REMOVE + 1),
                Command::Down => self.row = (self.row + 1) % (REMOVE + 1),
                Command::Left | Command::Right if self.row < RENAME => {
                    let offset = if matches!(cmd, Command::Right) { 4 } else { 12 };
                    self.row = (self.row + offset) % 16;
                }
                Command::PageUp => self.row = 0,
                Command::PageDown => self.row = REMOVE,
                Command::Edit if self.row < RENAME => {
                    let key = LAYOUT_KEYS[self.row];
                    self.bind(menu, key, key)?;
                }
                Command::Accept if self.row < RENAME => {
                    self.mode = LayoutMode::Binding {
                        source: LAYOUT_KEYS[self.row],
                    }
                }
                Command::Accept if self.row == REMOVE => self.mode = LayoutMode::ConfirmRemove,
                Command::Delete => self.mode = LayoutMode::ConfirmRemove,
                Command::Next | Command::Accept => {
                    let Some(layout) = menu.layout(self.index) else {
                        return Err("Layout unavailable".into());
                    };
                    let req = KeyboardRequest {
                        signed: false,
                        title: menu.text("mapping_layout_editor/rename_title").into(),
                        hint: String::new(),
                        initial: clean(&layout.title).chars().take(20).collect(),
                        limit: 20,
                        numeric: false,
                        sensitive: false,
                    };
                    match keyboard(applets, &req)? {
                        Reply::Exit => return Ok(Outcome::Exit),
                        Reply::Cancelled => (),
                        Reply::Submitted(name) => {
                            menu.layout_mut(self.index)
                                .ok_or("Layout unavailable")?
                                .title = name
                        }
                    }
                }
                _ => {}
            },
        }
        Ok(Outcome::Stay)
    }
}

enum Dialog {
    Reader(Reader),
    Layout(LayoutEditor),
    Files(Picker),
    Buttons(Chord),
}
pub struct Preferences {
    catalog: Option<std::rc::Rc<crate::localized::Catalog>>,
    saved_theme: artemis_settings::Theme,
    menu: Menu,
    list_bottom: Option<usize>,
    dialog: Option<Dialog>,
}

impl Preferences {
    /// Global settings and every profile entry point use the same active
    /// backends. SDL and the Switch browser-only build lack deko3d filters.
    pub fn capabilities(library: &Library) -> Capabilities {
        let switch_media = cfg!(all(target_os = "horizon", feature = "switch-media"));
        let caps = library.mesh.capabilities();
        #[cfg(all(target_os = "horizon", feature = "switch-media"))]
        let caps = Capabilities {
            screen: crate::media::output_size(),
            ..caps
        };
        Capabilities {
            hdr: switch_media && artemis_video::hdr::DEKO3D_HDR,
            upscaling: switch_media,
            console_motion: switch_media,
            desktop: artemis_settings::limits().desktop,
            ..caps
        }
    }

    pub fn settings(library: &Library) -> Result<Self> {
        Self::settings_with(library, Self::capabilities(library), &locale())
    }
    pub fn settings_with(library: &Library, caps: Capabilities, locale: &str) -> Result<Self> {
        let mut menu = Menu::settings(&library.settings, caps, locale)?;
        menu.set_mesh_status(library.mesh.status());
        Ok(Self {
            saved_theme: library.settings.global.theme,
            catalog: crate::localized::catalog(&library.settings.global.app_locale, locale),
            menu,
            list_bottom: None,
            dialog: None,
        })
    }
    pub fn profiles(library: &Library, host_index: usize) -> Result<Self> {
        Self::profiles_at(library, host_index, ProfileAction::Pick)
    }
    pub fn profiles_at(
        library: &Library,
        host_index: usize,
        action: ProfileAction,
    ) -> Result<Self> {
        Self::profiles_at_with(
            library,
            host_index,
            action,
            Self::capabilities(library),
            &locale(),
        )
    }

    pub fn profiles_at_with(
        library: &Library,
        host_index: usize,
        action: ProfileAction,
        caps: Capabilities,
        locale: &str,
    ) -> Result<Self> {
        let host = library.hosts.list().get(host_index).ok_or("Unknown host")?;
        Self::profiles_for_key(
            library,
            host_index,
            host.profile_key(""),
            action,
            caps,
            locale,
        )
    }

    fn profiles_for_key(
        library: &Library,
        host_index: usize,
        key: &str,
        action: ProfileAction,
        caps: Capabilities,
        locale: &str,
    ) -> Result<Self> {
        let host = library.hosts.list().get(host_index).ok_or("Unknown host")?;
        let start = match action {
            ProfileAction::Pick => ProfileStart::Pick,
            ProfileAction::Manage => ProfileStart::Manage,
            ProfileAction::New => ProfileStart::New,
            ProfileAction::Edit => ProfileStart::Edit,
            ProfileAction::Rename | ProfileAction::Delete => {
                return Err("Use the host profile action".into())
            }
        };
        let mut menu = Menu::profiles_at(
            &library.settings,
            &library.profiles,
            key,
            caps,
            locale,
            start,
        )?;
        menu.set_profile_fallback(host.profile_key(""));
        Ok(Self {
            saved_theme: library.settings.global.theme,
            catalog: crate::localized::catalog(&library.settings.global.app_locale, locale),
            menu,
            list_bottom: None,
            dialog: None,
        })
    }
    /// For live status snapshots.
    pub fn menu_mut(&mut self) -> &mut Menu {
        &mut self.menu
    }

    fn theme(&self) -> artemis_settings::Theme {
        self.menu.draft_theme().unwrap_or(self.saved_theme)
    }

    pub fn display(&self) -> Page {
        let mut page = match &self.dialog {
            Some(Dialog::Reader(reader)) => reader.display(&self.menu),
            Some(Dialog::Files(picker)) => picker.display(&self.menu),
            Some(Dialog::Buttons(chord)) => chord.display(&self.menu),
            Some(Dialog::Layout(editor)) => editor.display(&self.menu),
            None => {
                let mut page = menu_display(&self.menu);
                page.list_bottom = self.list_bottom;
                page
            }
        };
        if let Some(c) = &self.catalog {
            crate::localized::settings(c, &mut page);
        }
        page.theme = self.theme();
        page
    }

    pub fn render(&self) -> String {
        let text = if self.dialog.is_some() || self.menu.confirming() {
            console_page(&self.display())
        } else if let Some(c) = self.catalog.as_ref().filter(|c| c.code() != "en-US") {
            crate::localized::settings_console(
                c,
                &menu_display(&self.menu),
                &self.menu.render(WIDTH, HEIGHT),
                true,
            )
        } else {
            self.menu.render_ascii(WIDTH, HEIGHT)
        };
        format!("\x1b[2J\x1b[HAriaNX\n\n{text}\n")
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
        let mut cmd = physical_command(keys, library);
        if self.list_bottom.is_some() && matches!(cmd, Command::Idle) {
            return Ok(Outcome::Stay);
        }
        let bottom = self.list_bottom.take();
        if let Some(last) = bottom {
            let first = last.saturating_sub(LIST_SLOTS - 1);
            if !(first..=last).contains(&self.menu.focused_row())
                && !matches!(
                    cmd,
                    Command::Back | Command::Save | Command::Previous | Command::Next
                )
            {
                // Reveal the original selection before allowing a controller edit.
                return Ok(Outcome::Stay);
            }
        }
        if let Some(Dialog::Layout(editor)) = &mut self.dialog {
            // Capture one physical button before applying UI swaps or shortcuts.
            if let LayoutMode::Binding { source } = editor.mode {
                if let Some(target) = captured(keys).first() {
                    editor.bind(&mut self.menu, source, *target as usize)?;
                }
                return Ok(Outcome::Stay);
            }
            if keys & (1 << 11) != 0 {
                cmd = Command::Delete;
            }
        } else if self.menu.confirming() {
            if matches!(cmd, Command::Accept) {
                cmd = Command::Confirm;
            } else if keys & (1 << 11) != 0 {
                cmd = Command::Delete;
            }
        }
        let navigate = matches!(cmd, Command::Up | Command::Down);
        let outcome = self.command(cmd, library, home, applets)?;
        if navigate {
            let row = self.menu.focused_row();
            self.list_bottom = bottom.map(|last| last.clamp(row, row + LIST_SLOTS - 1));
        }
        Ok(outcome)
    }

    /// Feed the action emitted by artemis_display::Touch for the current page.
    /// Physical buttons should go to input() for controller capture and swaps.
    pub fn touch(&mut self, action: Action, library: &mut Library, home: &Path) -> Result<Outcome> {
        self.touch_with(action, library, home, &mut Native)
    }

    pub fn touch_with(
        &mut self,
        action: Action,
        library: &mut Library,
        home: &Path,
        applets: &mut impl Applets,
    ) -> Result<Outcome> {
        if let Some(Dialog::Reader(reader)) = &mut self.dialog {
            if reader.touch(action) {
                return Ok(Outcome::Stay);
            }
        }
        if !matches!(action, Action::Slide(..) | Action::Buttons(_)) {
            self.list_bottom = None;
        }
        let cmd = match action {
            Action::Buttons(keys) => return self.input_with(keys, library, home, applets),
            Action::Back => Command::Back,
            Action::Confirm => Command::Confirm,
            Action::Tab(i) => {
                if self.dialog.is_none() {
                    self.menu.select_tab(i);
                }
                return Ok(Outcome::Stay);
            }
            Action::Slide(index, position) => {
                if self.dialog.is_none() {
                    self.menu.slide_to(index, position)?;
                }
                return Ok(Outcome::Stay);
            }
            Action::Favorite(_) | Action::ScrollTabs(_) | Action::RowButton(..) => {
                return Ok(Outcome::Stay)
            }
            Action::Focus(i) | Action::Activate(i) | Action::Adjust(i, _) => {
                let enabled = match &mut self.dialog {
                    Some(Dialog::Files(p)) if i < p.entries.len() => {
                        p.row = i;
                        true
                    }
                    Some(Dialog::Files(_) | Dialog::Reader(_)) => false,
                    Some(Dialog::Buttons(c)) => c.focus(i),
                    Some(Dialog::Layout(editor)) => editor.focus(i),
                    None if matches!(action, Action::Focus(_)) => {
                        // Touch reports the settled viewport edge, even for disabled rows.
                        self.list_bottom = Some(i);
                        return Ok(Outcome::Stay);
                    }
                    None => self.menu.focus_row(i),
                };
                if !enabled {
                    return Ok(Outcome::Stay);
                }
                match action {
                    Action::Activate(_) if self.dialog.is_none() && self.menu.open_slider() => {
                        return Ok(Outcome::Stay)
                    }
                    Action::Activate(_) => Command::Accept,
                    Action::Adjust(_, dir) if dir > 0 => Command::Right,
                    Action::Adjust(_, dir) if dir < 0 => Command::Left,
                    _ => return Ok(Outcome::Stay),
                }
            }
        };
        self.command(cmd, library, home, applets)
    }

    fn command(
        &mut self,
        cmd: Command,
        library: &mut Library,
        home: &Path,
        applets: &mut impl Applets,
    ) -> Result<Outcome> {
        let current_file = self.menu.pending_file();
        let result = self.dispatch(cmd, library, home, applets);
        if result.is_err() {
            let failed_file = current_file.or_else(|| self.menu.pending_file());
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
            if let Some(kind) = failed_file {
                // Reject a bad selection without discarding other settings.
                // Raw parse errors may contain fragments of a credential.
                let message = self.menu.text(match kind {
                    FileKind::WireGuard => "artemis/settings/wireguard_error_unreadable",
                    FileKind::Tailscale => "settings/tailscale_auth_key_file_invalid",
                    FileKind::NetBird => "settings/netbird_setup_key_file_empty",
                    FileKind::Import => "artemis/settings/import_profiles_error",
                    FileKind::Export => "artemis/settings/export_profiles_error",
                });
                self.dialog = Some(Dialog::Reader(Reader::notice(
                    self.menu.text("error/dialog_header"),
                    message,
                )));
                return Ok(Outcome::Stay);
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
        let theme = self.theme();
        if let Some(dialog) = &mut self.dialog {
            let reply = match dialog {
                Dialog::Reader(reader) => {
                    if !reader.respond(cmd) {
                        self.dialog = None;
                    }
                    return Ok(Outcome::Stay);
                }
                Dialog::Layout(editor) => {
                    let outcome = editor.respond(&mut self.menu, cmd, applets)?;
                    if outcome == Outcome::Close {
                        self.dialog = None;
                        self.menu.refresh_layouts();
                        return Ok(Outcome::Stay);
                    }
                    return Ok(outcome);
                }
                Dialog::Files(picker) => picker.respond(cmd, applets, &self.menu)?,
                Dialog::Buttons(chord) => chord.respond(cmd, applets, theme)?,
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
                Signal::Effect(Effect::EditLayout(index)) => {
                    self.menu.layout(index).ok_or("Layout unavailable")?;
                    self.dialog = Some(Dialog::Layout(LayoutEditor {
                        index,
                        row: 0,
                        mode: LayoutMode::List,
                    }));
                    return Ok(Outcome::Stay);
                }
                Signal::Effect(effect) => return Ok(Outcome::Effect(effect)),
                Signal::Saved(effects) => return Ok(Outcome::Saved(effects)),
                Signal::Keyboard(mut req) => {
                    if let Some(c) = &self.catalog {
                        req.title = crate::localized::keyboard(c, &req.title).into();
                    }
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
                        row: 0,
                    }));
                    return Ok(Outcome::Stay);
                }
                Signal::Preview(path) => {
                    self.dialog = Some(Dialog::Reader(Reader::config(&path, home, &self.menu)));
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
    pub(super) struct Test {
        home: PathBuf,
        pub(super) lib: Library,
        platform: Fake,
    }
    impl Test {
        pub(super) fn new(tag: &str) -> Self {
            let home = std::env::temp_dir().join(format!("prefs-{tag}-{}", std::process::id()));
            fs::create_dir(&home).unwrap();
            let mut lib = Library::open(&home).unwrap();
            // Navigation fixtures compare English labels on any developer machine.
            lib.settings.global.app_locale = "en-US".into();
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
    #[cfg(all(feature = "switch-display-clock", not(target_os = "horizon")))]
    fn vsync_setting_previews() {
        use artemis_display::{Frame, Mode, Renderer};
        let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") else {
            return;
        };
        let mut t = Test::new("vsync-preview");
        let mut renderer = Renderer::default();
        for (locale, _) in &artemis_locale::APP_LOCALES[1..] {
            t.lib.settings.global.app_locale = (*locale).into();
            for on in [true, false] {
                t.lib.settings.global.vsync_aligned_pacing = on;
                let mut p = Preferences::settings(&t.lib).unwrap();
                p.menu.select_tab(0);
                t.focus(&mut p, Field::VsyncAlignedPacing);
                for mode in [Mode::Handheld, Mode::Docked] {
                    let mut frame = Frame::new(mode);
                    renderer.draw(&mut frame, &p.display());
                    let state = if on { "on" } else { "off" };
                    let file = format!("vsync-home-{state}-{locale}-{}.png", mode.dimensions().1);
                    let path = std::path::Path::new(&dir).join(file);
                    frame
                        .write_png(std::io::BufWriter::new(fs::File::create(path).unwrap()))
                        .unwrap();
                }
            }
        }
    }

    // Render the real controls with example settings, without reading a user's library.
    #[test]
    #[cfg(not(target_os = "horizon"))]
    fn switch_settings_previews() {
        use artemis_display::{Frame, Mode, Renderer, Theme};
        let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") else {
            return;
        };
        let mut fixture = Test::new("promo");
        let mut renderer = Renderer::default();
        fixture.lib.settings.show_fps = true;
        fixture.lib.settings.fps_position = Some(2);
        fixture.lib.settings.global.show_performance_tab = true;
        fixture.lib.settings.global.raw_usb_mouse = true;
        for (file, tab, field, theme) in [
            ("video", 0, Field::PerformanceProfile, Theme::AriaDark),
            ("performance", 0, Field::ShowFps, Theme::AriaLight),
            ("advanced", 2, Field::DecoderThreads, Theme::AriaDark),
            ("mouse", 1, Field::RawUsbMouse, Theme::AriaDark),
            ("general", 3, Field::PinchToZoom, Theme::AriaLight),
        ] {
            fixture.lib.settings.global.theme = theme;
            let mut prefs = Preferences::settings(&fixture.lib).unwrap();
            prefs.menu.select_tab(tab);
            fixture.focus(&mut prefs, field);
            let page = prefs.display();
            let mut frame = Frame::new(Mode::Handheld);
            renderer.draw(&mut frame, &page);
            let path = std::path::Path::new(&dir).join(format!("{file}-720.png"));
            frame
                .write_png(std::io::BufWriter::new(fs::File::create(path).unwrap()))
                .unwrap();
        }
    }

    #[test]
    #[cfg(not(target_os = "horizon"))]
    fn triple_buffer_previews() {
        use artemis_display::{Frame, Mode, Renderer};
        let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") else {
            return;
        };
        let mut t = Test::new("triple-buffer-preview");
        let mut renderer = Renderer::default();
        for (locale, _) in &artemis_locale::APP_LOCALES[1..] {
            t.lib.settings.global.app_locale = (*locale).into();
            let mut p = Preferences::settings(&t.lib).unwrap();
            p.menu.select_tab(2);
            for (state, field) in [
                ("focused", Field::TripleBuffering),
                ("unfocused", Field::AutoDisplayQueueRecovery),
            ] {
                t.focus(&mut p, field);
                for mode in [Mode::Handheld, Mode::Docked] {
                    let mut frame = Frame::new(mode);
                    renderer.draw(&mut frame, &p.display());
                    let height = mode.dimensions().1;
                    let file = format!("after-{state}-{locale}-{height}.png");
                    let path = std::path::Path::new(&dir).join(file);
                    frame
                        .write_png(std::io::BufWriter::new(fs::File::create(path).unwrap()))
                        .unwrap();
                }
            }
        }
    }

    #[test]
    #[cfg(not(target_os = "horizon"))]
    fn pan_settings_previews() {
        use artemis_display::{Frame, Mode, Renderer};
        let Some(dir) = std::env::var_os("ARIA_TEST_PREVIEWS") else {
            return;
        };
        let mut t = Test::new("pan-preview");
        t.lib.settings.stream.remember_zoom_pan = true;
        let mut renderer = Renderer::default();
        for (locale, zoom) in [("en-US", 4.), ("en-US", 1.), ("de", 1.), ("ja", 1.)] {
            t.lib.settings.global.app_locale = locale.into();
            t.lib.settings.zoom_pan.zoom = zoom;
            let mut p = Preferences::settings(&t.lib).unwrap();
            for (name, field) in [("horizontal", Field::PanX), ("vertical", Field::PanY)] {
                t.focus(&mut p, field);
                if zoom > 1. {
                    t.platform.keyboard = Some(Reply::Submitted("-0.25".into()));
                }
                t.stay(&mut p, &[A]);
                for mode in [Mode::Handheld, Mode::Docked] {
                    let mut frame = Frame::new(mode);
                    renderer.draw(&mut frame, &p.display());
                    let state = if zoom > 1. { "zoomed" } else { "1x" };
                    let file = format!(
                        "settings-pan-{name}-{state}-{locale}-{}.png",
                        mode.dimensions().1
                    );
                    let path = std::path::Path::new(&dir).join(file);
                    frame
                        .write_png(std::io::BufWriter::new(fs::File::create(path).unwrap()))
                        .unwrap();
                }
            }
        }
    }

    #[test]
    fn typed_pan_works_by_pad_and_touch_and_survives_a_restart() {
        let mut t = Test::new("typed-pan");
        t.lib.settings.stream.remember_zoom_pan = true;
        t.lib.settings.zoom_pan.zoom = 4.;
        let id = t.lib.profiles.create("Travel", None);
        t.lib.profiles.select_for_host("pc.local", &id);
        let profiles = t.lib.profiles.clone();
        let stream = t.lib.settings.stream.clone();
        let mut p = Preferences::settings(&t.lib).unwrap();
        t.focus(&mut p, Field::PanX);
        let row = p.display().selected;
        let shown = |p: &Preferences, row: usize| p.display().rows[row].detail.clone();
        // Left, Right and the track still slide in place.
        t.stay(&mut p, &[1 << 14]);
        assert_eq!(shown(&p, row), "0.02");
        assert_eq!(t.touch(&mut p, Action::Slide(row, 625)), Outcome::Stay);
        assert_eq!(shown(&p, row), "0.25");
        // A opens the number pad. Values are limited and rounded.
        for (typed, expected) in [
            ("-0.13", "-0.13"),
            ("0,1", "0.10"),
            (".256", "0.26"),
            ("1", "0.75"),
            ("-9", "-0.75"),
            ("0", "0.00"),
            ("0.07", "0.07"),
        ] {
            t.platform.keyboard = Some(Reply::Submitted(typed.into()));
            // The keyboard applet accepts only the pad's own symbols.
            if typed.contains(',') {
                assert!(t.send(&mut p, A).is_err());
                continue;
            }
            t.stay(&mut p, &[A]);
            assert_eq!(shown(&p, row), expected, "{typed}");
            assert_eq!(p.display().selected, row);
        }
        t.platform.keyboard = Some(Reply::Cancelled);
        t.stay(&mut p, &[A]);
        t.platform.keyboard = Some(Reply::Submitted("-.-".into()));
        t.stay(&mut p, &[A]);
        assert_eq!(p.display().footer, "-0.75 ... 0.75");
        assert_eq!(shown(&p, row), "0.07");
        t.stay(&mut p, &[1 << 12]);
        assert_eq!(shown(&p, row), "0.05");
        // Tapping the other axis's label opens the same pad.
        t.platform.keyboard = Some(Reply::Submitted("-0.03".into()));
        t.tap(&mut p, row + 1);
        assert_eq!(shown(&p, row), "0.05");
        assert_eq!(shown(&p, row + 1), "-0.03");
        // Nothing is saved until Plus commits the draft.
        assert_eq!(t.lib.settings.zoom_pan.pan_x, 0.);
        assert_eq!(t.send(&mut p, PLUS).unwrap(), Outcome::Saved(vec![]));
        let saved = Library::open(&t.home).unwrap();
        let z = saved.settings.zoom_pan;
        assert_eq!((z.zoom, z.pan_x, z.pan_y), (4., 0.05, -0.03));
        assert_eq!(saved.settings.stream, stream);
        assert_eq!(t.lib.profiles, profiles);

        // At 1x there is nothing to move, so say why instead.
        t.lib.settings.zoom_pan = Default::default();
        let mut p = Preferences::settings(&t.lib).unwrap();
        t.focus(&mut p, Field::PanY);
        t.stay(&mut p, &[A]);
        assert_eq!(p.display().footer, "Zoom in to move the picture");
        // Profiles only choose whether to remember the view.
        let mut editor = Preferences::profiles_at(&t.lib, 0, ProfileAction::Edit).unwrap();
        t.focus(&mut editor, Field::RememberZoom);
        assert!(!editor
            .display()
            .rows
            .iter()
            .any(|r| r.label.ends_with(" pan")));
    }

    #[test]
    fn switch_named_profiles_are_selection_only() {
        let mut t = Test::new("readonly");
        let mut p = Preferences::profiles_at(&t.lib, 0, ProfileAction::Pick).unwrap();
        p.menu.lock_profiles(&t.lib.profiles);
        let before = t.lib.profiles.clone();
        t.stay(&mut p, &[DOWN, Y, X, PLUS]);
        assert_eq!(t.lib.profiles, before);
        assert!(!p.display().footer.contains("Edit"));
        assert!(p.display().confirmation.is_none());
        let _ = t.send(&mut p, A).unwrap();
        assert!(t.lib.profiles.selected_for_host("pc.local").is_some());
        assert_eq!(t.lib.profiles.list(), before.list());
        let mut p = Preferences::profiles_at(&t.lib, 0, ProfileAction::Manage).unwrap();
        p.menu.lock_profiles(&t.lib.profiles);
        assert_eq!(p.display().rows.len(), 2);
    }

    #[test]
    fn pairing_name_is_stable_before_first_save_without_blocking_import() {
        let root = std::env::temp_dir().join(format!("prefs-name-{}", std::process::id()));
        let home = root.join(artemis_migration::CURRENT);
        let first = Library::open(&home).unwrap().settings.global.pairing_name;
        assert_eq!(
            Library::open(&home).unwrap().settings.global.pairing_name,
            first
        );
        assert!(!home.join("settings.json").exists());
        assert!(!home.join("profile.json").exists());
        fs::remove_file(home.join("pairing-name.seed")).unwrap();
        fs::remove_dir(home).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn pairing_name_survives_restart_and_can_be_edited_in_general() {
        let mut t = Test::new("pairing-name");
        let name = t.lib.settings.global.pairing_name.clone();
        assert_eq!(name.strip_prefix("AriaNX-").unwrap().len(), 7);
        assert_eq!(
            Library::open(&t.home).unwrap().settings.global.pairing_name,
            name
        );
        let mut p = Preferences::settings(&t.lib).unwrap();
        p.menu.select_tab(3);
        t.focus(&mut p, Field::PairingName);
        t.platform.keyboard = Some(Reply::Submitted("  Living Room & TV  ".into()));
        t.stay(&mut p, &[A]);
        assert_eq!(t.lib.settings.global.pairing_name, name);
        assert_eq!(t.send(&mut p, PLUS).unwrap(), Outcome::Saved(vec![]));
        assert_eq!(
            Library::open(&t.home).unwrap().settings.global.pairing_name,
            "Living Room & TV"
        );
    }

    #[test]
    fn every_theme_previews_then_survives_a_restart() {
        use artemis_settings::Theme::*;
        let mut t = Test::new("theme-restart");
        assert_eq!(t.lib.settings.global.theme, AriaDark);
        for (expected, keys) in [
            (AriaLight, &[1 << 14][..]),
            (Pink, &[1 << 14]),
            (BorealisGrey, &[1 << 14]),
            (SwitchDark, &[1 << 14]),
            (AriaDark, &[1 << 12; 4]),
        ] {
            let saved = t.lib.settings.global.theme;
            let mut p = Preferences::settings(&t.lib).unwrap();
            assert_eq!(p.display().theme, saved);
            p.menu.select_tab(3);
            t.focus(&mut p, Field::Theme);
            t.stay(&mut p, keys);
            assert_eq!(p.display().theme, expected);
            assert_eq!(t.lib.settings.global.theme, saved);
            assert_eq!(t.send(&mut p, PLUS).unwrap(), Outcome::Saved(vec![]));
            assert_eq!(Settings::load(&t.home).unwrap().global.theme, expected);
            assert_eq!(t.lib.settings.global.theme, expected);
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
        p.menu.select_tab(2);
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
    fn connected_profile_editor_and_global_selection_use_the_same_binding() {
        let mut t = Test::new("learned-mac");
        let mac = "11:22:33:44:55:66";
        let first = t.lib.profiles.list()[0].clone();
        let second = t.lib.profiles.list()[1].clone();
        t.lib.profiles.select_for_host(mac, &first.id);
        t.lib.profiles.select_for_host("pc.local", &second.id);
        t.lib.profiles.select_for_host("other", &second.id);
        let open = |lib: &Library, action| {
            Preferences::profiles_for_key(
                lib,
                0,
                mac,
                action,
                Preferences::capabilities(lib),
                "en-US",
            )
            .unwrap()
        };
        let mut edit = open(&t.lib, ProfileAction::Edit);
        assert!(edit.render().contains(&first.name));
        assert_eq!(t.send(&mut edit, B).unwrap(), Outcome::Close);
        assert_eq!(t.lib.profiles.selected_for_host("pc.local"), Some(&second));
        let mut pick = open(&t.lib, ProfileAction::Pick);
        t.stay(&mut pick, &[UP]);
        assert_eq!(t.send(&mut pick, A).unwrap(), Outcome::Saved(vec![]));
        let saved = ProfileStore::load(&t.home).unwrap();
        assert!(saved.selected_for_host(mac).is_none());
        assert!(saved.selected_for_host("pc.local").is_none());
        assert_eq!(saved.selected_for_host("other"), Some(&second));
        assert_eq!(saved.get(&first.id), Some(&first));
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
        t.stay(&mut p, &[DOWN, A, DOWN, A, DOWN]);
        assert!(t.home.join("copies.json").is_file());
        assert!(p.render().contains("> copies.json"));
        assert!(!p.render().contains("settings.json"));
        let before = t.lib.profiles.list().len();
        t.stay(&mut p, &[A]);
        assert_eq!(t.lib.profiles.list().len(), before * 2);
        assert_eq!(ProfileStore::load(&t.home).unwrap(), t.lib.profiles);
    }

    #[test]
    fn picker_limits_visible_entries_and_refreshes_the_root() {
        let t = Test::new("picker-limit");
        for name in [
            "unrelated.txt",
            ".hidden.json",
            "a.JsOn",
            "Z.json",
            "artemis_apollo_hosts.json",
        ] {
            fs::write(t.home.join(name), "{}").unwrap();
        }
        let list =
            |export, limit| browser::list(&t.home, export, &[".json"], settings_document, limit);
        // The live profile document remains selectable. Other settings are
        // reserved, and hidden or non-JSON files consume no visible slots.
        assert_eq!(
            list(false, 3).unwrap(),
            [
                Entry::Parent,
                Entry::File("Z.json".into()),
                Entry::File("a.JsOn".into()),
                Entry::File("profile.json".into())
            ]
        );
        assert!(list(false, 2).is_err());
        assert_eq!(list(true, 0).unwrap(), [Entry::Parent, Entry::Export]);

        let root = Path::new("sdmc:/");
        let start = browser::switch_start(Path::new("/switch/Artemis-Switch/"));
        let parent = browser::parent(&start, root);
        assert_eq!(parent, Path::new("sdmc:/switch"));
        assert_eq!(browser::parent(&parent, root).as_os_str(), root.as_os_str());
        assert_eq!(browser::parent(root, root).as_os_str(), root.as_os_str());
    }

    #[test]
    fn export_blank_name_uses_default_and_cancel_writes_nothing() {
        let mut t = Test::new("export-blank");
        let mut p = Preferences::profiles_at(&t.lib, 0, ProfileAction::Manage).unwrap();
        t.stay(&mut p, &[UP, UP, A]);
        let page = p.display();
        assert_eq!(page.rows[page.selected].label, "..");
        t.stay(&mut p, &[A, DOWN]);
        assert_eq!(p.display().title, page.title);
        let out = t.home.join("profile_export.json");
        t.platform.keyboard = Some(Reply::Cancelled);
        t.stay(&mut p, &[A]);
        assert!(p.menu.waiting());
        assert!(!out.exists());
        t.platform.keyboard = Some(Reply::Submitted(String::new()));
        t.stay(&mut p, &[A]);
        assert!(!p.menu.waiting());
        assert_eq!(
            fs::read(out).unwrap(),
            fs::read(t.home.join("profile.json")).unwrap()
        );
    }

    #[test]
    fn import_preserves_bindings_to_originals_on_repeated_id_collisions() {
        let mut t = Test::new("import-conflicts");
        let original = t.lib.profiles.list()[0].clone();
        let first = t.lib.profiles.list().len();
        let doc = serde_json::json!({
            "profiles": [
                {"id": original.id, "name": "Existing"},
                {"id": "new", "name": "First", "hidden": true},
                {"id": "new", "name": "Second"},
                {"name": "Generated"}
            ],
            "active_profile_id": original.id,
            "host_profile": {"pc.local": "new", "other": original.id, "unknown": "missing"}
        });
        fs::write(t.home.join("Incoming.JSON"), doc.to_string()).unwrap();
        let mut p = Preferences::profiles_at(&t.lib, 0, ProfileAction::Manage).unwrap();
        t.stay(&mut p, &[UP, A]);
        let folder = t.home.join("Folder.json");
        fs::create_dir(&folder).unwrap();
        // Refresh, enter a directory ending in .json, then return to its parent.
        t.stay(&mut p, &[A, DOWN, A]);
        let nested = p.display();
        t.stay(&mut p, &[A]);
        fs::remove_dir(folder).unwrap();
        assert_eq!(nested.rows.len(), 1);
        assert_eq!(nested.rows[0].label, "..");
        assert_eq!(p.display().rows[1].label, "Folder.json/");
        assert_eq!(p.display().rows[2].label, "Incoming.JSON");
        t.stay(&mut p, &[DOWN, DOWN, A]);
        let store = &t.lib.profiles;
        let added = &store.list()[first..];
        assert_eq!(
            added
                .iter()
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>(),
            ["Existing (import)", "First", "Second (import)", "Generated"]
        );
        assert_ne!(added[0].id, original.id);
        assert_ne!(added[2].id, "new");
        assert!(!added[3].id.is_empty());
        assert_eq!(store.active(), Some(&original));
        assert_eq!(store.selected_for_host("other"), Some(&original));
        assert_eq!(store.selected_for_host("pc.local"), Some(&added[1]));
        assert!(store.selected_for_host("unknown").is_none());
        assert!(store.picker("pc.local").any(|p| p.id == "new" && p.hidden));
        assert!(!store.picker("other").any(|p| p.id == "new"));
        assert_eq!(ProfileStore::load(&t.home).unwrap(), *store);
    }

    #[test]
    fn legacy_profile_export_paths_are_read_only() {
        for source in artemis_host_ui::IdentitySource::ALL {
            let folder = source.directory();
            for path in [
                format!("sdmc:/switch/{folder}"),
                format!("/SWITCH/{}/profiles/backups", folder.to_ascii_uppercase()),
                format!(r"sdmc:\switch\{}\sub", folder.to_ascii_lowercase()),
                format!("sdmc:/switch/{folder}. /child"),
                format!("sdmc:/switch/AriaNX/../{folder}"),
            ] {
                assert!(
                    export_path(Path::new(&path), "profile", "profile.json").is_err(),
                    "{path}"
                );
            }
        }
        assert!(export_path(
            Path::new("sdmc:/switch/AriaNX/../other"),
            "sample",
            "sample"
        )
        .is_err());
        let t = Test::new("export-safe");
        for folder in ["AriaNX", "AriaNX-copy", "Artemis-Switch-backups"] {
            let dir = t.home.join(folder);
            assert_eq!(
                export_path(&dir, "profile", "sample").unwrap(),
                dir.join("profile.json")
            );
        }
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
            "Artemis_WOL_Overrides.JSON",
            "..",
        ] {
            assert!(
                export_path(&t.home, bad, "profile_export.json").is_err(),
                "{bad}"
            );
        }
        assert!(export_path(&t.home, &"x".repeat(65), "profile_export.json").is_err());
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

    impl Test {
        fn touch(&mut self, p: &mut Preferences, action: Action) -> Outcome {
            p.touch_with(action, &mut self.lib, &self.home, &mut self.platform)
                .unwrap()
        }
        fn tap(&mut self, p: &mut Preferences, row: usize) {
            assert_eq!(self.touch(p, Action::Activate(row)), Outcome::Stay);
        }
    }

    #[test]
    fn device_capabilities_and_system_locale_reach_the_profile_editor() {
        let mut t = Test::new("caps");
        let has = |p: &Preferences, key: &str| {
            p.menu
                .view()
                .rows
                .iter()
                .any(|row| row.title == p.menu.text(key))
        };
        let caps = Preferences::capabilities(&t.lib);
        let global = Preferences::settings(&t.lib).unwrap();
        let profile = Preferences::profiles_at(&t.lib, 0, ProfileAction::New).unwrap();
        for p in [&global, &profile] {
            assert_eq!(has(p, "settings/upscaling"), caps.upscaling);
            assert_eq!(has(p, "settings/request_hdr"), caps.hdr);
        }
        assert!(!has(&global, "artemis/settings/fsr_preset"));
        assert_eq!(has(&profile, "artemis/settings/fsr_preset"), caps.upscaling);
        let supported = Capabilities {
            hdr: true,
            upscaling: true,
            console_motion: true,
            ..caps
        };
        let profile =
            Preferences::profiles_at_with(&t.lib, 0, ProfileAction::New, supported, "fr-FR")
                .unwrap();
        assert!(has(&profile, "settings/upscaling"));
        assert!(has(&profile, "settings/request_hdr"));
        assert!(has(&profile, "artemis/settings/fsr_preset"));
        // The fixture pins English. A manual preference takes precedence
        // until automatic locale detection is explicitly selected.
        assert_eq!(
            profile.menu.text("settings/resolution"),
            global.menu.text("settings/resolution")
        );
        t.lib.settings.global.app_locale = "auto".into();
        let profile =
            Preferences::profiles_at_with(&t.lib, 0, ProfileAction::New, supported, "fr-FR")
                .unwrap();
        assert_ne!(
            profile.menu.text("settings/resolution"),
            global.menu.text("settings/resolution")
        );
    }

    #[test]
    fn profile_shortcuts_open_exact_pages_and_keep_pending_changes_local() {
        let mut t = Test::new("shortcuts");
        let before = t.lib.profiles.list().len();
        let mut p = Preferences::profiles_at(&t.lib, 0, ProfileAction::New).unwrap();
        assert_eq!(p.menu.focused_field(), Some(Field::ProfileName));
        assert!(p.display().title.contains("Create profile"));
        t.platform.keyboard = Some(Reply::Submitted("테스트 🎮".into()));
        t.tap(&mut p, 0);
        assert_eq!(p.display().rows[0].detail, "테스트 🎮");
        assert_eq!(t.lib.profiles.list().len(), before);
        assert_eq!(t.send(&mut p, PLUS).unwrap(), Outcome::Saved(vec![]));
        assert_eq!(t.lib.profiles.list().len(), before + 1);
        let mut p = Preferences::profiles_at(&t.lib, 0, ProfileAction::Edit).unwrap();
        assert_eq!(p.display().rows[0].detail, "테스트 🎮");
        t.platform.keyboard = Some(Reply::Submitted("Unsaved".into()));
        t.tap(&mut p, 0);
        assert_eq!(t.touch(&mut p, Action::Back), Outcome::Close);

        let mut p = Preferences::profiles_at(&t.lib, 0, ProfileAction::Pick).unwrap();
        let page = p.display();
        assert_eq!(page.rows[page.selected].label, "테스트 🎮");
        assert!(page.rows[0].label.contains("Global"));
        assert_eq!(t.send(&mut p, B).unwrap(), Outcome::Close);
        let mut p = Preferences::profiles_at(&t.lib, 0, ProfileAction::Manage).unwrap();
        let page = p.display();
        assert_eq!(page.title, "Manage profiles");
        assert_eq!(page.rows[page.selected].label, "테스트 🎮");
        t.tap(&mut p, page.selected);
        t.tap(&mut p, 4); // Remove
        let page = p.display();
        assert!(page.confirmation.unwrap().message.contains("테스트 🎮"));
        t.tap(&mut p, 1); // underlying list is inaccessible
        assert_eq!(t.touch(&mut p, Action::Back), Outcome::Stay);
        assert_eq!(t.lib.profiles.list().len(), before + 1);
        t.stay(&mut p, &[X]);
        assert_eq!(t.touch(&mut p, Action::Confirm), Outcome::Stay);
        assert_eq!(t.lib.profiles.list().len(), before);
        assert_eq!(t.touch(&mut p, Action::Back), Outcome::Close);
        assert_eq!(ProfileStore::load(&t.home).unwrap(), t.lib.profiles);
    }

    #[cfg(not(target_os = "horizon"))]
    #[test]
    fn desktop_locale_uses_message_precedence_and_falls_back_to_english() {
        let env = |key: &str| {
            Some(
                match key {
                    "LC_ALL" => "",
                    "LC_MESSAGES" => "zh_TW.UTF-8",
                    _ => "fr_CA.UTF-8",
                }
                .to_string(),
            )
        };
        assert_eq!(native::resolve(env), "zh_TW.UTF-8");
        assert_eq!(native::resolve(|_| None), "en-US");
        assert_eq!(native::resolve(|_| Some("C".into())), "C");
    }

    #[test]
    fn settings_follow_system_and_explicit_overrides() {
        let mut t = Test::new("locale");
        t.lib.settings.global.app_locale = "auto".into();
        let fr =
            Preferences::settings_with(&t.lib, Capabilities::default(), "fr_FR.UTF-8").unwrap();
        assert_eq!(fr.display().tabs[1], "Commandes et saisie");
        assert!(fr.render().is_ascii());
        let fallback = Preferences::settings_with(&t.lib, Capabilities::default(), "xx").unwrap();
        assert_eq!(fallback.display().tabs[1], "Controls & Input");
        t.lib.settings.global.app_locale = "de".into();
        let de = Preferences::settings_with(&t.lib, Capabilities::default(), "fr").unwrap();
        assert_eq!(de.display().tabs[1], "Steuerung und Eingabe");
        assert_eq!(fr.display().tabs[1], "Commandes et saisie");
    }

    #[test]
    fn real_touch_hitboxes_translated_labels_slider_and_input_boundaries() {
        let mut t = Test::new("touch");
        t.lib.settings.global.app_locale = "ja".into();
        t.lib.settings.stream.rumble_force = 0.5;
        let initial = Preferences::settings(&t.lib).unwrap().display();
        assert_eq!(initial.tabs.last().unwrap(), "一般");
        t.lib.settings.global.show_developer_options = true;
        let mut p = Preferences::settings(&t.lib).unwrap();
        p.menu.select_tab(3);
        let mut page = p.display();
        // Japanese resources omit settings/language, so its label falls back.
        assert_eq!(page.rows[0].label, "Language");
        assert_eq!(page.rows[0].detail, "日本語");
        assert!(page.rows.iter().any(|r| !r.label.is_ascii()));
        assert_eq!(page.tabs[1], "操作と入力");
        assert_eq!(page.tabs.last().unwrap(), "開発者向けオプション");
        let mut touch = artemis_display::Touch::default();
        assert!(touch.sample(&mut page, Some((120, 227))).is_none());
        let action = touch.sample(&mut page, None).unwrap();
        assert_eq!(t.touch(&mut p, action), Outcome::Stay);
        assert_eq!(p.display().tab, 1);
        t.tap(&mut p, 0);
        assert!(p.display().tabs.is_empty());
        assert_eq!(t.touch(&mut p, Action::Tab(0)), Outcome::Stay);
        t.tap(&mut p, usize::MAX);
        assert!(p.display().tabs.is_empty());
        t.stay(&mut p, &[B]);
        assert_eq!(p.display().tab, 1);
        t.focus(&mut p, Field::Rumble);
        let page = p.display();
        let i = page.selected;
        let start = page.rows[i].percent.unwrap();
        t.tap(&mut p, i);
        t.tap(&mut p, 1); // +
        t.tap(&mut p, 2); // Done
        assert_eq!(p.display().rows[i].percent, Some(start + 1));
        assert_eq!(t.touch(&mut p, Action::Adjust(i, -1)), Outcome::Stay);
        assert_eq!(p.display().rows[i].percent, Some(start));
        assert_eq!(t.touch(&mut p, Action::Back), Outcome::Close);
    }

    #[test]
    fn profile_controller_choice_survives_reopening_without_changing_global_input() {
        let mut t = Test::new("controller-type");
        let mut p = Preferences::profiles_at(&t.lib, 0, ProfileAction::New).unwrap();
        t.focus(&mut p, Field::ControllerType);
        let i = p.display().selected;
        assert_eq!(p.display().rows[i].detail, "Xbox");
        assert!(p.display().rows[i + 1].disabled);
        t.touch(&mut p, Action::Adjust(i, 1));
        assert_eq!(p.display().rows[i].detail, "PlayStation");
        assert!(!p.display().rows[i + 1].disabled);
        assert_eq!(t.send(&mut p, PLUS).unwrap(), Outcome::Saved(vec![]));
        let profiles = ProfileStore::load(&t.home).unwrap();
        assert!(
            profiles
                .selected_for_host("pc.local")
                .unwrap()
                .playstation_controller
        );
        assert!(!t.lib.settings.stream.playstation_controller);
    }

    #[test]
    fn swipe_keeps_visible_focus_and_controller_steps_in_place() {
        let mut t = Test::new("swipe-focus");
        let mut p = Preferences::profiles_at(&t.lib, 0, ProfileAction::New).unwrap();
        t.stay(&mut p, &[DOWN, DOWN]);
        let mut page = p.display();
        let original = page.selected;
        let mut touch = artemis_display::Touch::default();
        touch.sample(&mut page, Some((590, 275)));
        touch.sample(&mut page, Some((590, 200)));
        let action = touch.sample(&mut page, None).unwrap();
        assert_eq!(t.touch(&mut p, action), Outcome::Stay);
        let visible = p.display().visible_rows();
        assert_eq!(visible.start, 1);
        assert!(visible.contains(&original));
        assert_eq!(p.display().selected, original);
        assert_eq!(t.touch(&mut p, Action::Buttons(DOWN)), Outcome::Stay);
        assert!(p.display().selected > original);
        assert_eq!(p.display().visible_rows(), visible);
    }

    #[test]
    fn swipes_keep_disabled_tail_visible_in_settings_and_profiles() {
        let mut t = Test::new("swipe-tail");
        let mut settings = Preferences::settings(&t.lib).unwrap();
        settings.menu.select_tab(1);
        let profile = Preferences::profiles_at(&t.lib, 0, ProfileAction::New).unwrap();
        for mut p in [settings, profile] {
            let mut page = p.display();
            let original = page.selected;
            let mut touch = artemis_display::Touch::default();
            for _ in 0..12 {
                touch.sample(&mut page, Some((590, 590)));
                touch.sample(&mut page, Some((590, 110)));
                let Some(action) = touch.sample(&mut page, None) else {
                    break;
                };
                assert_eq!(t.touch(&mut p, action), Outcome::Stay);
                page = p.display();
                assert_eq!(page.selected, original);
            }
            assert_eq!(page.visible_rows().end, page.rows.len());
            assert!(!page.rows[page.selected].disabled);
            let end = page.visible_rows().end;
            touch.sample(&mut page, Some((590, 200)));
            touch.sample(&mut page, Some((590, 275)));
            let action = touch.sample(&mut page, None).unwrap();
            assert_eq!(t.touch(&mut p, action), Outcome::Stay);
            assert_eq!(p.display().visible_rows().end, end - 1);
            assert_eq!(p.display().selected, original);
            assert!(!p.display().visible_rows().contains(&original));
            assert_eq!(t.touch(&mut p, Action::Buttons(A)), Outcome::Stay);
            assert!(p.display().visible_rows().contains(&original));
            assert_eq!(p.display().selected, original);
        }
    }

    #[test]
    fn profile_drag_uses_real_track_and_preserves_viewport_and_global_settings() {
        let mut t = Test::new("profile-track");
        let global = t.lib.settings.stream.clone();
        let original = t.lib.profiles.clone();
        let mut p = Preferences::profiles_at(&t.lib, 0, ProfileAction::New).unwrap();
        t.focus(&mut p, Field::Bitrate);
        let index = p.display().selected;
        t.stay(&mut p, &[DOWN]);
        let mut page = p.display();
        let selected = page.selected;
        let y = 169 + (index - page.visible_rows().start) * 75;
        let mut touch = artemis_display::Touch::default();
        assert_eq!(touch.sample(&mut page, Some((640, y))), None);
        for (x, expected) in [(1214, 100), (66, 0), (181, 10)] {
            let action = touch.sample(&mut page, Some((x, y))).unwrap();
            assert_eq!(t.touch(&mut p, action), Outcome::Stay);
            page = p.display();
            assert_eq!(page.selected, selected);
            assert_eq!(page.rows[index].percent, Some(expected));
        }
        assert_eq!(touch.sample(&mut page, None), None);
        assert_eq!(t.lib.profiles, original);
        assert_eq!(t.send(&mut p, PLUS).unwrap(), Outcome::Saved(vec![]));
        let saved = t.lib.profiles.selected_for_host("pc.local").unwrap();
        assert_eq!(saved.bitrate_kbps, 10500);
        assert_eq!(ProfileStore::load(&t.home).unwrap(), t.lib.profiles);
        assert_eq!(t.lib.settings.stream, global);
    }

    #[test]
    fn setting_track_respects_modal_cancel_and_non_slider_boundaries() {
        let mut t = Test::new("global-track");
        let global = t.lib.settings.stream.clone();
        let mut p = Preferences::settings(&t.lib).unwrap();
        t.focus(&mut p, Field::Bitrate);
        let index = p.display().selected;
        for stale in [0, usize::MAX] {
            assert_eq!(t.touch(&mut p, Action::Slide(stale, 0)), Outcome::Stay);
            assert_eq!(p.display().selected, index);
        }
        let mut page = p.display();
        let y = 169 + (index - page.visible_rows().start) * 75;
        let mut touch = artemis_display::Touch::default();
        touch.sample(&mut page, Some((833, y)));
        let tap = touch.sample(&mut page, None).unwrap();
        assert_eq!(t.touch(&mut p, tap), Outcome::Stay);
        assert_eq!(p.display().rows[index].percent, Some(50));
        t.tap(&mut p, index);
        assert_eq!(p.display().rows.len(), 3);
        assert_eq!(t.touch(&mut p, Action::Slide(index, 0)), Outcome::Stay);
        t.stay(&mut p, &[B]);
        assert_eq!(p.display().rows[index].percent, Some(50));
        t.stay(&mut p, &[B]);
        assert!(p.display().confirmation.is_some());
        assert_eq!(t.touch(&mut p, Action::Buttons(1 << 11)), Outcome::Close);
        assert_eq!(t.lib.settings.stream, global);
    }

    #[test]
    fn custom_layout_remaps_physical_buttons_and_can_reset_rename_delete() {
        let mut t = Test::new("layout");
        t.lib.settings.stream.swap_ui_ab = true;
        let mut p = Preferences::settings(&t.lib).unwrap();
        t.stay(&mut p, &[R]);
        t.focus(&mut p, Field::MappingLayout);
        t.stay(&mut p, &[B, Y]); // built-ins are immutable
        assert_eq!(p.display().rows.len(), 3);
        t.tap(&mut p, 2); // create
        assert_eq!(p.display().rows.len(), 18);
        assert_eq!(p.display().rows[0].label, "ZL");
        t.stay(&mut p, &[B, A]); // physical A remains A during capture
        assert_eq!(p.display().rows[0].detail, "A");
        assert_eq!(p.menu.layout(2).unwrap().mapping["0"], "13");
        t.stay(&mut p, &[Y]);
        assert!(p.menu.layout(2).unwrap().mapping.is_empty());
        t.tap(&mut p, 2);
        t.tap(&mut p, 14); // Minus -> Plus
        assert_eq!(p.menu.layout(2).unwrap().mapping["7"], "9");
        t.stay(&mut p, &[B, 1 << 11]); // same physical key resets
        assert!(p.menu.layout(2).unwrap().mapping.is_empty());
        t.platform.keyboard = Some(Reply::Submitted("パッド".into()));
        t.stay(&mut p, &[R]);
        assert!(p.display().title.contains("パッド"));
        t.stay(&mut p, &[B, PLUS, A]); // Back leaves layout, settings still unsaved
        assert!(t.lib.settings.mapping_layouts.is_empty());
        assert_eq!(t.send(&mut p, PLUS).unwrap(), Outcome::Saved(vec![]));
        let settings = Settings::load(&t.home).unwrap();
        assert_eq!(settings.mapping_layouts[0].mapping["7"], "9");
        assert_eq!(settings.global.current_mapping_layout, 2);
        let mut p = Preferences::settings(&t.lib).unwrap();
        t.stay(&mut p, &[R]);
        t.focus(&mut p, Field::MappingLayout);
        t.stay(&mut p, &[B, Y, 1 << 11]);
        assert!(p.display().confirmation.is_some());
        assert!(p.display().footer.starts_with("A Cancel    B Remove"));
        assert_eq!(t.touch(&mut p, Action::Back), Outcome::Stay);
        t.tap(&mut p, REMOVE);
        assert_eq!(t.touch(&mut p, Action::Confirm), Outcome::Stay);
        assert!(p.menu.layout(2).is_none());
        assert_eq!(t.lib.settings.mapping_layouts.len(), 1);
        assert_eq!(t.send(&mut p, PLUS).unwrap(), Outcome::Saved(vec![]));
        let settings = Settings::load(&t.home).unwrap();
        assert_eq!(settings.global.current_mapping_layout, 0);
        assert!(settings.mapping_layouts.is_empty());
    }

    #[test]
    fn touch_layout_edit_keeps_later_selection_and_navigation_safe() {
        let mut t = Test::new("layout-shift");
        t.lib.settings.mapping_layouts = ["First", "Second"]
            .map(|title| artemis_settings::MappingLayout {
                title: title.into(),
                mapping: Default::default(),
            })
            .to_vec();
        t.lib.settings.global.current_mapping_layout = 3;
        let mut p = Preferences::settings(&t.lib).unwrap();
        assert!(p.menu.remove_layout(1).is_err());
        t.stay(&mut p, &[R]);
        t.focus(&mut p, Field::MappingLayout);
        t.stay(&mut p, &[A]);
        let page = p.display();
        let edit = page
            .rows
            .iter()
            .position(|r| r.label == "Edit" && r.detail == "First")
            .unwrap();
        t.tap(&mut p, edit);
        t.tap(&mut p, REMOVE);
        t.stay(&mut p, &[A]);
        assert_eq!(t.send(&mut p, PLUS).unwrap(), Outcome::Saved(vec![]));
        assert_eq!(t.lib.settings.global.current_mapping_layout, 2);
        assert_eq!(t.lib.settings.mapping_layouts[0].title, "Second");
    }

    #[test]
    fn wireguard_view_is_redacted_read_only_and_browse_keeps_the_draft() {
        let mut t = Test::new("vpn-preview");
        t.lib.settings.global.remote_access_provider = 1;
        let caps = Capabilities {
            wireguard: Some(true),
            ..Default::default()
        };
        let mut p = Preferences::settings_with(&t.lib, caps, "en-US").unwrap();
        p.menu.select_tab(4);
        t.tap(&mut p, 2);
        assert_eq!(p.display().rows[1].label, "View config");
        t.tap(&mut p, 1);
        assert!(p.render().contains("Config file not found."));
        t.stay(&mut p, &[B]);
        let file = t.home.join("wg0.conf");
        fs::write(&file,"[Interface]\nPrivateKey = sensitive-fixture\nAddress = 10.0.0.1/32\n[Peer]\nPresharedKey = another-secret").unwrap();
        t.tap(&mut p, 2);
        t.tap(&mut p, 1);
        let text = p.render();
        assert!(text.contains("PrivateKey = [REDACTED]"), "{text}");
        assert!(text.contains("10.0.0.1/32"));
        assert!(!text.contains("sensitive-fixture") && !text.contains("another-secret"));
        t.stay(&mut p, &[B]);
        fs::write(&file, include_str!("../../remote/tests/fixtures/wg0.conf")).unwrap();
        t.tap(&mut p, 2);
        t.tap(&mut p, 0);
        assert_eq!(p.display().rows[1].label, "wg0.conf");
        t.tap(&mut p, 1);
        assert_eq!(p.menu.focused_field(), Some(Field::WireGuardPath));
        assert!(t.lib.settings.global.wireguard_config_path.is_empty());
        assert_eq!(
            t.send(&mut p, PLUS).unwrap(),
            Outcome::Saved(vec![Effect::Connect(1)])
        );
        assert_eq!(
            Path::new(&t.lib.settings.global.wireguard_config_path),
            file
        );
    }

    #[test]
    fn invalid_config_does_not_close_the_editor_or_publish_the_draft() {
        let mut t = Test::new("vpn-invalid");
        let caps = Capabilities {
            wireguard: Some(true),
            ..Default::default()
        };
        let mut p = Preferences::settings_with(&t.lib, caps, "en-US").unwrap();
        fs::write(
            t.home.join("damaged.conf"),
            "PrivateKey=fixture-sensitive-value",
        )
        .unwrap();
        p.menu.select_tab(4);
        t.touch(&mut p, Action::Adjust(1, -1));
        t.tap(&mut p, 2);
        t.tap(&mut p, 0);
        t.tap(&mut p, 1);
        assert!(!p.menu.waiting());
        assert!(!p.render().contains("fixture-sensitive-value"));
        assert!(p.render().contains("Cannot read the config file"));
        t.stay(&mut p, &[B]);
        assert_eq!(p.menu.focused_field(), Some(Field::WireGuardPath));
        assert_eq!(t.lib.settings.global.remote_access_provider, 0);
        t.stay(&mut p, &[B]);
        assert_eq!(t.send(&mut p, 1 << 11).unwrap(), Outcome::Close);
        assert!(t.lib.settings.global.wireguard_config_path.is_empty());
    }

    #[test]
    fn global_back_prompts_only_for_unsaved_edits_and_touch_can_save() {
        const RIGHT: u64 = 1 << 14;
        let mut t = Test::new("dirty-back");
        t.lib.settings.stream.swap_ui_ab = true;
        let mut p = Preferences::settings_with(&t.lib, Capabilities::default(), "en-US").unwrap();
        let page = p.display();
        assert!(page.footer.starts_with("A Back"), "{}", page.footer);
        assert!(page.footer.ends_with("+ Save"));
        assert!(!page
            .rows
            .iter()
            .any(|r| matches!(r.label.as_str(), "Confirm" | "Cancel")));
        p.menu.select_tab(3);
        t.focus(&mut p, Field::Theme);
        t.stay(&mut p, &[RIGHT, A]);
        let dialog = p.display();
        assert_eq!(dialog.footer, "A Keep editing    B Save    - Don't save");
        assert_eq!(dialog.hit_test(640, 353), Some(Action::Buttons(1 << 11)));
        assert_eq!(
            dialog.confirmation.as_ref().unwrap().message,
            "Save changes?"
        );
        assert!(dialog.hit_test(1200, 678).is_none());
        assert_eq!(t.touch(&mut p, Action::Tab(1)), Outcome::Stay);
        assert!(p.display().confirmation.is_some());
        assert_eq!(t.touch(&mut p, Action::Back), Outcome::Stay);
        let page = p.display();
        assert_eq!(page.theme, artemis_settings::Theme::AriaLight);
        assert!(page.confirmation.is_none());
        let save = page.hit_test(1200, 678).unwrap();
        assert_eq!(t.touch(&mut p, save), Outcome::Saved(vec![]));
        assert_eq!(
            Settings::load(&t.home).unwrap().global.theme,
            artemis_settings::Theme::AriaLight
        );
        let mut p = Preferences::settings(&t.lib).unwrap();
        p.menu.select_tab(3);
        t.focus(&mut p, Field::Theme);
        t.stay(&mut p, &[RIGHT, A]);
        // Don't save leaves without writing anything.
        assert_eq!(p.display().theme, artemis_settings::Theme::Pink);
        assert_eq!(t.send(&mut p, 1 << 11).unwrap(), Outcome::Close);
        assert_eq!(
            t.lib.settings.global.theme,
            artemis_settings::Theme::AriaLight
        );
        assert_eq!(
            Settings::load(&t.home).unwrap().global.theme,
            t.lib.settings.global.theme
        );
    }

    #[test]
    fn raw_input_respects_swaps_and_propagates_effects() {
        let mut t = Test::new("swap");
        t.lib.settings.stream.swap_ui_ab = true;
        t.lib.settings.global.show_developer_options = true;
        let mut p = Preferences::settings(&t.lib).unwrap();
        t.stay(&mut p, &[R, R, R, R]);
        t.focus(&mut p, Field::ClearLogs);
        assert_eq!(
            t.send(&mut p, B).unwrap(),
            Outcome::Effect(Effect::Action(Field::ClearLogs))
        );
        assert_eq!(t.send(&mut p, A).unwrap(), Outcome::Close);
    }
}
