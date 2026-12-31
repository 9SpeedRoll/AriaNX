use crate::{HostKind, ServerInfo};
use alloc::string::String;

/// Metadata describes a host's features. Always check the paired server's
/// permissions before invoking a command or transferring clipboard data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostCapabilities {
    pub kind: HostKind,
    pub precise_refresh_rate: bool,
    pub virtual_display: bool,
    pub host_managed_virtual_display: bool,
    pub virtual_display_driver_ready: bool,
    pub server_commands: bool,
    pub clipboard_sync: bool,
    pub input_only: bool,
    pub bandwidth_probe: bool,
}

impl HostCapabilities {
    /// Some Apollo-family hosts publish an extension list separately from
    /// serverinfo. When present it narrows their default display capability.
    pub fn detect(
        app_version: &str,
        gfe_version: &str,
        gs_version: &str,
        extensions: &str,
    ) -> Self {
        let kind = HostKind::from_versions([app_version, gfe_version, gs_version, extensions]);
        let apollo = kind.apollo_family();
        let extensions = extensions.to_ascii_lowercase();
        let has = |marker: &str| apollo && extensions.contains(marker);
        Self {
            kind,
            precise_refresh_rate: apollo || kind == HostKind::Vibeshine,
            virtual_display: (apollo && extensions.is_empty())
                || has("virtual-display")
                || has("virtual_display"),
            host_managed_virtual_display: kind == HostKind::Punktfunk,
            virtual_display_driver_ready: false,
            server_commands: has("client-commands") || has("server-commands"),
            clipboard_sync: has("clipboard"),
            bandwidth_probe: false,
            input_only: has("input-only") || has("input_only"),
        }
    }

    pub fn summary(&self, product: &str, labels: &IntegrationLabels<'_>) -> String {
        let mut out = String::from(product);
        let mut add = |label: &str| {
            if !out.is_empty() {
                out.push_str(" · ");
            }
            out.push_str(label);
        };
        add(labels.stream);
        if self.precise_refresh_rate {
            add(labels.refresh);
        }
        if self.virtual_display || self.host_managed_virtual_display {
            add(labels.display);
        }
        if self.server_commands {
            add(labels.commands);
        }
        out
    }

    /// Features shown below the product, independently of command permissions.
    pub fn integration_features(
        &self,
        labels: &IntegrationLabels<'_>,
        host_display: &str,
    ) -> String {
        let mut line = Self {
            server_commands: false,
            host_managed_virtual_display: false,
            ..*self
        }
        .summary("", labels);
        if self.host_managed_virtual_display {
            line.push_str(" · ");
            line.push_str(host_display);
        }
        line
    }
}

pub struct IntegrationLabels<'a> {
    pub stream: &'a str,
    pub refresh: &'a str,
    pub display: &'a str,
    pub commands: &'a str,
}

impl ServerInfo {
    pub fn capabilities(&self) -> HostCapabilities {
        HostCapabilities {
            kind: self.kind,
            precise_refresh_rate: self.extended_launch(),
            virtual_display: self.kind.apollo_family() || self.virtual_display_capable,
            host_managed_virtual_display: self.kind == HostKind::Punktfunk,
            virtual_display_driver_ready: self.virtual_display_driver_ready,
            server_commands: self.can_send_commands(),
            clipboard_sync: self.can_read_clipboard() || self.can_write_clipboard(),
            input_only: self.supports_input_only(),
            bandwidth_probe: self.supports_bandwidth_probe(),
        }
    }

    /// The application list distinguishes the host-managed display label and
    /// includes permitted command names, unlike the compact summary.
    pub fn integration_detail(
        &self,
        version: &str,
        labels: &IntegrationLabels<'_>,
        host_display: &str,
    ) -> String {
        let caps = self.capabilities();
        let mut title = String::from(self.kind.product());
        if !version.is_empty() {
            title.push(' ');
            title.push_str(version);
        }
        let mut detail = title;
        detail.push_str(" · ");
        detail.push_str(&caps.integration_features(labels, host_display));
        if caps.server_commands {
            detail.push_str(" · ");
            detail.push_str(labels.commands);
            detail.push_str(": ");
            detail.push_str(&self.server_commands.join(", "));
        }
        detail
    }
}
