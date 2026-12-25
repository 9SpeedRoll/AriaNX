use super::{Field, Menu, Source};
use std::fmt::Write;

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Op {
    Field(Field),
    Select(Field, usize),
    EditLayout(usize),
    Adjust(bool),
    Profile(String),
    Manage,
    Create,
    Defaults,
    Export,
    Overwrite(std::path::PathBuf),
    Import,
    Edit(String),
    Rename(String),
    Duplicate(String),
    Hide(String),
    Delete(String),
    Remove(String),
    BrowseConfig,
    ViewConfig(std::path::PathBuf),
    LoadKey,
    TypeKey,
    ClearKey,
    Cancel,
    Discard,
}
/// A sanitized presentation row. The operation stays private to the menu.
pub struct Item {
    pub(super) op: Op,
    pub percent: Option<u8>,
    /// Set for an on/off setting.
    pub toggle: Option<bool>,
    pub title: String,
    pub value: String,
    pub section: String,
    pub enabled: bool,
    pub(super) adjustable: bool,
}
impl Item {
    pub(super) fn new(op: Op, title: &str) -> Self {
        Self {
            op,
            percent: None,
            toggle: None,
            title: clean(title, 256, false),
            value: String::new(),
            section: String::new(),
            enabled: true,
            adjustable: false,
        }
    }
    pub(super) fn value(mut self, value: &str) -> Self {
        self.value = clean(value, 256, false);
        self
    }
}
#[derive(Default)]
pub(super) struct Panel {
    pub title: String,
    pub rows: Vec<Item>,
    pub focus: usize,
    /// The value in use, when the rows are the values of one setting.
    pub current: Option<usize>,
}
impl Panel {
    pub fn new(title: &str, rows: Vec<Item>) -> Self {
        let focus = rows.iter().position(|r| r.enabled).unwrap_or(0);
        Self {
            title: clean(title, 256, false),
            rows,
            focus,
            current: None,
        }
    }
    pub fn selected(&self) -> Option<&Op> {
        self.rows
            .get(self.focus)
            .filter(|r| r.enabled)
            .map(|r| &r.op)
    }
    pub fn focus(&mut self, op: &Op) {
        if let Some(i) = self.rows.iter().position(|r| r.enabled && r.op == *op) {
            self.focus = i
        }
    }
    pub fn advance(&mut self, forward: bool, steps: usize) {
        let len = self.rows.len();
        if len == 0 {
            return;
        }
        for _ in 0..steps {
            for _ in 0..len {
                self.focus = if forward {
                    (self.focus + 1) % len
                } else {
                    (self.focus + len - 1) % len
                };
                if self.rows[self.focus].enabled {
                    break;
                }
            }
        }
    }
}

// User-provided profile names and provider text must not inject terminal
// controls or bidi overrides. Clip on scalar boundaries, never inside UTF-8.
fn clean(s: &str, width: usize, ascii: bool) -> String {
    s.chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
        .take(width)
        .map(|c| if ascii && !c.is_ascii() { '?' } else { c })
        .collect()
}
fn line(row: &Item, selected: bool, width: usize, ascii: bool) -> String {
    let prefix = if selected {
        "> "
    } else if row.enabled {
        "  "
    } else {
        "- "
    };
    let available = width.saturating_sub(2);
    let value = clean(&row.value, available / 2, ascii);
    let indent = if value.is_empty() {
        0
    } else {
        2 + value.chars().count()
    };
    let title = clean(&row.title, available.saturating_sub(indent), ascii);
    if indent == 0 {
        format!("{prefix}{title}")
    } else {
        format!("{prefix}{title}  {value}")
    }
}

/// Active list and footer for a graphical renderer. A destructive confirmation
/// sits above its original list. Other selectors are navigable lists themselves.
pub struct View<'a> {
    pub title: String,
    pub rows: &'a [Item],
    pub selected: usize,
    pub tabs: Vec<&'static str>,
    pub tab: usize,
    pub footer: String,
    pub save_shortcut: bool,
    /// Prompt, cancel caption, accept caption.
    pub confirm: Option<(&'a str, &'a str, &'a str)>,
    /// Set while the rows are one setting's values, to the one in use.
    pub choice: Option<usize>,
}

impl Menu {
    /// Physical A/B/X/Y labels for confirm, back, delete, and edit.
    /// UI swaps in a draft become active only after dismissal.
    pub fn buttons(&self) -> [&'static str; 4] {
        self.buttons
    }

    pub fn text<'a>(&'a self, key: &'a str) -> &'a str {
        self.catalog.get(key)
    }
    /// The unsaved-changes prompt's third answer, beside Keep editing and Save.
    pub fn discard_answer(&self) -> Option<&str> {
        self.discard_prompt()
            .then(|| self.active().rows[1].title.as_str())
    }
    pub fn confirming(&self) -> bool {
        matches!(
            self.modal.as_ref().map(|m| m.rows.as_slice()),
            Some([
                Item { op: Op::Cancel, .. },
                Item {
                    op: Op::Remove(_) | Op::Overwrite(_) | Op::Discard,
                    ..
                }
            ])
        )
    }
    pub fn view(&self) -> View<'_> {
        let active = self.active();
        let confirm = self.confirming().then(|| {
            (
                active.title.as_str(),
                active.rows[0].title.as_str(),
                if self.discard_prompt() {
                    self.catalog.frontend("Save")
                } else {
                    active.rows[1].title.as_str()
                },
            )
        });
        let panel = if confirm.is_some() {
            &self.panel
        } else {
            active
        };
        let mut title = panel.title.trim_end_matches('…').to_owned();
        if let Some(row) = panel.rows.get(panel.focus) {
            // Name the focused group on the tabbed Settings page. A profile
            // editor's title already says where you are.
            let grouped = matches!(self.source, Source::Global { .. });
            if grouped && !row.section.is_empty() && row.section != title {
                let _ = write!(title, " / {}", row.section);
            }
        }
        let mut tabs = Vec::new();
        let mut tab = 0;
        if let Source::Global { page, .. } = &self.source {
            // Leave the global form in place behind the discard dialog.
            if self.modal.is_none() || self.discard_prompt() {
                for p in crate::Page::available(self.caps) {
                    if p == *page {
                        tab = tabs.len();
                    }
                    tabs.push(p.title());
                }
            }
        }
        let footer = if self.message.is_empty() {
            self.help()
        } else {
            clean(&self.message, 256, false)
        };
        View {
            save_shortcut: self.modal.is_none() && !tabs.is_empty() && self.message.is_empty(),
            title,
            rows: &panel.rows,
            selected: panel.focus,
            tabs,
            tab,
            footer,
            choice: panel.current.filter(|_| confirm.is_none()),
            confirm,
        }
    }

    /// A stale/disabled row must not activate the previous selection.
    pub fn focus_row(&mut self, index: usize) -> bool {
        if self.closed || self.waiting() || self.confirming() {
            return false;
        }
        let panel = self.modal.as_mut().unwrap_or(&mut self.panel);
        if !panel.rows.get(index).is_some_and(|item| item.enabled) {
            return false;
        }
        panel.focus = index;
        self.message.clear();
        true
    }

    /// Keep swipe scrolling usable across groups of read-only status rows.
    pub fn scroll_to(&mut self, index: usize) {
        let panel = self.active();
        if index >= panel.rows.len() {
            return;
        }
        let i = if index >= panel.focus {
            panel.rows[index..]
                .iter()
                .position(|r| r.enabled)
                .map(|offset| index + offset)
        } else {
            panel.rows[..=index].iter().rposition(|r| r.enabled)
        };
        if let Some(i) = i {
            self.focus_row(i);
        }
    }

    pub fn select_tab(&mut self, index: usize) {
        if self.closed || self.waiting() || self.modal.is_some() {
            return;
        }
        let Source::Global { page, .. } = &mut self.source else {
            return;
        };
        if let Some(next) = crate::Page::available(self.caps).nth(index) {
            if *page != next {
                *page = next;
                self.message.clear();
                self.form(None);
            }
        }
    }
    /// Plain UTF-8 text without a clear-screen prefix. Width counts scalars.
    pub fn render(&self, width: usize, height: usize) -> String {
        self.draw(width, height, false)
    }
    /// Single-byte-safe text for libnx. The caller owns cursor control.
    pub fn render_ascii(&self, width: usize, height: usize) -> String {
        self.draw(width, height, true)
    }
    fn draw(&self, width: usize, height: usize, ascii: bool) -> String {
        if width == 0 || height == 0 {
            return String::new();
        }
        let panel = self.active();
        let mut lines = Vec::new();
        let mut title = panel.title.clone();
        if let Some(current) = panel.rows.get(panel.focus) {
            if !current.section.is_empty() && current.section != title {
                let _ = write!(title, " / {}", current.section);
            }
            let _ = write!(title, "  ({}/{})", panel.focus + 1, panel.rows.len());
        }
        lines.push(title);
        let reserve = usize::from(!self.message.is_empty()) + 1;
        let count = height.saturating_sub(1 + reserve).max(1);
        let first = panel
            .focus
            .saturating_sub(count / 2)
            .min(panel.rows.len().saturating_sub(count));
        for (i, item) in panel.rows.iter().enumerate().skip(first).take(count) {
            lines.push(line(item, i == panel.focus, width, ascii));
        }
        if !self.message.is_empty() {
            lines.push(self.message.clone())
        }
        lines.push(self.help());
        lines
            .into_iter()
            .take(height)
            .map(|s| clean(&s, width, ascii))
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn help(&self) -> String {
        let [a, b, x, y] = self.buttons;
        let get = |key| self.catalog.get(key);
        let cancel = get("common/cancel");
        let confirm = get("common/confirm");
        let edit = get("common/edit");
        if self.pending.is_some() {
            return format!("{b} {cancel}");
        }
        if let Some(panel) = &self.modal {
            if matches!(panel.selected(),Some(Op::Select(Field::MappingLayout,index)) if self.layout(*index).is_some())
            {
                return format!("{b} {cancel}  {a} {confirm}  {y} {edit}");
            }
            return format!("{b} {cancel}  {a} {confirm}");
        }
        match &self.source {
            Source::Global { .. } => format!(
                "{b} {}  L/R Sections{}  {a} {edit}  + {}",
                get("hints/back"),
                if self
                    .panel
                    .rows
                    .get(self.panel.focus)
                    .is_some_and(|r| r.adjustable)
                {
                    "  < > Adjust"
                } else {
                    ""
                },
                self.catalog.frontend("Save")
            ),
            Source::Host {
                editor: Some(_), ..
            } => format!("{b} {cancel}  < >  {a} {edit}  + {confirm}"),
            Source::Host { .. } => {
                let mut hint = format!("{b} {}  {a} {confirm}", get("hints/back"));
                if !self.read_only_profiles
                    && matches!(self.panel.selected(),Some(Op::Profile(id)) if !id.is_empty())
                {
                    let _ = write!(
                        hint,
                        "  {y} {edit}  {x} {}  + {}",
                        get("host/delete_profile"),
                        get("host/rename_profile")
                    );
                }
                hint
            }
        }
    }
}
