//! Format the opt-in provider's bounded report for the existing Mesh status row.
//! Control reconnects do not retire established routes or authorize new ones.
use artemis_remote::ProviderId;
use artemis_tsnx::{Control, Report, Transport};
use artemis_ui::{Label, MeshStatus};

pub(super) fn startup_error(reason: &str) -> Label {
    Label::Literal(match reason {
        "passphrase is required" => "Choose Other sign-in options to unlock",
        "Tailscale state authentication failed" => {
            "Check the Tailscale passphrase and saved device"
        }
        "invalid Tailscale state header" => "Check the saved Tailscale device",
        "invalid control host" | "invalid control key" => "Check the Tailscale control settings",
        "auth key file not found"
        | "cannot read auth key file"
        | "cannot open auth key file"
        | "empty or oversized auth key file"
        | "no auth key found in file"
        | "invalid auth key"
        | "invalid one-off login key" => "Check the key or sign in with QR code",
        _ => "Check Tailscale settings and network connection",
    })
}

pub(super) fn apply(status: &mut MeshStatus, report: Report, pending: bool) {
    status.route = None;
    // The lifecycle worker retires a failed registration before publication.
    if report.control == Control::SignInRequired
        && status.active_provider.is_none()
        && status.last_error.is_some()
    {
        status.status = Some(Label::Literal("Sign-in required"));
        status.last_error = Some(Label::Literal("Sign in with QR code again"));
        return;
    }
    if status.active_provider != Some(ProviderId::Tailscale as i32) || status.last_error.is_some() {
        return;
    }
    let label = match report.control {
        Control::Stopped | Control::SignInRequired => return,
        Control::Connecting => Label::Literal("Connecting to control"),
        Control::Approval => Label::Literal("Waiting for approval"),
        Control::Offline => Label::Literal("Network offline"),
        Control::Connected if pending && status.address.is_empty() => {
            Label::Literal("Control connected")
        }
        Control::Connected if pending && status.peers == 0 => Label::Literal("Waiting for peers"),
        Control::Connected if pending => Label::Literal("Refreshing peers"),
        Control::Retrying | Control::Connected => {
            let retry = report.control == Control::Retrying;
            let path = match report.transport {
                Some(Transport::Direct) => "Direct UDP",
                Some(Transport::PeerRelay) => "Peer relay",
                Some(Transport::Derp) => "DERP relay",
                Some(Transport::WaitingForRelay) => "Waiting for relay",
                None if retry => "Reconnecting to control",
                None => return, // Keep the localized connected label while idle.
            };
            let prefix = if retry && report.transport.is_some() {
                "Retrying control / "
            } else if report.recent {
                "Last peer / "
            } else {
                ""
            };
            let mut text = format!("{prefix}{path}");
            if let Some(ms) = report.rtt_ms {
                text.push_str(&format!(" ({ms} ms)"));
            }
            if report.transport.is_some() {
                status.route = Some(Label::Value(text));
                if retry {
                    Label::Literal("Reconnecting")
                } else {
                    Label::Key("artemis/settings/remote_access_connected")
                }
            } else {
                Label::Value(text)
            }
        }
    };
    status.status = Some(label);
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_settings::Settings;
    use artemis_ui::{presentation::Menu, Capabilities};

    #[test]
    fn switch_mesh_row_reports_active_and_recent_paths_and_control_retry() {
        let mut settings = Settings::default();
        settings.global.remote_access_provider = ProviderId::Tailscale as i32;
        let mut menu = Menu::settings(
            &settings,
            Capabilities {
                tailscale: true,
                ..Capabilities::default()
            },
            "en-US",
        )
        .unwrap();
        menu.select_tab(2);
        let mut status = MeshStatus {
            active_provider: Some(settings.global.remote_access_provider),
            ..MeshStatus::default()
        };
        for (transport, recent, control, ms, expected) in [
            (
                Some(Transport::Direct),
                false,
                Control::Connected,
                Some(3),
                "Direct UDP (3 ms)",
            ),
            (
                Some(Transport::PeerRelay),
                true,
                Control::Connected,
                Some(8),
                "Last peer / Peer relay (8 ms)",
            ),
            (
                Some(Transport::Derp),
                false,
                Control::Retrying,
                Some(40),
                "Retrying control / DERP relay (40 ms)",
            ),
            (
                Some(Transport::WaitingForRelay),
                false,
                Control::Connected,
                None,
                "Waiting for relay",
            ),
            (
                None,
                false,
                Control::Retrying,
                None,
                "Reconnecting to control",
            ),
            (None, false, Control::Offline, None, "Network offline"),
        ] {
            apply(
                &mut status,
                Report {
                    control,
                    transport,
                    recent,
                    rtt_ms: ms,
                },
                false,
            );
            menu.set_mesh_status(status.clone());
            assert!(menu.render_ascii(80, 40).contains(expected));
            assert!(!status.direct_udp && status.rtt_ms.is_none());
        }
    }

    #[test]
    fn pending_routes_and_terminal_errors_take_priority_over_path_samples() {
        let report = Report {
            control: Control::Connected,
            transport: Some(Transport::Direct),
            ..Report::default()
        };
        let mut status = MeshStatus {
            active_provider: Some(ProviderId::Tailscale as i32),
            ..MeshStatus::default()
        };
        apply(&mut status, report, true);
        assert_eq!(status.status, Some(Label::Literal("Control connected")));
        status.address = "127.0.0.1".into();
        apply(&mut status, report, true);
        assert_eq!(status.status, Some(Label::Literal("Waiting for peers")));
        status.last_error = Some(startup_error("fixture://private.invalid/login"));
        assert_eq!(
            status.last_error,
            Some(Label::Literal(
                "Check Tailscale settings and network connection"
            ))
        );
        status.status = Some(Label::Literal("Error"));
        apply(&mut status, report, false);
        assert_eq!(status.status, Some(Label::Literal("Error")));
        status.active_provider = None;
        apply(
            &mut status,
            Report {
                control: Control::SignInRequired,
                ..Report::default()
            },
            false,
        );
        assert_eq!(status.status, Some(Label::Literal("Sign-in required")));
        status.active_provider = Some(ProviderId::NetBird as i32);
        status.last_error = None;
        status.status = Some(Label::Literal("Error"));
        apply(&mut status, report, false);
        assert_eq!(status.status, Some(Label::Literal("Error")));
    }
}
