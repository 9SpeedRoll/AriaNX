//! The Benchmarks page outside a stream. Holds only state, so every step can
//! run on a PC. The Switch loop supplies input, the keyboard and the window.
use super::{
    chart::{Area, Ink},
    library::{self, Entry, Id, Kind, Label},
};
use artemis_display::{Action, Confirmation, Frame, Labels, Page, Row, Theme};
use artemis_host_ui::keys::*;
use artemis_overlay::ResultPage;
use std::{collections::BTreeMap, io, path::PathBuf, thread::JoinHandle};

/// Lines per ZL or ZR press.
const JUMP: usize = 5;
const LEFT_KEYS: u64 = LEFT | LEFT << 4 | LEFT << 8;
const RIGHT_KEYS: u64 = RIGHT | RIGHT << 4 | RIGHT << 8;
const ACTIONS: [&str; 4] = ["View results", "Rename", "Edit tags", "Delete run"];

#[derive(Debug, PartialEq)]
pub(crate) enum Request {
    Close,
    /// The neighbouring section of the main sidebar.
    Section {
        next: bool,
    },
    /// Ask for one line of text, then call `text`.
    Keyboard {
        title: String,
        initial: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
enum Filter {
    All,
    Kind(Kind),
    Tag(String),
}

enum Loaded {
    List(io::Result<library::Listing>),
    Run(Id, io::Result<Box<ResultPage>>),
}

struct Viewer {
    page: ResultPage,
    /// The comparison itself, then each mode.
    tab: usize,
    line: usize,
}

impl Viewer {
    fn shown(&self) -> &ResultPage {
        match self.tab.checked_sub(1) {
            Some(i) => &self.page.details[i],
            None => &self.page,
        }
    }

    fn area(&self) -> Area {
        // Beside the mode tabs, or a readable width across the whole page.
        if self.page.details.is_empty() {
            Area {
                x: 180,
                width: 920,
                ..Area::PAGE
            }
        } else {
            Area::PAGE
        }
    }

    fn max(&self) -> usize {
        self.area().max_scroll(self.shown())
    }

    fn select(&mut self, tab: usize) {
        if tab <= self.page.details.len() && tab != self.tab {
            self.tab = tab;
            self.line = 0;
        }
    }
}

#[derive(Default)]
enum View {
    #[default]
    List,
    Run {
        id: Id,
        row: usize,
        confirm: bool,
    },
    Results(Id, Box<Viewer>),
}

#[derive(Clone, Copy)]
enum Edit {
    Name,
    Tags,
}

pub(crate) struct Browser {
    dir: PathBuf,
    runs: Vec<Entry>,
    /// Derived from the labels, so rebuilt only when they change.
    filters: Vec<Filter>,
    filter: usize,
    selected: usize,
    view: View,
    job: Option<JoinHandle<Loaded>>,
    /// The run the job is reading. None while it lists the folder.
    reading: Option<Id>,
    /// The run to show. Leaving its page clears this, so a late reader can
    /// never replace what is on screen by then.
    opening: Option<Id>,
    edit: Option<Edit>,
    message: String,
    pub theme: Theme,
    pub swaps: [bool; 2],
}

impl Drop for Browser {
    fn drop(&mut self) {
        // Never leave a reader using the card after this page closes.
        if let Some(job) = self.job.take() {
            let _ = job.join();
        }
    }
}

impl Browser {
    pub fn new(dir: PathBuf) -> Self {
        let mut browser = Self {
            dir,
            runs: Vec::new(),
            filters: filters(&[]),
            filter: 0,
            selected: 0,
            view: View::List,
            job: None,
            reading: None,
            opening: None,
            edit: None,
            message: String::new(),
            theme: Theme::default(),
            swaps: [false; 2],
        };
        let dir = browser.dir.clone();
        browser.spawn(move || Loaded::List(library::list(&dir)));
        browser
    }

    fn spawn(&mut self, work: impl FnOnce() -> Loaded + Send + 'static) {
        match std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(work)
        {
            Ok(job) => self.job = Some(job),
            Err(_) => self.message = "Could not start the file reader. Try again.".into(),
        }
    }

    fn start_reading(&mut self, id: Id) {
        self.reading = None;
        let Some(run) = self.entry(id).cloned() else {
            self.opening = None;
            return;
        };
        let dir = self.dir.clone();
        self.spawn(move || Loaded::Run(id, library::open(&dir, &run).map(Box::new)));
        if self.job.is_some() {
            self.reading = Some(id);
        } else {
            self.opening = None;
        }
    }

    /// Take finished file work. Returns true if the page changed.
    pub fn poll(&mut self) -> bool {
        if !self.job.as_ref().is_some_and(JoinHandle::is_finished) {
            return false;
        }
        let read = self.reading.take();
        let done = self.job.take().unwrap().join();
        // One file is read at a time. Drop a run nobody waits for any more and
        // read the one chosen since.
        if read.is_some() && read != self.opening {
            if let Some(id) = self.opening {
                self.start_reading(id);
            }
            return true;
        }
        self.opening = None;
        self.message.clear();
        match done {
            Ok(Loaded::List(Ok(listing))) => {
                self.runs = listing.runs;
                self.rebuild_filters();
                if let Err(e) = listing.index {
                    self.message = if e.kind() == io::ErrorKind::Unsupported {
                        "A newer version saved these names and tags, so they are not shown."
                    } else {
                        "Names and tags could not be read. The recordings are safe."
                    }
                    .into();
                }
            }
            Ok(Loaded::Run(id, Ok(page))) => {
                self.view = View::Results(
                    id,
                    Box::new(Viewer {
                        page: *page,
                        tab: 0,
                        line: 0,
                    }),
                );
            }
            Ok(Loaded::Run(_, Err(e))) => {
                self.message = match e.kind() {
                    io::ErrorKind::NotFound => {
                        "The file is missing. You can remove this run from the list."
                    }
                    io::ErrorKind::FileTooLarge => "This file is too large to open.",
                    _ => "This file is damaged and has no usable results. You can delete it.",
                }
                .into();
            }
            Ok(Loaded::List(Err(_))) => {
                self.message = "Could not read the benchmarks folder.".into();
            }
            Err(_) => self.message = "The file reader stopped. Try again.".into(),
        }
        true
    }

    /// Follow the selected filter, since its position can move.
    fn rebuild_filters(&mut self) {
        let old = std::mem::replace(&mut self.filters, filters(&self.runs));
        let kept = old.get(self.filter).and_then(|old| {
            self.filters.iter().position(|new| match (old, new) {
                (Filter::Tag(a), Filter::Tag(b)) => same(a, b),
                _ => old == new,
            })
        });
        self.filter = kept.unwrap_or(0);
    }

    /// Indices of the runs behind the rows on screen.
    fn visible(&self) -> Vec<usize> {
        let filter = self.filters.get(self.filter).unwrap_or(&Filter::All);
        (0..self.runs.len())
            .filter(|&i| match filter {
                Filter::All => true,
                Filter::Kind(kind) => self.runs[i].id.kind == *kind,
                Filter::Tag(tag) => self.runs[i].label.tags.iter().any(|t| same(t, tag)),
            })
            .collect()
    }

    fn entry(&self, id: Id) -> Option<&Entry> {
        self.runs.iter().find(|r| r.id == id)
    }

    pub fn page(&self) -> Page {
        let mut page = match &self.view {
            View::List => self.list(),
            View::Run { id, row, confirm } => match self.entry(*id) {
                Some(entry) => self.run(entry, *row, *confirm),
                None => self.list(),
            },
            View::Results(id, viewer) => {
                let title = self.entry(*id).map_or_else(String::new, title);
                let mut page = Page::reader(title, viewer.max(), viewer.line);
                if !viewer.page.details.is_empty() {
                    page.tabs = std::iter::once("Compare".into())
                        .chain(viewer.page.columns.iter().map(|c| c[0].clone()))
                        .collect();
                    page.tab = viewer.tab;
                }
                page.footer = if page.tabs.is_empty() {
                    "B  Back     ZL/ZR  Scroll faster"
                } else {
                    "B  Back     ZL/ZR  Scroll faster     L/R  Modes"
                }
                .into();
                page
            }
        };
        page.theme = self.theme;
        page.footer_swaps = self.swaps;
        if !self.message.is_empty() {
            page.footer = format!("B  Back       {}", self.message);
            page.footer_status = true;
        }
        page
    }

    fn list(&self) -> Page {
        let visible = self.visible();
        let mut rows: Vec<_> = visible
            .iter()
            .map(|&i| {
                let run = &self.runs[i];
                Row {
                    label: title(run),
                    detail: run
                        .problem()
                        .map_or_else(|| run.label.tags.join(", "), Into::into),
                    help: join([&date(run.id), &run.app, &run.detail]),
                    ..Default::default()
                }
            })
            .collect();
        if rows.is_empty() {
            let (label, help) = if self.job.is_some() && self.reading.is_none() {
                ("Reading saved runs…", "")
            } else if self.runs.is_empty() {
                (
                    "No saved runs yet",
                    "Open the stream menu, then Performance > Test my stream.",
                )
            } else {
                ("No runs match this filter", "")
            };
            rows.push(Row {
                label: label.into(),
                help: help.into(),
                disabled: true,
                ..Default::default()
            });
        }
        let mut page = Page::rows("Benchmarks", rows);
        page.selected = self.selected.min(page.rows.len() - 1);
        page.tabs = self
            .filters
            .iter()
            .map(|f| match f {
                Filter::All => "All runs".into(),
                Filter::Kind(Kind::Benchmark) => "Benchmarks".into(),
                Filter::Kind(Kind::Pacing) => "Comparisons".into(),
                Filter::Tag(tag) => tag.clone(),
            })
            .collect();
        page.tab = self.filter;
        page.sidebar_separator = (page.tabs.len() > 3).then_some(3);
        page.footer = "B  Back     A  Open     Left/Right  Filter     L/R  Sections".into();
        page
    }

    fn run(&self, run: &Entry, row: usize, confirm: bool) -> Page {
        let busy = self.opening == Some(run.id);
        let mut rows: Vec<_> = ACTIONS
            .iter()
            .enumerate()
            .map(|(i, label)| Row {
                label: (*label).into(),
                detail: match i {
                    0 if busy => "Opening…".into(),
                    1 => run.label.name.clone(),
                    2 => run.label.tags.join(", "),
                    _ => String::new(),
                },
                ..Default::default()
            })
            .collect();
        let size = |bytes: Option<u64>, extension: &str| {
            bytes.map(|n| match n {
                0 => format!("{extension} empty"),
                1..1024 => format!("{extension} {n} bytes"),
                _ => format!("{extension} {} KB", n / 1024),
            })
        };
        let files: Vec<_> = [size(run.json, "JSON"), size(run.csv, "CSV")]
            .into_iter()
            .flatten()
            .collect();
        for (label, detail) in [
            ("Recorded", date(run.id)),
            ("App", run.app.clone()),
            ("Stream", run.detail.clone()),
            ("Saved as", run.id.stem()),
            ("Files", files.join(", ")),
            ("Problem", run.problem().unwrap_or_default().into()),
        ] {
            if !detail.is_empty() {
                rows.push(Row {
                    label: label.into(),
                    detail,
                    disabled: true,
                    ..Default::default()
                });
            }
        }
        let mut page = Page::rows(title(run), rows);
        page.selected = row;
        page.footer = "B  Back     A  Select".into();
        if confirm {
            page.confirmation = Some(Confirmation {
                message: format!(
                    "Delete “{}”?\nRecorded {}.\nIts files cannot be recovered.",
                    title(run),
                    date(run.id)
                ),
                cancel: "Keep".into(),
                accept: "Delete".into(),
            });
        }
        page
    }

    /// Paint the results over the page that carries their scroll position.
    pub fn draw(&self, frame: &mut Frame, labels: &mut Labels, page: &Page) {
        let View::Results(_, viewer) = &self.view else {
            return;
        };
        let ink = Ink::new(self.theme);
        let area = viewer.area();
        // The rows underneath only provide scrolling.
        let left = if page.tabs.is_empty() { 40 } else { 426 };
        frame.fill_rect(
            [left, area.top, 1240 - left, area.bottom - area.top],
            ink.surface,
        );
        area.draw(frame, labels, ink, viewer.shown(), page.scrolled());
    }

    #[cfg(test)]
    pub fn drawn_over(&self) -> bool {
        matches!(self.view, View::Results(..))
    }

    /// The answer to a keyboard request. None leaves the label unchanged.
    pub fn text(&mut self, text: Option<String>) {
        let Some((edit, text)) = self.edit.take().zip(text) else {
            return;
        };
        let View::Run { id, .. } = self.view else {
            return;
        };
        let Some(run) = self.runs.iter_mut().find(|r| r.id == id) else {
            return;
        };
        let mut label: Label = run.label.clone();
        match edit {
            Edit::Name => label.name = library::name(&text),
            Edit::Tags => label.tags = library::tags(&text),
        }
        match library::label(&self.dir, id, label.clone()) {
            Ok(()) => {
                // Tags add and remove filters. Return to a list that has this run.
                if run.label.tags != label.tags {
                    self.filter = 0;
                    self.selected = self.runs.iter().position(|r| r.id == id).unwrap_or(0);
                }
                if let Some(run) = self.runs.iter_mut().find(|r| r.id == id) {
                    run.label = label;
                }
                self.rebuild_filters();
                self.message = "Saved".into();
            }
            Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                self.message =
                    "A newer version saved the names and tags. Update to edit them.".into()
            }
            Err(e) if e.kind() == io::ErrorKind::FileTooLarge => {
                self.message = "Too many names and tags are saved. Remove some first.".into()
            }
            Err(_) => self.message = "Could not save. Check the free space on the SD card.".into(),
        }
    }

    pub fn input(&mut self, action: Action) -> Option<Request> {
        self.message.clear();
        if let View::Results(..) = self.view {
            self.results(action);
            return None;
        }
        if let View::Run { .. } = self.view {
            return self.run_input(action);
        }
        match action {
            Action::Back => return Some(Request::Close),
            Action::Tab(i) => self.select_filter(i),
            Action::Focus(i) => self.selected = i,
            Action::Activate(i) => {
                self.selected = i;
                if let Some(&run) = self.visible().get(i) {
                    self.view = View::Run {
                        id: self.runs[run].id,
                        row: 0,
                        confirm: false,
                    };
                }
            }
            Action::Buttons(keys) if keys & (B | PLUS) != 0 => return Some(Request::Close),
            Action::Buttons(keys) if keys & (L | R) != 0 => {
                return Some(Request::Section {
                    next: keys & R != 0,
                })
            }
            Action::Buttons(keys) if keys & (LEFT_KEYS | RIGHT_KEYS) != 0 => {
                let count = self.filters.len();
                let step = if keys & LEFT_KEYS != 0 { count - 1 } else { 1 };
                self.select_filter((self.filter + step) % count);
            }
            Action::Buttons(keys) => return self.forward(keys),
            _ => (),
        }
        None
    }

    /// Resolve navigation keys against the page on screen.
    fn forward(&mut self, keys: u64) -> Option<Request> {
        let action = self.page().buttons(keys)?;
        if matches!(action, Action::Buttons(_)) {
            return None;
        }
        self.input(action)
    }

    fn select_filter(&mut self, filter: usize) {
        if filter < self.filters.len() && filter != self.filter {
            self.filter = filter;
            self.selected = 0;
        }
    }

    fn run_input(&mut self, action: Action) -> Option<Request> {
        let View::Run {
            id,
            ref mut row,
            ref mut confirm,
        } = self.view
        else {
            return None;
        };
        if *confirm {
            match action {
                Action::Confirm => self.delete(id),
                Action::Back => *confirm = false,
                Action::Buttons(keys) if keys & (B | PLUS) != 0 => *confirm = false,
                Action::Buttons(A) => self.delete(id),
                _ => (),
            }
            return None;
        }
        match action {
            Action::Back => {
                self.opening = None;
                self.view = View::List;
            }
            Action::Buttons(keys) if keys & (B | PLUS) != 0 => return self.input(Action::Back),
            Action::Buttons(keys) => return self.forward(keys),
            Action::Focus(i) => *row = i,
            // Leave a run alone while it opens.
            Action::Activate(i) if self.opening != Some(id) => {
                *row = i;
                let run = self.entry(id)?.clone();
                match i {
                    0 => {
                        self.opening = Some(id);
                        if self.job.is_none() {
                            self.start_reading(id);
                        }
                    }
                    1 => {
                        self.edit = Some(Edit::Name);
                        return Some(Request::Keyboard {
                            title: "Name this run (blank removes the name)".into(),
                            initial: run.label.name,
                        });
                    }
                    2 => {
                        self.edit = Some(Edit::Tags);
                        return Some(Request::Keyboard {
                            title: "Tags, separated by commas".into(),
                            initial: run.label.tags.join(", "),
                        });
                    }
                    // The card may refuse to delete an open file.
                    3 if self.reading == Some(id) => {
                        self.message = "Still closing this file. Try again in a moment.".into();
                    }
                    3 => {
                        if let View::Run { confirm, .. } = &mut self.view {
                            *confirm = true;
                        }
                    }
                    _ => (),
                }
            }
            _ => (),
        }
        None
    }

    fn delete(&mut self, id: Id) {
        if library::delete(&self.dir, id).is_err() {
            if let View::Run { confirm, .. } = &mut self.view {
                *confirm = false;
            }
            self.message = "Could not delete every file of this run. Try again.".into();
            return;
        }
        self.runs.retain(|r| r.id != id);
        self.rebuild_filters();
        if self.visible().is_empty() {
            self.filter = 0;
        }
        self.selected = self.selected.min(self.visible().len().saturating_sub(1));
        self.view = View::List;
        self.message = "Run deleted".into();
    }

    fn results(&mut self, action: Action) {
        let View::Results(id, viewer) = &mut self.view else {
            return;
        };
        let last = viewer.max().div_ceil(artemis_display::LIST_PITCH);
        let tabs = viewer.page.details.len() + 1;
        match action {
            Action::Back => {
                self.view = View::Run {
                    id: *id,
                    row: 0,
                    confirm: false,
                }
            }
            Action::Buttons(keys) if keys & (B | PLUS) != 0 => self.results(Action::Back),
            Action::Buttons(keys) if keys & L != 0 => viewer.select((viewer.tab + tabs - 1) % tabs),
            Action::Buttons(keys) if keys & R != 0 => viewer.select((viewer.tab + 1) % tabs),
            Action::Buttons(keys) if keys & ZL != 0 => {
                viewer.line = viewer.line.saturating_sub(JUMP)
            }
            Action::Buttons(keys) if keys & ZR != 0 => viewer.line = (viewer.line + JUMP).min(last),
            Action::Buttons(keys) => {
                let up = keys & (UP | UP << 4 | UP << 8) != 0;
                if up {
                    viewer.line = viewer.line.saturating_sub(1);
                } else if keys & (DOWN | DOWN << 4 | DOWN << 8) != 0 {
                    viewer.line = (viewer.line + 1).min(last);
                }
            }
            Action::Tab(i) => viewer.select(i),
            // A swipe settled. Rows of the reader are lines of the sheet.
            Action::Focus(i) => {
                viewer.line = i.saturating_sub(artemis_display::LIST_SLOTS - 1).min(last)
            }
            _ => (),
        }
    }
}

fn filters(runs: &[Entry]) -> Vec<Filter> {
    // The newest run decides how a tag is written.
    let mut tags = BTreeMap::new();
    for tag in runs.iter().flat_map(|r| &r.label.tags) {
        tags.entry(tag.to_lowercase())
            .or_insert_with(|| tag.clone());
    }
    [
        Filter::All,
        Filter::Kind(Kind::Benchmark),
        Filter::Kind(Kind::Pacing),
    ]
    .into_iter()
    .chain(tags.into_values().map(Filter::Tag))
    .collect()
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn title(run: &Entry) -> String {
    if !run.label.name.is_empty() {
        return run.label.name.clone();
    }
    match run.id.kind {
        Kind::Benchmark => "Benchmark".into(),
        Kind::Pacing => "Pacing comparison".into(),
    }
}

fn date(id: Id) -> String {
    artemis_benchmark::utc_time(id.seconds())
}

fn join(parts: [&str; 3]) -> String {
    parts
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("  ·  ")
}
