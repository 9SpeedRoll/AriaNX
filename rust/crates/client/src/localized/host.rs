use super::{hints, translate, Catalog, Page};
use artemis_host_ui::{Browser, Model, Page as Section};

fn profile_selected(b: &Browser, m: Model<'_>) -> bool {
    m.hosts
        .list()
        .get(b.host_index())
        .and_then(|host| m.selected_profile(host))
        .is_some()
}

fn confirm(c: &Catalog, s: &str) -> String {
    let mut lines = s.split('\n');
    let first = lines.next().unwrap_or("");
    let mut out = c.frontend(first).to_owned();
    let second_is_text = matches!(
        first,
        "Pair again with this host?" | "Delete this saved host"
    );
    for (i, line) in lines.enumerate() {
        out.push('\n');
        // The middle line of launch, quit, shortcut and profile prompts
        // is supplied by a host or user and can itself look like a UI label.
        out.push_str(if i == 0 && !second_is_text {
            line
        } else {
            c.frontend(line)
        });
    }
    out
}

fn search_title(c: &Catalog, b: &Browser, page: &mut Page) {
    let empty = "  /  No matching apps";
    let no_results = page.rows.len() <= 1 && page.title.ends_with(empty);
    let mut title = page.title.as_str();
    if no_results {
        title = &title[..title.len() - empty.len()]
    }
    let mut out = title.to_owned();
    if !b.query().is_empty() {
        // Match the exact sanitized suffix emitted by Browser::display.
        let query: String = b
            .query()
            .chars()
            .filter(|ch| {
                !ch.is_control() && !matches!(ch,'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
            })
            .take(64)
            .collect();
        if let Some(prefix) = title.strip_suffix(&format!("  /  Search  {query}")) {
            out = format!("{prefix}  /  {}  {query}", c.frontend("Search"))
        }
    }
    if no_results {
        out.push_str("  /  ");
        out.push_str(c.frontend("No matching apps"))
    }
    page.title = out
}

/// Call immediately after Browser::display, using the same model.
pub fn host(c: &Catalog, b: &Browser, m: Model<'_>, page: &mut Page) {
    if c.code() == "en-US" {
        return;
    }
    for (index, tab) in page.tabs.iter_mut().enumerate() {
        if !b.host_name_tab(index) {
            translate(c, tab)
        }
    }
    page.footer = if let Some(message) = page.footer.strip_prefix("B  Back       ") {
        let message = if message == "Another app is running. Press \u{e0f0} to quit it first." {
            replace_minus_glyph(&status(
                c,
                "Another app is running. Press - to quit it first.",
            ))
        } else {
            status(c, message)
        };
        format!("B  {}       {message}", c.frontend("Back"))
    } else if let Some(task) = page.footer.strip_prefix("B  Cancel       ") {
        format!("B  {}       {}", c.frontend("Cancel"), cancel_task(c, task))
    } else {
        hints(c, &page.footer)
    };
    if let Some(dialog) = &mut page.confirmation {
        dialog.message = confirm(c, &dialog.message);
        dialog.cancel = hints(c, &dialog.cancel);
        dialog.accept = hints(c, &dialog.accept);
    }
    if b.web_config().is_some() {
        translate(c, &mut page.title);
        if let Some(open) = page.rows.first_mut() {
            translate(c, &mut open.label)
        }
        return;
    }
    match b.page() {
        Section::Hosts | Section::Discovery | Section::Favorites => {
            if matches!(b.page(), Section::Discovery | Section::Favorites) {
                translate(c, &mut page.title)
            }
            for row in page.rows.iter_mut().take(b.add_controls()) {
                translate(c, &mut row.label);
                translate(c, &mut row.detail);
            }
            if let [row] = page.rows.as_mut_slice() {
                if row.disabled {
                    translate(c, &mut row.label)
                }
            }
        }
        Section::ImportSettings => translate(c, &mut page.title),
        Section::Applications => {
            search_title(c, b, page);
            let apps = b.grid_apps(m);
            if apps.len() != page.rows.len() {
                return;
            }
            for (i, (app, row)) in apps.iter().zip(&mut page.rows).enumerate() {
                if app.is_some() {
                    continue;
                }
                if i == 0 {
                    if let Some(name) = row.label.strip_prefix("Profile  ") {
                        let name = if profile_selected(b, m) {
                            name
                        } else {
                            c.frontend(name)
                        };
                        row.label = format!("{}  {name}", c.frontend("Profile"));
                    }
                } else {
                    translate(c, &mut row.label)
                }
            }
        }
        Section::HostOptions | Section::HostSettings => {
            for row in &mut page.rows {
                if row.label == "Connect" || row.label.starts_with("Connect  ·  ") {
                    // The detail is the active address. Never translate host data.
                    row.label = row
                        .label
                        .split("  /  ")
                        .map(|label| c.frontend(label))
                        .collect::<Vec<_>>()
                        .join("  /  ");
                    continue;
                }
                if row.label != "Stream profile" || !profile_selected(b, m) {
                    translate(c, &mut row.detail);
                }
                translate(c, &mut row.label);
            }
        }
    }
}

fn replace_minus_glyph(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len() + 2);
    for (i, ch) in text.char_indices() {
        if ch == '-'
            && !(i > 0
                && bytes[i - 1].is_ascii_alphanumeric()
                && bytes.get(i + 1).is_some_and(u8::is_ascii_alphanumeric))
        {
            out.push('\u{e0f0}');
        } else {
            out.push(ch);
        }
    }
    out
}

fn cancel_task(c: &Catalog, task: &str) -> String {
    if let Some(host) = task
        .strip_prefix("Connecting to ")
        .and_then(|s| s.strip_suffix("..."))
        .filter(|s| !s.is_empty())
    {
        return c
            .frontend("Connecting to {host}...")
            .replace("{host}", host);
    }
    if let Some(progress) = task.strip_prefix("Checking connection... ").filter(|rest| {
        rest.split_once(" / ").is_some_and(|(a, b)| {
            !a.is_empty()
                && !b.is_empty()
                && a.len() <= 2
                && b.len() <= 2
                && a.bytes().all(|ch| ch.is_ascii_digit())
                && b.bytes().all(|ch| ch.is_ascii_digit())
        })
    }) {
        return format!("{} {progress}", c.frontend("Checking connection..."));
    }
    if let Some(text) = task.strip_prefix("Y  Retry       ") {
        return format!("Y  {}       {}", c.frontend("Retry"), c.frontend(text));
    }
    if matches!(
        task,
        "Checking host..."
            | "Checking connection..."
            | "Testing download speed..."
            | "Verifying host certificate..."
            | "Discovering hosts..."
            | "Sending wake packets..."
            | "Loading applications..."
            | "Testing address..."
            | "Waiting for remote access..."
            | "Waiting for Wi-Fi..."
            | "Waiting for VPN..."
            | "Waiting for Aria Link..."
            | "Host unavailable. Retrying..."
    ) {
        return c.frontend(task).to_owned();
    }
    task.to_owned()
}

/// Format only known app-owned status templates. Unknown errors may include host text.
pub fn status(c: &Catalog, message: &str) -> String {
    if c.code() == "en-US" {
        return message.into();
    }
    if let Some(prefix) = message.strip_suffix("    B  Cancel") {
        let translated = if let Some(pin) = prefix
            .strip_prefix("Enter ")
            .and_then(|s| s.strip_suffix(" on the host."))
            .filter(|s| s.len() == 4 && s.bytes().all(|b| b.is_ascii_digit()))
        {
            let text = format!(
                "{}{pin}{}",
                c.get("add_host/pair_prefix"),
                c.get("add_host/pair_postfix")
            );
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        } else {
            let translated = cancel_task(c, prefix);
            if translated == prefix && c.frontend(prefix) == prefix {
                return message.into();
            }
            translated
        };
        return format!("{translated}    B  {}", c.frontend("Cancel"));
    }
    if let Some(mbps) = message
        .strip_prefix("Next stream: ")
        .and_then(|s| s.strip_suffix(" Mbps (saved settings unchanged)"))
    {
        return format!(
            "{}: {mbps} Mbps ({})",
            c.frontend("Next stream"),
            c.frontend("Saved settings stay unchanged")
        );
    }
    match message {
        "Favorite unavailable or host busy. Check Applications."
        | "Pair this host before launching a favorite."
        | "Host, app or profile changed. Please choose again."
        | "Another app is running. Press - to quit it first."
        | "Invalid application ID."
        | "Wake-on-LAN needs a valid MAC or override."
        | "Invalid web configuration address."
        | "Add the PC's network address to open its web page."
        | "Host no longer available."
        | "Sending wake packets..."
        | "Enter a host IP in the selected subnet"
        | "Pair at the saved address before adding an alternate"
        | "Cancelling..."
        | "Saved host"
        | "Host offline"
        | "Pairing required"
        | "Could not verify host"
        | "Ready"
        | "Connection closed."
        | "No running app."
        | "Select a profile first."
        | "Scan the code with your phone" => c.frontend(message).into(),
        _ => message.into(),
    }
}

// Keep the existing fixed-width console's marker, title, app ordering and QR
// escape sequences. Only the controller-generated parts of a line are labels.
fn console_row(
    c: &Catalog,
    line: &str,
    section: Section,
    profile: bool,
    app: bool,
    running: bool,
) -> String {
    if matches!(
        section,
        Section::Hosts | Section::Discovery | Section::Favorites
    ) {
        return line.into();
    }
    let (mark, body) = line.split_at(2);
    let label = if app {
        if !running {
            return line.into();
        }
        let (star, text) = body.strip_prefix("* ").map_or(("", body), |s| ("* ", s));
        if let Some(name) = text.strip_prefix("[Resume] ") {
            format!("{star}[{}] {name}", c.frontend("Resume"))
        } else {
            return line.into();
        }
    } else if let Some(name) = body.strip_prefix("Stream profile  ") {
        format!(
            "{}  {}",
            c.frontend("Stream profile"),
            if profile { name } else { c.frontend(name) }
        )
    } else if let Some(count) = body.strip_prefix("Load more apps  ") {
        format!("{}  {count}", c.frontend("Load more apps"))
    } else if matches!(section, Section::HostOptions | Section::HostSettings) {
        body.split("  /  ")
            .map(|s| c.frontend(s))
            .collect::<Vec<_>>()
            .join("  /  ")
    } else {
        return line.into();
    };
    format!("{mark}{label}")
}

/// Localize Browser::render and Browser::render_console without replacing host
/// data. For a single-byte libnx console select ASCII fallback. Desktop output
/// keeps Unicode labels. The caller owns any separate connection status.
pub fn host_console(c: &Catalog, b: &Browser, m: Model<'_>, ansi: bool) -> String {
    let raw = if ansi {
        b.render_console(m)
    } else {
        b.render(m)
    };
    if c.code() == "en-US" {
        return raw;
    }
    let mut out = String::with_capacity(raw.len());
    let mut write = |original: &str, localized: String| {
        if ansi {
            out.push_str(&super::console_line(&localized, original))
        } else {
            out.push_str(&localized)
        }
        out.push('\n')
    };
    if b.web_config().is_some() {
        let Some((title, qr)) = raw.split_once('\n') else {
            return raw;
        };
        let clear = if ansi { "\x1b[2J\x1b[H" } else { "" };
        write(
            title,
            format!("{clear}{}", hints(c, title.trim_start_matches(clear))),
        );
        out.push_str(qr);
        return out;
    }
    let page = b.display(m, "");
    let section = b.page();
    let indexed = b.grid_apps(m);
    let mut index = page.selected.saturating_sub(12);
    let mut in_rows = false;
    let mut in_footer = false;
    let mut lines = raw.split_terminator('\n');
    if let Some(title) = lines.next() {
        write(title, title.into())
    }
    if !matches!(
        section,
        Section::Hosts | Section::Discovery | Section::Favorites
    ) && m.hosts.list().get(b.host_index()).is_some()
    {
        if let Some(name) = lines.next() {
            write(name, name.into())
        }
    }
    if let Some(dialog) = page.confirmation {
        let text = confirm(c, &dialog.message).replace('\n', " ");
        for line in lines {
            let translated = if line == "A Confirm    B Cancel" {
                hints(c, line)
            } else if line.is_empty() {
                String::new()
            } else {
                text.clone()
            };
            write(line, translated);
        }
        return out;
    }
    for line in lines {
        let value = if line.starts_with("> ") || line.starts_with("  ") {
            let app = indexed.get(index).copied().flatten();
            let running = app.is_some_and(|a| m.apps.is_some_and(|s| s.info.current_game == a.id));
            index += 1;
            console_row(
                c,
                line,
                section,
                profile_selected(b, m),
                app.is_some(),
                running,
            )
        } else if !in_rows && !line.is_empty() {
            in_rows = true;
            match section {
                Section::Applications => format!(
                    "[{}]    {}",
                    c.frontend("Applications"),
                    c.frontend("Host settings")
                ),
                Section::HostSettings => format!(
                    " {}    [{}]",
                    c.frontend("Applications"),
                    c.frontend("Host settings")
                ),
                _ => c.frontend(line).into(),
            }
        } else if line.starts_with("Search  ") || line.starts_with("Running  ") {
            let (key, text) = line.split_once("  ").unwrap();
            format!("{}  {text}", c.frontend(key))
        } else if line.starts_with("A ")
            || line.starts_with("- ")
            || line.starts_with("R ")
            || line.starts_with("ZR ")
        {
            in_footer = true;
            hints(c, line)
        } else if in_footer || line.is_empty() {
            status(c, line)
        } else {
            c.frontend(line).into()
        };
        write(line, value)
    }
    out
}
