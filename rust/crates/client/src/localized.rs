//! Translate freshly built pages once, before presentation. The controller and
//! the displayed page must come from the same snapshot. Never translate model data.
//!
//! The host browser and stream menu share a single cached catalog for the UI.
//! Text output uses Unicode on desktop and the single-byte fallback on libnx.
use artemis_display::Page;
pub use artemis_locale::Catalog;
use artemis_overlay::{Overlay, Page as OverlayPage};
#[cfg(not(target_os = "horizon"))]
pub type SharedCatalog = std::rc::Rc<Catalog>;
#[cfg(target_os = "horizon")]
pub type SharedCatalog = std::sync::Arc<Catalog>;

mod host;
pub use host::{host, host_console, status};
#[cfg(test)]
mod tests;

struct Cached {
    preference: &'static str,
    system: String,
    catalog: Option<SharedCatalog>,
}

/// Cache only app resources. Never keep page, host, or keyboard data here.
/// Returning None on malformed embedded resources leaves English UI intact.
pub fn catalog(preference: &str, system: &str) -> Option<SharedCatalog> {
    let preference = artemis_locale::normalize_app_locale(preference);
    let system = if preference == "auto" { system } else { "" };
    let lookup = |last: &mut Option<Cached>| {
        if let Some(entry) = last {
            if entry.preference == preference && entry.system == system {
                return entry.catalog.clone();
            }
        }
        let catalog = Catalog::new(preference, system)
            .ok()
            .map(SharedCatalog::new);
        *last = Some(Cached {
            preference,
            system: system.into(),
            catalog: catalog.clone(),
        });
        catalog
    };
    #[cfg(target_os = "horizon")]
    {
        // Avoid consuming a libnx TLS key for the single Switch UI.
        static LAST: std::sync::Mutex<Option<Cached>> = std::sync::Mutex::new(None);
        lookup(&mut LAST.lock().unwrap())
    }
    #[cfg(not(target_os = "horizon"))]
    {
        use std::cell::RefCell;
        thread_local! { static LAST: RefCell<Option<Cached>> = const { RefCell::new(None) }; }
        LAST.with_borrow_mut(lookup)
    }
}

fn translate(c: &Catalog, text: &mut String) {
    let value = c.frontend(text);
    if value != text {
        *text = value.to_owned()
    }
}

// Preserve every physical button caption, including A/B and X/Y swaps, and
// the original spacing. Only use on fixed UI hints, never on user content.
pub(crate) fn hints(c: &Catalog, s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut rest = s;
    while !rest.is_empty() {
        let (part, tail) = rest.split_at(rest.find("  ").unwrap_or(rest.len()));
        if let Some((key, label)) = part.split_once(' ').filter(|(k, _)| {
            matches!(
                *k,
                "A" | "B"
                    | "X"
                    | "Y"
                    | "L"
                    | "R"
                    | "ZL"
                    | "ZR"
                    | "+"
                    | "-"
                    | "L/R"
                    | "R3"
                    | "Left/Right"
            )
        }) {
            result.push_str(key);
            result.push(' ');
            result.push_str(if key == "+" && label == "Language" {
                c.get("settings/select_language")
            } else {
                c.frontend(label)
            });
        } else {
            result.push_str(c.frontend(part))
        }
        rest = tail.trim_start_matches(' ');
        result.push_str(&tail[..tail.len() - rest.len()]);
    }
    result
}

/// The settings menu already resolves Label::Key using its own catalog.
/// Only global forms have tabs. Picker rows and profile names are arbitrary.
pub fn settings(c: &Catalog, page: &mut Page) {
    if c.code() == "en-US" {
        return;
    }
    if page.tabs.is_empty() {
        if let [row] = page.rows.as_mut_slice() {
            if row.disabled && row.label == "No matching files" {
                translate(c, &mut row.label)
            }
        }
        return;
    }
    for tab in &mut page.tabs {
        translate(c, tab)
    }
    page.title = page
        .title
        .split(" / ")
        .map(|s| c.frontend(s))
        .collect::<Vec<_>>()
        .join(" / ");
    for row in &mut page.rows {
        translate(c, &mut row.label);
    }
}

/// Apply to View::page output. Respect dynamic command names, advertised
/// command details, input symbols, bindings, clipboard contents and metrics.
pub fn overlay(c: &Catalog, model: &Overlay, page: &mut Page) {
    use artemis_overlay::Action;
    use OverlayPage::*;
    if c.code() == "en-US" {
        return;
    }
    let kind = model.page();
    let auxiliary = matches!(
        page.title.as_str(),
        "Button binding" | "Connected controllers"
    );
    if kind == Keyboard && page.title == "Keyboard language" {
        // KeyboardView::createLocaleSelectorButton uses this heading and
        // keeps the keyboard locales in their own languages.
        page.title = c.get("settings/select_language").into();
    } else {
        translate(c, &mut page.title);
    }
    page.footer = hints(c, &page.footer);
    for tab in &mut page.tabs {
        translate(c, tab);
    }
    if auxiliary {
        if let Some(first) = page.rows.first_mut() {
            translate(c, &mut first.label)
        }
        return;
    }
    if kind == Keyboard {
        return;
    }
    let commands = (kind == Commands).then(|| model.rows());

    for (i, row) in page.rows.iter_mut().enumerate() {
        let action = commands
            .as_ref()
            .and_then(|rows| rows.get(i))
            .map(|r| r.action);
        match kind {
            Commands if !matches!(action, Some(Action::Back | Action::Info)) => continue,
            Performance
                if model
                    .platform
                    .iter()
                    .any(|(title, value)| *title == row.label && *value == row.detail) =>
            {
                continue
            }
            Mouse => {
                row.label = hints(c, &row.label);
                continue;
            }
            _ => (),
        }
        if kind == Performance && row.label.starts_with("Delay recovery · Cooldown ") {
            if let Some(s) = model.recovery_cooldown {
                row.label = format!(
                    "{} · {} {}:{:02}",
                    c.frontend("Delay recovery"),
                    c.frontend("Cooldown"),
                    s / 60,
                    s % 60
                );
            }
        } else {
            translate(c, &mut row.label);
        }
        match kind {
            Performance | Options if row.detail == "Reduce GPU delay" => {
                translate(c, &mut row.detail)
            }
            Performance if row.detail.contains(" · Skipped ") => {
                if let Some((status, count)) = row.detail.split_once(" · Skipped ") {
                    row.detail =
                        format!("{} · {} {count}", c.frontend(status), c.frontend("Skipped"));
                }
            }
            Performance | Benchmark
                if matches!(
                    row.detail.as_str(),
                    "Ready"
                        | "Saving..."
                        | "Saved"
                        | "Save failed"
                        | "On"
                        | "Off"
                        | "Simple"
                        | "Detailed"
                        | "Watching"
                        | "Checking"
                        | "Delay detected"
                        | "Delay cleared"
                        | "Waiting to retry"
                        | "Unavailable"
                ) =>
            {
                translate(c, &mut row.detail)
            }
            Performance | Benchmark | Diagnostics | Keyboard => (),
            _ => translate(c, &mut row.detail),
        }
    }
}

/// Call only on keyboard headers supplied by the application, never the
/// initial value or typed response.
pub fn keyboard<'a>(c: &'a Catalog, title: &'a str) -> &'a str {
    c.frontend(title)
}

/// For the settings menu console, pass Menu::render output from the same
/// snapshot as the *untranslated* display page. Keep every value and marker.
/// The console adapter may request single-byte output for libnx.
pub fn settings_console(c: &Catalog, page: &Page, text: &str, ascii: bool) -> String {
    let mut out = String::new();
    for (index, line) in text.split('\n').enumerate() {
        if index != 0 {
            out.push('\n')
        }
        let mut value = line.to_string();
        if !page.tabs.is_empty() && c.code() != "en-US" {
            if index == 0 {
                if let Some(suffix) = line.strip_prefix(&page.title) {
                    let title = page
                        .title
                        .split(" / ")
                        .map(|s| c.frontend(s))
                        .collect::<Vec<_>>()
                        .join(" / ");
                    value = format!("{title}{suffix}");
                }
            } else if line.starts_with("> ") || line.starts_with("- ") || line.starts_with("  ") {
                let (marker, body) = line.split_at(2);
                let (label, detail) = body
                    .split_once("  ")
                    .map_or((body, ""), |(l, _)| (l, &body[l.len()..]));
                if page.rows.iter().any(|r| r.label == label) {
                    value = format!("{marker}{}{detail}", c.frontend(label));
                }
            }
        }
        if ascii {
            out.push_str(&console_line(&value, line));
        } else {
            out.push_str(&value)
        }
    }
    out
}

/// Console::render appends this separately, after the browser output.
pub fn console_status(c: &Catalog, message: &str, ascii: bool) -> String {
    let value = status(c, message);
    if ascii {
        console_line(&value, message)
    } else {
        value
    }
}

pub(crate) fn console_line(value: &str, original: &str) -> String {
    // The Switch fallback console renders single-byte glyphs. A translation
    // that doesn't fit must never displace the next line or hide a hotkey.
    let latin = |text: &str| -> String {
        text.chars()
            .map(|c| match c {
                'á' | 'à' | 'â' | 'ä' | 'ã' => 'a',
                'é' | 'è' | 'ê' | 'ë' => 'e',
                'í' | 'ì' | 'î' | 'ï' => 'i',
                'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
                'ú' | 'ù' | 'û' | 'ü' => 'u',
                'ç' => 'c',
                'ñ' => 'n',
                'É' | 'È' | 'Ê' => 'E',
                'À' | 'Á' | 'Ä' => 'A',
                'Ü' => 'U',
                'Ö' => 'O',
                '’' => '\'',
                '–' | '—' => '-',
                '…' => '.',
                _ => c,
            })
            .collect()
    };
    let rendered = latin(value);
    if rendered.is_ascii() && rendered.len() <= 78 {
        return rendered;
    }
    latin(original)
        .chars()
        .map(|c| if c.is_ascii() { c } else { '?' })
        .take(78)
        .collect()
}
