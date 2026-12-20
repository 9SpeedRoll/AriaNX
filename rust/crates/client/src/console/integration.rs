//! Read-only host integration details. Keep the existing control order and
//! never offer virtual-display or scaling controls on the connected host tab.
use artemis_display::{Page, Row};
use artemis_host::{HostIdentity, IntegrationLabels, ServerInfo};
use artemis_host_ui::{Browser, Model, Page as Section};
use artemis_locale::Catalog;

pub(super) struct Details {
    title: String,
    product: String,
    features: String,
    commands: Option<String>,
}

pub(super) fn details(
    browser: &Browser,
    model: Model<'_>,
    c: &Catalog,
    ascii: bool,
) -> Option<Details> {
    if browser.page() != Section::HostSettings || browser.web_config().is_some() {
        return None;
    }
    let host = model.apps?;
    host.info
        .paired
        .then(|| Details::new(host.info, host.identity, c, ascii))
}

fn clean(text: &str, limit: usize) -> String {
    text.chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(limit)
        .collect()
}

impl Details {
    fn new(info: &ServerInfo, hint: Option<&HostIdentity>, c: &Catalog, ascii: bool) -> Self {
        let kind = hint.map_or(info.kind, |h| h.kind);
        let version = hint.map(|h| clean(&h.version, 40)).unwrap_or_default();
        let label = |key: &'static str| {
            if ascii {
                c.ascii_label(key)
            } else {
                c.get(key)
            }
        };
        let product = if version.is_empty() {
            kind.product().to_owned()
        } else {
            format!("{} {version}", kind.product())
        };
        let labels = IntegrationLabels {
            stream: label("host/feature_gamestream"),
            refresh: label("host/feature_precise_refresh"),
            display: label("host/feature_client_virtual_display"),
            commands: label("host/feature_server_commands"),
        };
        // Keep permitted names on their own line. Only the paired host's
        // permission bits and command list can contribute to this section.
        let commands = info.can_send_commands().then(|| {
            let names = info
                .server_commands
                .iter()
                .take(32)
                .map(|s| clean(s, 80))
                .collect::<Vec<_>>();
            format!("{}: {}", labels.commands, names.join(", "))
        });
        let mut caps = info.capabilities();
        caps.host_managed_virtual_display = kind == artemis_host::HostKind::Punktfunk;
        let features =
            caps.integration_features(&labels, label("host/feature_host_virtual_display"));
        Self {
            title: label("host/integration").into(),
            product,
            features,
            commands,
        }
    }

    pub(super) fn append_to(self, page: &mut Page) {
        page.rows.push(Row {
            label: self.title,
            detail: self.product,
            disabled: true,
            ..Default::default()
        });
        for label in std::iter::once(self.features).chain(self.commands) {
            page.rows.push(Row {
                label,
                disabled: true,
                ..Default::default()
            });
        }
    }

    pub(super) fn text(&self, ascii: bool) -> String {
        let mut out = format!("\n{}  /  {}\n{}\n", self.title, self.product, self.features);
        if let Some(names) = &self.commands {
            out.push_str(names);
            out.push('\n');
        }
        if ascii {
            out = out
                .chars()
                .map(|c| {
                    if c == '·' {
                        '/'
                    } else if c.is_ascii() {
                        c
                    } else {
                        '?'
                    }
                })
                .collect();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_host::{parse_server_info, HostKind};

    #[test]
    fn display_identity_never_grants_permission_and_text_is_inert() {
        let mut info = parse_server_info(include_str!("../../../host/tests/server.xml")).unwrap();
        let c = Catalog::new("en-US", "").unwrap();
        let hint = HostIdentity {
            kind: HostKind::Punktfunk,
            version: "0.21".into(),
        };
        info.server_commands
            .push("Launch\n\u{1b}[2J\u{202e}".into());
        let d = Details::new(&info, Some(&hint), &c, false);
        assert_eq!(d.product, "Punktfunk 0.21");
        assert!(d.features.contains("Host-managed virtual display"));
        assert!(d.commands.is_none());
        assert_eq!(info.kind, HostKind::Sunshine);
        info.kind = HostKind::Apollo;
        info.permission = Some(0x0010_0000);
        let mut page = Page::rows("Settings", ["Disconnect"]);
        let d = Details::new(&info, None, &c, false);
        assert!(d.text(true).is_ascii());
        let ja = Catalog::new("ja", "").unwrap();
        assert_eq!(
            Details::new(&info, None, &ja, true).title,
            "Host integration"
        );
        assert_eq!(d.commands.as_deref(), Some("Server commands: Launch[2J"));
        d.append_to(&mut page);
        assert!(page.rows[1..].iter().all(|r| r.disabled));
        assert_eq!(page.rows[1].label, "Host integration");
        info.permission = Some(0);
        assert!(Details::new(&info, None, &c, false).commands.is_none());
    }
}
