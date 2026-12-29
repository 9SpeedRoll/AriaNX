//! The private test build chooses a launch before giving up the UI window.
//! Overrides are applied to the launch copy, never to the saved profile.
#[cfg(any(test, feature = "switch-display-sweep"))]
use artemis_display::{Page, Row};
#[cfg(any(test, feature = "switch-display-sweep"))]
use artemis_settings::{AspectRatio, PacingPreset, Profile, VideoCodec};

// Keep previous banks available to replay tests.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Launch {
    Check,
    CheckResume,
    Requested,
    RequestedResume(u8),
    RecoveryReference,
    ExtremeRecovery,
    Recovery40,
    Starts40,
    StartsReference,
    Extended,
    Reproduce,
    Reference,
    Adaptive,
    Normal,
}

impl Launch {
    // Randomize the first stream of each pair, then use the opposite arm on
    // the next Extreme launch in this app. No lock or RNG in the frame loop.
    #[cfg(any(test, feature = "switch-display-sweep"))]
    pub(crate) fn extreme_control() -> Result<bool, &'static str> {
        static NEXT: std::sync::Mutex<Option<bool>> = std::sync::Mutex::new(None);
        let mut next = NEXT.lock().map_err(|_| "Cannot select recovery arm")?;
        if let Some(control) = next.take() {
            return Ok(control);
        }
        let mut byte = [0];
        getrandom::fill(&mut byte).map_err(|_| "Cannot randomize recovery arm")?;
        let control = byte[0] & 1 == 1;
        *next = Some(!control);
        Ok(control)
    }

    #[cfg(any(test, feature = "switch-display-sweep"))]
    pub(crate) const ITEMS: [Self; 3] =
        [Self::RecoveryReference, Self::ExtremeRecovery, Self::Normal];

    #[cfg(any(test, feature = "switch-display-sweep"))]
    pub(crate) fn page() -> Page {
        let mut page = Page::rows(
            "Display diagnostics",
            Self::ITEMS.map(|mode| {
                let (label, detail) = match mode {
                    Self::Check | Self::CheckResume => (
                        "Check disconnect and reconnect",
                        "15s at 12.5 Mbps  ·  Wait 15s  ·  Resume at 40 Mbps for 15s",
                    ),
                    Self::Requested | Self::RequestedResume(_) => (
                        "Two-rate startup sweep",
                        "20 starts at 12.5 Mbps, then 20 at 40 Mbps  ·  FPS on",
                    ),
                    Self::RecoveryReference => (
                        "Test recovery  ·  12.5 Mbps",
                        "Old redraw off  ·  20 starts  ·  15s each, 60s if delayed",
                    ),
                    Self::ExtremeRecovery => (
                        "Extreme recovery  ·  11 Mbps",
                        "Random A/B  ·  Start a 4 min benchmark in Performance",
                    ),
                    Self::Recovery40 => (
                        "Test recovery  ·  40 Mbps",
                        "20 starts on one connection  ·  15s each, 60s if delayed",
                    ),
                    Self::Starts40 => (
                        "20 starts  ·  40 Mbps",
                        "HEVC stress test  ·  15s each, 60s if delayed",
                    ),
                    Self::StartsReference => (
                        "20 starts  ·  12.5 Mbps",
                        "HEVC reference  ·  Same test, one connection",
                    ),
                    Self::Extended => ("Full sweep", "Current bitrate  ·  17 resets  ·  ~10 min"),
                    Self::Reproduce => ("Reproduce 40 Mbps", "HEVC  ·  Observe for 1 min"),
                    Self::Reference => ("Reference 12.5 Mbps", "HEVC  ·  Observe for 1 min"),
                    Self::Adaptive => ("Adaptive recovery", "Current bitrate  ·  1 min"),
                    Self::Normal => ("Play normally", "Saved profile  ·  No capture"),
                };
                Row {
                    detail: detail.into(),
                    ..Row::new(label)
                }
            }),
        );
        page.footer = "B  Back       A  Start       Tests use 720p60 and triple buffering".into();
        page
    }

    #[cfg(any(test, feature = "switch-stream-startup"))]
    pub(crate) fn startup_label(self) -> Option<&'static str> {
        match self {
            Self::Check | Self::CheckResume => Some("Reconnect check"),
            Self::Requested | Self::RequestedResume(_) | Self::Starts40 | Self::StartsReference => {
                Some("20 renderer starts")
            }
            Self::RecoveryReference => Some("Recovery at 12.5 Mbps"),
            Self::ExtremeRecovery => Some("Extreme recovery at 11 Mbps"),
            Self::Recovery40 => Some("Recovery at 40 Mbps"),
            Self::Extended => Some("Full sweep"),
            Self::Reproduce => Some("40 Mbps capture"),
            Self::Reference => Some("12.5 Mbps reference"),
            Self::Adaptive => Some("Adaptive recovery"),
            Self::Normal => None,
        }
    }

    #[cfg(any(test, feature = "switch-display-sweep"))]
    pub(crate) fn countdown(elapsed: std::time::Duration) -> Option<Page> {
        let left = 15u64.checked_sub(elapsed.as_secs())?;
        if left == 0 {
            return None;
        }
        let mut page = Page::rows(
            "Display diagnostics  ·  Reconnecting",
            [Row {
                detail: "12.5 Mbps capture saved  ·  The host app stays open".into(),
                ..Row::new(format!("Resuming at 40 Mbps in {left}s"))
            }],
        );
        page.footer = "B  Cancel reconnect".into();
        Some(page)
    }

    pub(crate) fn passive(self) -> bool {
        self.repeat() || matches!(self, Self::Reproduce | Self::Reference)
    }

    pub(crate) fn recovery_test(self) -> bool {
        self.plan().recovery()
    }

    pub(crate) fn repeat(self) -> bool {
        matches!(
            self,
            Self::Starts40
                | Self::StartsReference
                | Self::RecoveryReference
                | Self::Recovery40
                | Self::Check
                | Self::CheckResume
                | Self::Requested
                | Self::RequestedResume(_)
        )
    }

    pub(crate) fn plan(self) -> super::Bank {
        use super::Bank::*;
        match self {
            Self::Check => Check,
            Self::CheckResume => CheckResume,
            Self::Requested => Reference,
            Self::RequestedResume(hits) => Stress(hits),
            Self::RecoveryReference => RecoveryReference,
            Self::Recovery40 => Recovery40,
            _ => Single,
        }
    }

    // The save worker must have confirmed the entire first bank. Cancellation,
    // partial results and unrelated benchmark statuses can never request a resume.
    #[cfg(any(test, feature = "switch-display-sweep"))]
    pub(crate) fn resume(self, status: artemis_overlay::ComparisonStatus) -> Option<Self> {
        use artemis_overlay::ComparisonStatus::StartsSaved;
        match (self, status) {
            (Self::Check, StartsSaved { saved: 1, .. }) => Some(Self::CheckResume),
            (
                Self::Requested,
                StartsSaved {
                    saved: super::STARTS,
                    delayed,
                },
            ) => Some(Self::RequestedResume(delayed)),
            _ => None,
        }
    }

    #[cfg(any(test, feature = "switch-display-sweep"))]
    pub(crate) fn apply(self, p: &mut Profile) {
        if self == Self::Normal {
            return;
        }
        p.resolution_height = 720;
        p.aspect_ratio = AspectRatio::Wide;
        p.custom_resolution_enabled = false;
        p.fps = 60;
        p.client_refresh_rate_x100 = 6000;
        let extreme = self == Self::ExtremeRecovery;
        p.set_pacing_preset(if extreme {
            PacingPreset::Extreme
        } else {
            PacingPreset::LowLatency
        });
        if self.passive() || extreme {
            p.request_hdr = false;
            p.use_hw_decoding = true;
            p.video_codec = VideoCodec::H265;
            p.bitrate_kbps = if extreme {
                11_000
            } else if matches!(
                self,
                Self::Reproduce
                    | Self::Starts40
                    | Self::Recovery40
                    | Self::CheckResume
                    | Self::RequestedResume(_)
            ) {
                40_000
            } else {
                12_500
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_display::Action;
    use artemis_host_ui::keys::{A, B, DOWN};

    #[test]
    fn consecutive_extreme_launches_get_opposite_arms() {
        for _ in 0..8 {
            assert_ne!(
                Launch::extreme_control().unwrap(),
                Launch::extreme_control().unwrap()
            );
        }
    }

    #[test]
    fn sweep_keeps_normal_play_separate_from_both_experiments() {
        let mut page = Launch::page();
        assert_eq!(page.title, "Display diagnostics");
        assert_eq!(
            Launch::ITEMS,
            [
                Launch::RecoveryReference,
                Launch::ExtremeRecovery,
                Launch::Normal
            ]
        );
        assert_eq!(page.rows.len(), 3);
        assert_eq!(page.rows[0].label, "Test recovery  ·  12.5 Mbps");
        assert!(page.rows[0].detail.contains("Old redraw off"));
        assert_eq!(page.buttons(A), Some(Action::Activate(0)));
        assert_eq!(page.buttons(DOWN), Some(Action::Focus(1)));
        assert_eq!(page.rows[1].label, "Extreme recovery  ·  11 Mbps");
        assert_eq!(page.buttons(A), Some(Action::Activate(1)));
        assert_eq!(page.buttons(DOWN), Some(Action::Focus(2)));
        assert_eq!(page.rows[2].label, "Play normally");
        assert_eq!(page.buttons(A), Some(Action::Activate(2)));
        assert_eq!(page.buttons(B), Some(Action::Back));
        let choice = Launch::ExtremeRecovery;
        assert!(!choice.passive() && !choice.repeat() && !choice.recovery_test());
        let mut profile = Profile::default();
        choice.apply(&mut profile);
        assert_eq!(profile.pacing_preset(), PacingPreset::Extreme);
        assert_eq!(profile.bitrate_kbps, 11_000);
        assert_eq!(profile.dimensions(1920, 1080), (1280, 720));
        assert_eq!((profile.fps, profile.refresh_rate_x100()), (60, 6000));
        assert!(profile.use_hw_decoding && !profile.request_hdr);
        assert_eq!(profile.video_codec, VideoCodec::H265);
    }

    #[test]
    fn recovery_banks_use_standalone_matched_profiles() {
        use artemis_overlay::ComparisonStatus;
        for (choice, control, rate) in [
            (Launch::RecoveryReference, Launch::StartsReference, 12_500),
            (Launch::Recovery40, Launch::Starts40, 40_000),
        ] {
            assert!(choice.recovery_test() && choice.repeat() && choice.passive());
            assert!(!control.recovery_test());
            assert!(choice.startup_label().unwrap().contains("Recovery"));
            let mut profile = Profile::default();
            let mut expected = profile.clone();
            choice.apply(&mut profile);
            control.apply(&mut expected);
            assert_eq!(profile, expected);
            assert_eq!(profile.bitrate_kbps, rate);
            assert_eq!(profile.pacing_preset(), PacingPreset::LowLatency);
            assert_eq!(
                choice.resume(ComparisonStatus::StartsSaved {
                    saved: 20,
                    delayed: 5
                }),
                None
            );
        }
    }

    #[test]
    fn sweep_reconnect_countdown_and_startup_output() {
        use std::time::Duration;
        assert_eq!(Launch::Normal.startup_label(), None);
        assert_eq!(
            Launch::CheckResume.startup_label(),
            Launch::Check.startup_label()
        );
        assert_eq!(
            Launch::RequestedResume(7).startup_label(),
            Launch::Requested.startup_label()
        );
        for (ms, text) in [(0, "15s"), (999, "15s"), (1000, "14s"), (14_999, "1s")] {
            let page = Launch::countdown(Duration::from_millis(ms)).unwrap();
            assert!(page.rows[0].label.ends_with(text));
            assert!(page.footer.contains("Cancel"));
        }
        assert!(Launch::countdown(Duration::from_secs(15)).is_none());
        assert!(Launch::countdown(Duration::from_secs(42)).is_none());
    }

    #[test]
    fn normal_keeps_saved_profile_and_sweep_rates_match() {
        let p = Profile {
            custom_resolution_enabled: true,
            fps: 30,
            video_codec: VideoCodec::H264,
            bitrate_kbps: 8_000,
            ..Default::default()
        };
        let mut copy = p.clone();
        Launch::Normal.apply(&mut copy);
        assert_eq!(copy, p);
        Launch::Extended.apply(&mut copy);
        assert_eq!(copy.bitrate_kbps, 8_000);
        assert_eq!(copy.video_codec, VideoCodec::H264);
        Launch::Reproduce.apply(&mut copy);
        assert_eq!(copy.dimensions(1920, 1080), (1280, 720));
        assert_eq!(
            (copy.fps, copy.refresh_rate_x100(), copy.bitrate_kbps),
            (60, 6000, 40_000)
        );
        assert_eq!(copy.video_codec, VideoCodec::H265);
        let mut reference = p.clone();
        Launch::Reference.apply(&mut reference);
        assert_eq!(reference.bitrate_kbps, 12_500);
        copy.bitrate_kbps = 12_500;
        assert_eq!(reference, copy);
        let mut starts = p.clone();
        Launch::StartsReference.apply(&mut starts);
        assert_eq!(starts, reference);
        Launch::Starts40.apply(&mut starts);
        assert_eq!(starts.bitrate_kbps, 40_000);
        starts.bitrate_kbps = 12_500;
        assert_eq!(starts, reference);
    }
}
