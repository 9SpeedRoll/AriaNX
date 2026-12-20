use crate::Host;
use artemis_host::App;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

pub const PAGE_SIZE: usize = 25;

#[derive(Debug)]
pub struct AppPage<'a> {
    pub visible: Vec<&'a App>,
    pub running: Option<&'a App>,
    pub total: usize,
    pub next_limit: usize,
}

impl AppPage<'_> {
    pub fn has_more(&self) -> bool {
        self.visible.len() < self.total
    }
}

// AppLibraryPaging.hpp and AppListView use byte-wise std::isspace in
// the C locale. This includes vertical tab and leaves UTF-8 spaces intact.
fn app_space(c: char) -> bool {
    matches!(c, ' ' | '\t'..='\r')
}

pub fn trim_app_search(query: &str) -> &str {
    query.trim_matches(app_space)
}

/// Build the visible prefix of the current search. Apollo keeps host order.
/// Deduplication picks the running ID, then a favorite, then the first match.
pub fn app_page<'a>(
    apps: &'a [App],
    host: &Host,
    current_game: i32,
    apollo: bool,
    query: &str,
    limit: usize,
) -> AppPage<'a> {
    let needle = trim_app_search(query).to_ascii_lowercase();
    let favorites: HashSet<i32> = host.favorites.iter().map(|f| f.id).collect();
    let priority = |app: &App| (app.id == current_game, favorites.contains(&app.id));
    let running = apps
        .iter()
        .find(|app| current_game != 0 && app.id == current_game);
    let mut matches: Vec<_> = apps
        .iter()
        .filter(|app| needle.is_empty() || app.name.to_ascii_lowercase().contains(&needle))
        .collect();
    if !apollo {
        matches.sort_by_key(|app| Reverse(priority(app)));
    }
    let mut indexes: HashMap<String, usize> = HashMap::new();
    let mut visible: Vec<&App> = Vec::new();
    for app in matches {
        let mut key = app
            .name
            .split(app_space)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
            .to_ascii_lowercase();
        if key.is_empty() {
            key = format!("#{}", app.id);
        }
        if let Some(&index) = indexes.get(&key) {
            if priority(app) > priority(visible[index]) {
                visible[index] = app;
            }
        } else {
            indexes.insert(key, visible.len());
            visible.push(app);
        }
    }
    let total = visible.len();
    visible.truncate(if limit == 0 { PAGE_SIZE } else { limit });
    let next_limit = (visible.len() + PAGE_SIZE).min(total);
    AppPage {
        visible,
        running,
        total,
        next_limit,
    }
}
