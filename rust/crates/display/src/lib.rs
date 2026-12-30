//! Main-thread Artemis menus. All hitboxes use 1280x720 touch coordinates.
#[cfg(feature = "box-art")]
pub mod box_art;
mod canvas;
mod hints;
mod input;
mod layout;
mod render;
mod scroll;
#[cfg(any(switch, test))]
mod switch;

pub use artemis_settings::Theme;
pub use canvas::{Art, Frame};
pub use input::{Action, Touch};
pub use layout::{LIST_PITCH, LIST_SLOTS};
#[cfg(feature = "stream-startup")]
pub use render::startup::StreamStart;
pub use render::{
    link::{LinkPhase, LinkView},
    theme_colors,
    Renderer,
};
pub use scroll::Position as ScrollPosition;
#[cfg(switch)]
pub use switch::{Display, Error};
pub use text::Labels;

use qrcodegen::{QrCode, QrCodeEcc};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    Handheld,
    Docked,
}

impl Mode {
    pub fn dimensions(self) -> (usize, usize) {
        match self {
            Self::Handheld => (1280, 720),
            Self::Docked => (1920, 1080),
        }
    }
    fn scale(self, value: usize) -> usize {
        match self {
            Self::Handheld => value,
            Self::Docked => value * 3 / 2,
        }
    }
}

#[derive(Clone, Default)]
pub struct Row {
    pub label: String,
    pub detail: String,
    /// Smaller muted text under the label. Only full-width list rows draw it.
    pub help: String,
    pub art: Option<Art>,
    pub favorite: bool,
    /// Grid navigation tiles stay selectable without a favorite action.
    pub hide_star: bool,
    pub running: bool,
    pub disabled: bool,
    /// Slider position, clamped to 0..=100 on display.
    pub percent: Option<u8>,
    /// Buttons side by side, in place of the label. Empty for a normal row.
    pub buttons: Vec<String>,
    /// The one the controller would press.
    pub button: usize,
    /// The next row carries on this row's text. They draw as one item.
    pub continued: bool,
    /// An on/off setting. PC frontends draw a switch in place of the value.
    pub toggle: Option<bool>,
    /// The settings group this row belongs to. PC frontends title each group.
    pub section: String,
}

/// Next focus in a list where `continued` joins the slots of one long text.
/// A text that fits on screen takes one step. A taller one scrolls by slot.
pub fn step(i: usize, len: usize, up: bool, continued: impl Fn(usize) -> bool) -> usize {
    let page = layout::LIST_SLOTS - 1;
    if up {
        let top = i.max(page) - page;
        let mut start = i;
        while start > 0 && continued(start - 1) {
            if start <= top {
                return i - 1;
            }
            start -= 1;
        }
        // Stay put at the first item, keeping its text in view.
        return if start == 0 { i } else { start - 1 };
    }
    if i + 1 >= len {
        return i;
    }
    let mut next = i + 1;
    // The viewport ends at the focus once it has scrolled.
    let end = if !continued(i) {
        next + page
    } else {
        next.max(page)
    };
    while next < end && next + 1 < len && continued(next) {
        next += 1;
    }
    next
}

impl Row {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            ..Self::default()
        }
    }
}
impl From<&str> for Row {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}
impl From<String> for Row {
    fn from(s: String) -> Self {
        Self::new(s)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Layout {
    #[default]
    List,
    Grid,
    Overlay,
}

pub struct Confirmation {
    pub message: String,
    pub cancel: String,
    pub accept: String,
}

pub struct Pairing {
    pub host: String,
    pub instruction: String,
    pub pin: String,
    pub cancel: String,
    pub back: char,
}

pub struct Page {
    pub mouse_hints: bool,
    pub theme: Theme,
    /// The rows are the values of one setting, and this one is in use. PC
    /// frontends draw them as a popup list.
    pub choice: Option<usize>,
    pub sidebar_separator: Option<usize>,
    pub title: String,
    pub tabs: Vec<String>,
    pub tab: usize,
    /// Controller focus is independent of the active category.
    pub tab_focus: Option<usize>,
    /// Settled bottom edge of a swiped sidebar, independent of keyboard focus.
    pub tab_bottom: Option<usize>,
    /// Allow the sidebar to scroll independently of its active tab.
    pub focus_tab_swipes: bool,
    pub rows: Vec<Row>,
    pub selected: usize,
    /// Last visible settings row after a swipe, including read-only rows.
    pub list_bottom: Option<usize>,
    pub layout: Layout,
    pub footer: String,
    /// Logical hints from browser screens use the active face button mapping.
    pub footer_swaps: [bool; 2],
    /// Preserve user and host text following the Back hint verbatim.
    pub footer_status: bool,
    /// One line above an in-stream panel's rows. Empty for none.
    pub note: String,
    /// The bottom row an in-stream list last showed. It stays put while the
    /// selected row is on screen, so tapping a row does not move the list.
    pub window: Option<usize>,
    pub confirmation: Option<Confirmation>,
    pub pairing: Option<Pairing>,
    pub link: Option<LinkView>,
    /// Only editor pages may opt into dragging progress tracks.
    pub slider_touch: bool,
    /// Enable the rightmost + Save hint as a touch target.
    pub save_touch: bool,
    pub end_session_touch: bool,
    library: Vec<(usize, layout::Line)>,
    scroll: Option<scroll::Position>,
    qr: Option<QrCode>,
}

impl Page {
    pub fn rows<R: Into<Row>>(title: impl Into<String>, rows: impl IntoIterator<Item = R>) -> Self {
        Self {
            mouse_hints: false,
            theme: Theme::default(),
            choice: None,
            sidebar_separator: None,
            title: title.into(),
            tabs: vec![],
            tab: 0,
            tab_focus: None,
            tab_bottom: None,
            focus_tab_swipes: false,
            rows: rows.into_iter().map(Into::into).collect(),
            selected: 0,
            list_bottom: None,
            layout: Layout::List,
            footer: "B  Back       A  Select".into(),
            footer_swaps: [false; 2],
            footer_status: false,
            note: String::new(),
            window: None,
            confirmation: None,
            pairing: None,
            link: None,
            slider_touch: false,
            save_touch: false,
            end_session_touch: false,
            library: Vec::new(),
            scroll: None,
            qr: None,
        }
    }
    /// An empty list that scrolls by line. The caller draws over its rows.
    /// Swipes, coasting and both ends then behave as on every other page.
    pub fn reader(title: impl Into<String>, max_scroll: usize, line: usize) -> Self {
        let lines = max_scroll.div_ceil(layout::LIST_PITCH);
        let blank = Row {
            disabled: true,
            ..Default::default()
        };
        let mut page = Self::rows(title, vec![blank; lines + layout::LIST_SLOTS]);
        page.selected = line.min(lines) + layout::LIST_SLOTS - 1;
        page
    }
    /// The first line a reader settled on.
    pub fn reader_line(&self) -> usize {
        self.selected.saturating_sub(layout::LIST_SLOTS - 1)
    }
    /// Plain UTF-8 lines, with optional initial "> " focus marker.
    pub fn text(title: impl Into<String>, text: &str) -> Self {
        let mut selected = 0;
        let mut page = Self::rows(
            title,
            text.lines().enumerate().map(|(i, line)| {
                if let Some(label) = line.strip_prefix("> ") {
                    selected = i;
                    label
                } else {
                    line
                }
            }),
        );
        page.selected = selected;
        page
    }
    /// Reserve the right side of a list for an offline QR code.
    /// Invalid or oversized payloads clear any previous code.
    pub fn set_qr(&mut self, text: Option<&str>) -> bool {
        self.qr = text
            .filter(|s| !s.is_empty() && s.len() <= 1024)
            .and_then(|s| QrCode::encode_text(s, QrCodeEcc::Medium).ok());
        self.qr.is_some()
    }
    pub fn qr_code(&self) -> Option<&QrCode> {
        self.qr.as_ref()
    }

    /// Preserve application bars and host groups in desktop grid layouts.
    pub fn row_lines(&self) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
        (0..self.total_lines()).map(|i| self.start(i)..self.start(i + 1))
    }

    pub fn selected(&self) -> Option<usize> {
        self.rows
            .len()
            .checked_sub(1)
            .map(|end| end.min(self.selected))
    }
}
#[cfg(all(test, not(switch)))]
mod mock;
mod text;
