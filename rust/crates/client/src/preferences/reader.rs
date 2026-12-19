//! Scrollable read-only text for the local VPN configuration and log previews.
use super::*;
use artemis_remote::config::{load_preview, PreviewError, DISPLAY_LIMIT};

// Even a file made entirely of newlines should not allocate a Page row per
// byte. Keep one text buffer plus line offsets; materialize only nearby rows.
struct Section {
    name: String,
    text: String,
    starts: Vec<usize>,
    row: usize,
}
impl Section {
    fn new(name: &str, body: &str, columns: usize) -> Self {
        let mut text = String::with_capacity(body.len());
        let mut starts = vec![0];
        let mut col = 0;
        for ch in body.chars() {
            if ch == '\n' {
                starts.push(text.len());
                col = 0;
                continue;
            }
            if ch.is_control() || matches!(ch,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {
                continue;
            }
            if col == columns {
                starts.push(text.len());
                col = 0;
            }
            text.push(ch);
            col += 1;
        }
        Self {
            name: name.into(),
            text,
            starts,
            row: 0,
        }
    }
    fn visible(&self) -> std::ops::Range<usize> {
        self.row.saturating_sub(6)..(self.row + 8).min(self.starts.len())
    }
    fn line(&self, i: usize) -> &str {
        let end = self.starts.get(i + 1).copied().unwrap_or(self.text.len());
        &self.text[self.starts[i]..end]
    }
}

pub(super) struct Reader {
    title: String,
    sections: Vec<Section>,
    tab: usize,
}

fn preview(
    path: &Path,
    home: &Path,
) -> std::result::Result<artemis_remote::config::Preview, PreviewError> {
    // Configured paths can come from older, hand-edited settings documents.
    // Apply the same SD root and extension rules as the graphical browser.
    let root = picker_root(home);
    if check_path(path).is_err()
        || !path.starts_with(&root)
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("conf"))
    {
        return Err(PreviewError::Unreadable);
    }
    let mut current = root.clone();
    for part in path
        .strip_prefix(&root)
        .map_err(|_| PreviewError::Unreadable)?
    {
        current.push(part);
        let meta = fs::symlink_metadata(&current).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                PreviewError::Missing
            } else {
                PreviewError::Unreadable
            }
        })?;
        if meta.is_symlink() || (current == path && !meta.is_file()) {
            return Err(PreviewError::Unreadable);
        }
    }
    load_preview(path, DISPLAY_LIMIT)
}

impl Reader {
    pub(super) fn notice(title: &str, body: &str) -> Self {
        Self {
            title: title.into(),
            sections: vec![Section::new("", body, 42)],
            tab: 0,
        }
    }

    pub(super) fn config(path: &Path, home: &Path, menu: &Menu) -> Self {
        let title = menu.text("settings/vpn_config_view").to_owned();
        let text = match preview(path, home) {
            Ok(preview) => {
                let mut text = format!("{}\n{}", path.display(), preview.text);
                if preview.truncated {
                    text.push('\n');
                    text.push_str(menu.text("settings/vpn_config_truncated"));
                }
                text
            }
            Err(error) => menu
                .text(match error {
                    PreviewError::Missing => "settings/vpn_config_missing",
                    PreviewError::Unreadable => "settings/vpn_config_unreadable",
                    PreviewError::Empty => "settings/vpn_config_empty",
                })
                .to_owned(),
        };
        Self {
            title,
            sections: vec![Section::new("", &text, 42)],
            tab: 0,
        }
    }

    #[cfg(any(test, target_os = "horizon"))]
    pub(super) fn logs(review: &crate::logging::Review) -> std::io::Result<Self> {
        use crate::logging::LogFile;
        Ok(Self {
            title: review.title().into(),
            sections: vec![
                Section::new("stream_diag.log", review.text(LogFile::Stream)?, 32),
                Section::new("vpn.log", review.text(LogFile::Vpn)?, 32),
            ],
            tab: 0,
        })
    }

    pub(super) fn display(&self, menu: &Menu) -> Page {
        let section = &self.sections[self.tab];
        let range = section.visible();
        let mut page = Page::rows(
            format!(
                "{}  {}/{}",
                self.title,
                section.row + 1,
                section.starts.len()
            ),
            range.clone().map(|i| Row::new(section.line(i))),
        );
        page.selected = section.row - range.start;
        page.footer = format!("{} {}    ZL/ZR", menu.buttons()[1], menu.text("hints/back"));
        if self.sections.len() > 1 {
            page.tabs = self.sections.iter().map(|s| s.name.clone()).collect();
            page.tab = self.tab;
            page.footer
                .push_str("    L/R  Switch log    Local preview only. Upload unavailable.");
        }
        page
    }
    pub(super) fn touch(&mut self, action: Action) -> bool {
        let section = &mut self.sections[self.tab];
        match action {
            Action::Focus(i) | Action::Activate(i) => {
                if let Some(row) = section.visible().nth(i) {
                    section.row = row;
                }
            }
            Action::Tab(i) if i < self.sections.len() => self.tab = i,
            _ => return false,
        }
        true
    }
    pub(super) fn respond(&mut self, cmd: Command) -> bool {
        let section = &mut self.sections[self.tab];
        let end = section.starts.len() - 1;
        match cmd {
            Command::Back | Command::Save => return false,
            Command::Up => section.row = section.row.saturating_sub(1),
            Command::Down => section.row = (section.row + 1).min(end),
            Command::PageUp => section.row = section.row.saturating_sub(7),
            Command::PageDown => section.row = (section.row + 7).min(end),
            Command::Previous | Command::Left => {
                self.tab = (self.tab + self.sections.len() - 1) % self.sections.len()
            }
            Command::Next | Command::Right => self.tab = (self.tab + 1) % self.sections.len(),
            _ => {}
        }
        true
    }
}
