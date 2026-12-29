//! Connection test result view and one-stream bitrate override state.
//! Adapted 2026-12-29 from Nightjar's connection test UX by
//! [RamazanKara and contributors](https://github.com/RamazanKara/Rubylight/tree/09df3ada24c59e27f9145ff9bde4abdbea6f6c7d)
//! (GPL-3.0-only).
use crate::control::{ConnectionTestProgress, ConnectionTestResult, ConnectionTestStage};
use crate::localized::Catalog;
use artemis_display::{Action as TouchAction, Page, Row};
use artemis_host::{
    connection_test::{
        format_kbps_as_mbps, format_mbps, format_ms, format_percent, BandwidthOutcome, UNAVAILABLE,
    },
    Route,
};
use artemis_host_ui::keys::{A, B, DOWN, UP};

pub(super) struct ConnectionTestOutcome {
    pub(super) host_index: usize,
    pub(super) credential_id: String,
    pub(super) address: String,
    pub(super) stream_address: String,
    pub(super) route: Route,
    pub(super) profile_key: String,
    pub(super) profile_id: String,
    pub(super) result: ConnectionTestResult,
}

/// One-stream in-memory bitrate override applied only on an explicit matching
/// launch. Never persisted to `settings.json`, `profile.json`, or `LiveSettings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BitrateOverride {
    pub(super) credential_id: String,
    pub(super) address: String,
    pub(super) stream_address: String,
    pub(super) route: Route,
    pub(super) profile_key: String,
    pub(super) profile_id: String,
    pub(super) configured_kbps: u32,
    pub(super) suggested_kbps: u32,
}

pub(super) struct LaunchBinding<'a> {
    pub(super) credential_id: &'a str,
    pub(super) address: &'a str,
    pub(super) stream_address: &'a str,
    pub(super) route: Route,
    pub(super) profile_key: &'a str,
    pub(super) profile_id: &'a str,
    pub(super) configured_kbps: u32,
}

impl BitrateOverride {
    pub(super) fn matches(&self, target: &LaunchBinding<'_>) -> bool {
        self.credential_id == target.credential_id
            && self.address == target.address
            && self.stream_address == target.stream_address
            && self.route == target.route
            && self.profile_key == target.profile_key
            && self.profile_id == target.profile_id
            && self.configured_kbps == target.configured_kbps
            && self.suggested_kbps > 0
            && self.suggested_kbps < target.configured_kbps
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ScreenEffect {
    Back,
    Retest,
    Apply(BitrateOverride),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Apply,
    Retest,
    Back,
}

pub(super) struct ConnectionTestScreen {
    outcome: ConnectionTestOutcome,
    host_name: String,
    selected: usize,
}

fn clean_host(value: &str, limit: usize) -> String {
    value
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(limit)
        .collect()
}

fn tr<'a>(catalog: Option<&'a Catalog>, english: &'a str) -> &'a str {
    catalog.map_or(english, |c| c.frontend(english))
}

pub(super) fn progress_message(progress: &ConnectionTestProgress) -> String {
    match progress.stage() {
        ConnectionTestStage::Starting => "Checking connection...    B  Cancel".into(),
        ConnectionTestStage::Latency { current, total } => {
            format!("Checking connection... {current} / {total}    B  Cancel")
        }
        ConnectionTestStage::Download => "Testing download speed...    B  Cancel".into(),
    }
}

impl ConnectionTestScreen {
    pub(super) fn new(outcome: ConnectionTestOutcome, host_name: String) -> Self {
        Self {
            outcome,
            host_name: clean_host(&host_name, 64),
            selected: 0,
        }
    }

    pub(super) fn host_index(&self) -> usize {
        self.outcome.host_index
    }

    fn choices(&self) -> Vec<Choice> {
        let mut choices = Vec::with_capacity(3);
        if self.can_apply() {
            choices.push(Choice::Apply);
        }
        choices.push(Choice::Retest);
        choices.push(Choice::Back);
        choices
    }

    fn can_apply(&self) -> bool {
        self.outcome
            .result
            .recommendation
            .is_some_and(|rec| rec.is_lower())
    }

    fn apply_override(&self) -> Option<BitrateOverride> {
        let rec = self
            .outcome
            .result
            .recommendation
            .filter(|r| r.is_lower())?;
        Some(BitrateOverride {
            credential_id: self.outcome.credential_id.clone(),
            address: self.outcome.address.clone(),
            stream_address: self.outcome.stream_address.clone(),
            route: self.outcome.route,
            profile_key: self.outcome.profile_key.clone(),
            profile_id: self.outcome.profile_id.clone(),
            configured_kbps: rec.configured_kbps,
            suggested_kbps: rec.suggested_kbps,
        })
    }

    fn status_note(&self) -> &'static str {
        match self.outcome.result.bandwidth {
            BandwidthOutcome::Measured {
                short_sample: true, ..
            } => "Short sample; bitrate unchanged.",
            BandwidthOutcome::Measured { .. }
                if self
                    .outcome
                    .result
                    .recommendation
                    .is_some_and(|r| r.below_floor) =>
            {
                "Measured download is below 2.0 Mbps; streaming may hitch."
            }
            BandwidthOutcome::Measured { .. } => {
                "Host network only · Separate from local GPU delay"
            }
            BandwidthOutcome::Unsupported => {
                "This host does not offer a bandwidth test. Bitrate unchanged."
            }
            BandwidthOutcome::NeedsPairing => {
                "Pair this host to measure download speed. Bitrate unchanged."
            }
            BandwidthOutcome::NoAnswer => "Host did not answer. Bitrate unchanged.",
            BandwidthOutcome::StreamActive => {
                "Bandwidth test unavailable while a stream is active."
            }
            BandwidthOutcome::RateLimited => {
                "Host rate-limited the bandwidth test. Wait a few seconds and try again."
            }
            BandwidthOutcome::Unauthorized => {
                "Pairing credentials were rejected. Bitrate unchanged."
            }
            BandwidthOutcome::TlsUnavailable => {
                "HTTPS is unavailable in this build. Bitrate unchanged."
            }
            BandwidthOutcome::Failed => "Bandwidth test failed. Bitrate unchanged.",
        }
    }

    /// Always emits 4 compact informational rows so the entire result screen
    /// (4 info rows + 2–3 action rows <= 7 `LIST_SLOTS`) fits in one Switch
    /// viewport without hiding any measurement offscreen.
    fn metric_rows(&self, catalog: Option<&Catalog>) -> Vec<Row> {
        let r = &self.outcome.result;
        let ms = |value: Option<f64>| {
            format_ms(value).map_or_else(|| UNAVAILABLE.to_owned(), |v| format!("{v} ms"))
        };
        let failed = if r.latency.sent == 0 {
            UNAVAILABLE.to_owned()
        } else if let Some(pct) = format_percent(r.latency.loss_percent) {
            format!("{}/{} ({pct}%)", r.latency.failed, r.latency.sent)
        } else {
            format!("{}/{}", r.latency.failed, r.latency.sent)
        };
        let response_detail = format!(
            "{} · {} {} · {} {failed}",
            ms(r.latency.avg_ms),
            tr(catalog, "Jitter"),
            ms(r.latency.jitter_ms),
            tr(catalog, "Failed"),
        );
        let download = match r.bandwidth {
            BandwidthOutcome::Measured { mbps, .. } => format!("{} Mbps", format_mbps(mbps)),
            _ => UNAVAILABLE.to_owned(),
        };
        let current = format!("{} Mbps", format_kbps_as_mbps(r.configured_kbps));
        let bitrate_detail = match r.recommendation {
            Some(rec) if rec.is_lower() => format!(
                "{} {current} · {} {} Mbps",
                tr(catalog, "Current"),
                tr(catalog, "Suggested"),
                format_kbps_as_mbps(rec.suggested_kbps),
            ),
            Some(rec) if !rec.below_floor => format!(
                "{} {current} · {}",
                tr(catalog, "Current"),
                tr(catalog, "Current bitrate fits"),
            ),
            _ => format!("{} {current}", tr(catalog, "Current")),
        };

        vec![
            metric_row(tr(catalog, "Host response"), response_detail),
            metric_row(tr(catalog, "Download"), download),
            metric_row(tr(catalog, "Bitrate"), bitrate_detail),
            Row {
                label: tr(catalog, self.status_note()).to_owned(),
                disabled: true,
                ..Default::default()
            },
        ]
    }

    pub(super) fn page(&self, catalog: Option<&Catalog>) -> Page {
        let mut rows = self.metric_rows(catalog);
        let first_action = rows.len();
        let choices = self.choices();
        let selected_choice = self.selected.min(choices.len().saturating_sub(1));
        for choice in &choices {
            let mut row = Row::new(match choice {
                Choice::Apply => tr(catalog, "Use for next stream"),
                Choice::Retest => tr(catalog, "Test again"),
                Choice::Back => tr(catalog, "Back"),
            });
            if *choice == Choice::Apply {
                if let Some(rec) = self.outcome.result.recommendation {
                    row.detail = format!(
                        "{} Mbps · {}",
                        format_kbps_as_mbps(rec.suggested_kbps),
                        tr(catalog, "Saved settings stay unchanged")
                    );
                }
            }
            rows.push(row);
        }

        let title = if self.host_name.is_empty() {
            tr(catalog, "Connection test").to_owned()
        } else {
            format!("{}  /  {}", tr(catalog, "Connection test"), self.host_name)
        };
        let mut page = Page::rows(title, rows);
        page.selected = first_action + selected_choice;
        // Put Back first so the bottom-left Back touch target matches the label.
        page.footer = format!(
            "B  {}     A  {}",
            tr(catalog, "Back"),
            tr(catalog, "Select")
        );
        page
    }

    pub(super) fn render_text(&self, catalog: Option<&Catalog>, ansi: bool) -> String {
        let localized = self.page(catalog);
        let english = ansi.then(|| self.page(None));
        let mut out = String::new();
        if ansi {
            out.push_str("\x1b[2J\x1b[H");
        }
        let push_line = |out: &mut String, value: String, fallback: String| {
            if ansi {
                let value = value.replace('·', "/");
                let fallback = fallback.replace('·', "/");
                out.push_str(&crate::localized::console_line(&value, &fallback));
            } else {
                out.push_str(&value);
            }
            out.push('\n');
        };
        let fallback_title = english
            .as_ref()
            .map_or_else(|| localized.title.clone(), |p| p.title.clone());
        push_line(&mut out, localized.title.clone(), fallback_title);
        out.push('\n');
        for (i, row) in localized.rows.iter().enumerate() {
            let mark = if !row.disabled && i == localized.selected {
                ">"
            } else {
                " "
            };
            let format_row = |r: &Row| {
                if r.detail.is_empty() {
                    format!("{mark} {}", r.label)
                } else {
                    format!("{mark} {}  {}", r.label, r.detail)
                }
            };
            let fallback = english
                .as_ref()
                .and_then(|p| p.rows.get(i))
                .map_or_else(|| format_row(row), format_row);
            push_line(&mut out, format_row(row), fallback);
        }
        out.push('\n');
        let fallback_footer = english
            .as_ref()
            .map_or_else(|| localized.footer.clone(), |p| p.footer.clone());
        push_line(&mut out, localized.footer.clone(), fallback_footer);
        out
    }

    pub(super) fn input(&mut self, keys: u64) -> Option<ScreenEffect> {
        // Normalize left/right stick directions to D-pad bits, matching Browser::controller.
        let keys = keys | ((keys >> 4 | keys >> 8) & 0xf000);
        let choices = self.choices();
        let len = choices.len();
        if keys & B != 0 {
            return Some(ScreenEffect::Back);
        }
        if keys & UP != 0 && self.selected > 0 {
            self.selected -= 1;
            return None;
        }
        if keys & DOWN != 0 && self.selected + 1 < len {
            self.selected += 1;
            return None;
        }
        if keys & A != 0 {
            return self.trigger(choices[self.selected.min(len.saturating_sub(1))]);
        }
        None
    }

    pub(super) fn touch(
        &mut self,
        action: TouchAction,
        catalog: Option<&Catalog>,
    ) -> Option<ScreenEffect> {
        match action {
            TouchAction::Back => Some(ScreenEffect::Back),
            TouchAction::Buttons(keys) => self.input(keys),
            TouchAction::Focus(i) | TouchAction::Activate(i) => {
                let first_action = self.metric_rows(catalog).len();
                let choices = self.choices();
                let choice_idx = i.checked_sub(first_action)?;
                let choice = *choices.get(choice_idx)?;
                self.selected = choice_idx;
                if matches!(action, TouchAction::Activate(_)) {
                    self.trigger(choice)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn trigger(&self, choice: Choice) -> Option<ScreenEffect> {
        match choice {
            Choice::Apply => self.apply_override().map(ScreenEffect::Apply),
            Choice::Retest => Some(ScreenEffect::Retest),
            Choice::Back => Some(ScreenEffect::Back),
        }
    }
}

fn metric_row(label: &str, detail: String) -> Row {
    Row {
        label: label.to_owned(),
        detail,
        disabled: true,
        ..Default::default()
    }
}
