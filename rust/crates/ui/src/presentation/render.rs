use super::{Field, Menu, Source};
use std::fmt::Write;

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Op {
    Field(Field),
    Select(Field, usize),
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
    LoadKey,
    TypeKey,
    ClearKey,
    Cancel,
}
pub(super) struct Item {
    pub op: Op,
    pub title: String,
    pub value: String,
    pub section: String,
    pub enabled: bool,
}
impl Item {
    pub fn new(op: Op, title: &str) -> Self {
        Self {
            op,
            title: clean(title, 256, false),
            value: String::new(),
            section: String::new(),
            enabled: true,
        }
    }
    pub fn value(mut self, value: &str) -> Self {
        self.value = clean(value, 256, false);
        self
    }
}
#[derive(Default)]
pub(super) struct Panel {
    pub title: String,
    pub rows: Vec<Item>,
    pub focus: usize,
}
impl Panel {
    pub fn new(title: &str, rows: Vec<Item>) -> Self {
        let focus = rows.iter().position(|r| r.enabled).unwrap_or(0);
        Self {
            title: clean(title, 256, false),
            rows,
            focus,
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

impl Menu {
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
        let get = |key| self.catalog.get(key);
        let cancel = get("common/cancel");
        let confirm = get("common/confirm");
        let edit = get("common/edit");
        if self.pending.is_some() {
            return format!("B {cancel}");
        }
        if let Some(panel) = &self.modal {
            if matches!(self.source, Source::Global { .. })
                && matches!(
                    panel.selected(),
                    Some(Op::Select(Field::MappingLayout, 2..))
                )
            {
                return format!("A {confirm}  Y {edit}  B {cancel}");
            }
            return format!("A {confirm}  B {cancel}");
        }
        match &self.source {
            Source::Global { .. } => format!("L/R  < >  A {edit}  + {confirm}  B {cancel}"),
            Source::Host {
                editor: Some(_), ..
            } => format!("< >  A {edit}  + {confirm}  B {cancel}"),
            Source::Host { .. } => {
                let mut hint = format!("A {confirm}  B {}", get("hints/back"));
                if matches!(self.panel.selected(),Some(Op::Profile(id)) if !id.is_empty()) {
                    let _ = write!(
                        hint,
                        "  Y {edit}  X {}  + {}",
                        get("host/delete_profile"),
                        get("host/rename_profile")
                    );
                }
                hint
            }
        }
    }
}
