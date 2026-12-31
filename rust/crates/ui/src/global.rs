use crate::{
    mesh::{self, MeshStatus},
    stream::{self, Stream},
    Capabilities, Control, Edit, Effect, Error,
    Field::{self, *},
    Label::{Frontend, Key as K, Literal as L},
    Row, Screen,
};
use artemis_locale::{Catalog, APP_LOCALES, KEYBOARD_LOCALES};
use artemis_settings::{self as settings, HostDeviceOs, Settings, ZoomPan};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Video,
    Controls,
    Performance,
    General,
    Mesh,
    Developer,
}
impl Page {
    pub(crate) const fn title(self) -> &'static str {
        match self {
            Self::Video => "Video",
            Self::Controls => "Controls & Input",
            Self::Performance => "Performance",
            Self::General => "General",
            Self::Mesh => "Mesh Network",
            Self::Developer => "Developer Options",
        }
    }
    /// Use the saved choice for the lifetime of a settings view. A draft
    /// cannot change the sidebar indices under a pending touch or dialog.
    pub fn visible(caps: Capabilities, developer: bool) -> impl Iterator<Item = Self> {
        Self::available(caps).filter(move |&p| developer || p != Self::Developer)
    }

    pub fn available(caps: Capabilities) -> impl Iterator<Item = Self> {
        [
            Self::Video,
            Self::Controls,
            Self::Performance,
            Self::General,
            Self::Mesh,
            Self::Developer,
        ]
        .into_iter()
        .filter(move |&p| {
            p != Self::Mesh || caps.wireguard.is_some() || caps.netbird || caps.tailscale
        })
    }
}

pub struct SettingsPage<'a> {
    settings: &'a mut Settings,
    page: Page,
    caps: Capabilities,
    /// Updated by the platform's remote access manager before redrawing.
    pub mesh: MeshStatus,
}

impl<'a> SettingsPage<'a> {
    pub fn new(settings: &'a mut Settings, page: Page, caps: Capabilities) -> Self {
        if page == Page::Controls {
            if settings.stream.keyboard_locale as usize >= KEYBOARD_LOCALES.len() {
                settings.stream.keyboard_locale = 0;
            }
            settings.stream.console_motion_fallback &= caps.console_motion;
        }
        Self {
            settings,
            page,
            caps,
            mesh: MeshStatus::default(),
        }
    }
    pub fn settings(&self) -> &Settings {
        self.settings
    }
    pub fn screen(&self) -> Screen {
        match self.page {
            Page::Video => self.video(),
            Page::General => self.general(),
            Page::Performance => self.performance(),
            Page::Controls => self.controls(),
            Page::Developer => self.developer(),
            Page::Mesh => mesh::screen(&self.settings.global, self.caps, &self.mesh),
        }
    }
    fn stream(&self) -> Stream<'_> {
        Stream {
            p: &self.settings.stream,
            caps: self.caps,
            named: false,
        }
    }
    fn general(&self) -> Screen {
        let mut screen = Screen::new(L(self.page.title()));
        let g = &self.settings.global;
        let s = self.stream();
        let selected = APP_LOCALES
            .iter()
            .position(|l| l.0 == g.app_locale)
            .unwrap_or(0);
        screen
            .section(Some(K("settings/language")))
            .push(Row::choice(
                Language,
                "settings/language",
                selected,
                APP_LOCALES.map(|(code, name)| {
                    if code == "auto" {
                        K("settings/language_system")
                    } else {
                        L(name)
                    }
                }),
            ));
        screen.section(Some(Frontend("Theme"))).push(Row::new(
            Theme,
            Frontend("Theme"),
            Control::Choice {
                selected: THEMES
                    .iter()
                    .position(|&(theme, _)| theme == g.theme)
                    .unwrap_or(0),
                options: THEMES.iter().map(|&(_, label)| Frontend(label)).collect(),
            },
        ));
        s.add(
            screen.section(Some(K("artemis/settings/profile_section_audio"))),
            &[AudioBackend, PlayAudio, AudioConfiguration, Amplification],
        );
        s.add(
            screen.section(Some(K("settings/stream_settings"))),
            &[Sops, TerminateApp],
        );
        screen.section(None).push(Row::new(
            PairingName,
            Frontend("Pairing name"),
            Control::Text {
                current: g.pairing_name.clone(),
                limit: 32,
                hint: Some(Frontend("Automatic if unset. Shown when you pair.")),
            },
        ));
        screen.section(None).push(Row::toggle(
            ShowWebConfig,
            "settings/show_host_web_config",
            g.show_host_web_config,
        ));
        screen.section(None).push(Row::new(
            ShowDeveloperOptions,
            Frontend("Developer Options"),
            Control::Toggle(g.show_developer_options),
        ));
        screen
    }

    fn performance(&self) -> Screen {
        let mut screen = Screen::new(L(self.page.title()));
        let g = &self.settings.global;
        let s = self.stream();
        screen.section(None).push(crate::scenarios::selector(
            self.settings,
            self.caps.external_nx,
        ));
        let hud = screen.section(Some(Frontend("Performance overlay")));
        hud.push(Row::new(
            ShowFps,
            Frontend("Mini overlay"),
            Control::Toggle(self.settings.show_fps),
        ));
        if self.settings.show_fps {
            hud.push(Row::new(
                FpsPosition,
                Frontend("Overlay position"),
                Control::Choice {
                    selected: self.settings.resolved_fps_position() as usize,
                    options: vec![
                        K("settings/corner_top_left"),
                        Frontend("Top center"),
                        K("settings/corner_top_right"),
                        Frontend("Middle left"),
                        Frontend("Center"),
                        Frontend("Middle right"),
                        K("settings/corner_bottom_left"),
                        Frontend("Bottom center"),
                        K("settings/corner_bottom_right"),
                    ],
                },
            ));
        }
        hud.push(Row::toggle(
            ShowPerformance,
            "settings/show_performance_tab",
            g.show_performance_tab,
        ));
        let rows = screen.section(Some(Frontend("Frame pacing")));
        s.add(rows, stream::PACING);
        #[cfg(feature = "switch-display-clock")]
        if !self.caps.desktop {
            // Directly below the pacing mode it works with.
            let at = rows
                .iter()
                .position(|r| r.field == LowLatency)
                .map_or(rows.len(), |i| i + 1);
            rows.insert(
                at,
                Row::new(
                    VsyncAlignedPacing,
                    Frontend("VSync-aligned pacing"),
                    Control::Toggle(g.vsync_aligned_pacing),
                )
                .with_default(
                    settings::GlobalSettings::DEFAULT_VSYNC_ALIGNED_PACING,
                    Frontend("Default: {}. Applies to all profiles."),
                ),
            );
        }
        let rows = screen.section(Some(Frontend("Frame buffering")));
        rows.push(Row::new(
            JitterBuffer,
            Frontend("Jitter smoothing"),
            Control::Toggle(g.jitter_buffer),
        ));
        rows.push(Row::new(
            SpikeBuffer,
            Frontend("Spike protection"),
            Control::Toggle(g.spike_buffer),
        ));
        rows.push(Row::new(
            GradualRelease,
            Frontend("Gradual buffer release"),
            Control::Toggle(g.gradual_release),
        ));
        rows.push(Row::new(
            PreallocateFrames,
            Frontend("Preallocate frame queue"),
            Control::Toggle(g.preallocate_frames),
        ));
        let rows = screen.section(Some(Frontend("Network")));
        s.add(rows, stream::NETWORK);
        rows.push(Row::new(
            Encryption,
            L("Stream Encryption"),
            Control::Toggle(g.stream_encryption),
        ));
        if !self.caps.desktop {
            // Controller scrolling stops at the last selectable row.
            screen.section(Some(Frontend("Host extensions"))).extend([
                Row::new(
                    RubylightPhaseHelp,
                    Frontend("60 FPS · Extreme or Low Latency · Reconnect to apply"),
                    Control::ReadOnly(None),
                ),
                Row::new(
                    RubylightPhaseLock,
                    Frontend("Rubylight phase lock"),
                    Control::Toggle(g.rubylight_phase_lock),
                ),
            ]);
            screen.section(Some(Frontend("Display"))).extend([
                // Saved as an opt-out, shown the positive way round.
                Row::new(
                    TripleBuffering,
                    Frontend("Use triple buffering"),
                    Control::Toggle(!g.disable_triple_buffer),
                )
                .with_help(Frontend("On by default. Turn off for testing.")),
                Row::new(
                    EarlyImageAcquisition,
                    Frontend("Acquire images early at startup"),
                    Control::Toggle(g.early_image_acquisition),
                ),
                Row::new(
                    DisplayQueueRecoveryHelp,
                    Frontend("May skip a frame, then check whether the delay dropped"),
                    Control::ReadOnly(None),
                ),
                Row::new(
                    AutoDisplayQueueRecovery,
                    Frontend("Auto display queue recovery"),
                    Control::Toggle(g.auto_display_queue_recovery),
                ),
            ]);
        }
        screen
    }

    fn video(&self) -> Screen {
        let mut screen = Screen::new(L(self.page.title()));
        let s = self.stream();
        let rows = screen.section(Some(if self.caps.desktop {
            L("Quality")
        } else {
            K("settings/quality")
        }));
        s.add(
            rows,
            &[
                Fps,
                Resolution,
                LagWarning,
                AspectRatio,
                NativeScale,
                Codec,
                Hdr,
                DecoderThreads,
                Hardware,
                Bitrate,
                RecommendedBitrate,
                FullRange,
            ],
        );
        if self.caps.upscaling {
            s.add(
                screen.section(Some(K("settings/image_adjustments"))),
                stream::IMAGE,
            );
        }
        s.add(
            screen.section(Some(K("artemis/settings/title"))),
            stream::CUSTOM,
        );
        let rows = screen.section(Some(K("artemis/settings/presentation")));
        s.add(rows, &[Scale]);
        let z = self.settings.zoom_pan.normalized();
        let pan = |field, title, value: f32| {
            Row::new(
                field,
                Frontend(title),
                Control::Slider {
                    progress: (value + 1.) / 2.,
                    detail: format!("{value:.2}"),
                },
            )
        };
        rows.extend([
            Row::slider(
                Zoom,
                "artemis/overlay/zoom",
                (z.zoom - 1.) / 3.,
                format!("{:.1}x", z.zoom),
            ),
            pan(PanX, "Horizontal pan", z.pan_x),
            pan(PanY, "Vertical pan", z.pan_y),
        ]);
        s.add(rows, &[RememberZoom]);
        rows.push(Row::action(ResetZoom, K("artemis/settings/reset_zoom_pan")));
        screen
            .section(Some(K("artemis/settings/notes")))
            .push(Row::new(
                Notes,
                K("artemis/settings/notes_text"),
                Control::ReadOnly(None),
            ));
        screen
    }
    fn controls(&self) -> Screen {
        let mut screen = Screen::new(L(self.page.title()));
        let g = &self.settings.global;
        let s = self.stream();
        screen
            .section(Some(K("settings/host_device")))
            .push(Row::choice(
                HostOs,
                "settings/host_device",
                stream::index(&OS, g.host_device_os, 0),
                [
                    K("settings/host_device_windows"),
                    K("settings/host_device_macos"),
                    K("settings/host_device_linux"),
                ],
            ));
        let rows = screen.section(Some(K("settings/keys")));
        s.add(rows, &[SwapAb, SwapXy]);
        rows.push(Row::new(
            InputPolling,
            Frontend("Input polling cap"),
            Control::Choice {
                selected: stream::index(&settings::INPUT_RATES, g.input_poll_hz, 1),
                options: vec![
                    L("125 Hz"),
                    L("250 Hz"),
                    L("500 Hz"),
                    L("1000 Hz"),
                    Frontend("Uncapped"),
                ],
            },
        ));
        if !self.caps.desktop {
            rows.push(Row::new(
                RawUsbMouse,
                Frontend("Raw USB mouse (replug to capture)"),
                Control::Toggle(g.raw_usb_mouse),
            ));
        }
        let mut layouts = stream::layouts(self.settings);
        layouts.push(K("settings/keys_mapping_create_new"));
        rows.push(Row::choice(
            MappingLayout,
            "settings/keys_mapping_title",
            g.current_mapping_layout as usize,
            layouts,
        ));
        s.add(
            screen.section(Some(K("settings/deadzone/title"))),
            &[DeadzoneLeft, DeadzoneRight, Rumble],
        );
        s.add(
            screen.section(Some(K("settings/single_joycon"))),
            &[SwapStick],
        );
        let buttons = |field, title, prompt, current| {
            Row::new(
                field,
                K(title),
                Control::Buttons {
                    current,
                    prompt: K(prompt),
                },
            )
        };
        let system = |field, value: i32| {
            Row::choice(
                field,
                "settings/use_system_button",
                value as usize,
                [
                    K("hints/off"),
                    K("settings/buttons/screenshot"),
                    K("settings/buttons/home"),
                ],
            )
        };
        let hold = |field, value: i32| {
            Row::choice(
                field,
                "settings/overlay_time",
                value as usize,
                [
                    K("settings/overlay_zero_time"),
                    L("1"),
                    L("2"),
                    L("3"),
                    L("4"),
                    L("5"),
                ],
            )
        };
        screen.section(Some(K("settings/guide_key"))).extend([
            buttons(
                GuideButtons,
                "settings/guide_key_buttons",
                "settings/guide_key_setup_message",
                Some(g.guide_key_buttons.clone()),
            ),
            system(GuideSystem, g.guide_system_button),
        ]);
        screen.section(Some(K("settings/overlay"))).extend([
            hold(OverlayHold, g.overlay_hold_time),
            buttons(
                OverlayButtons,
                "settings/overlay_buttons",
                "settings/overlay_setup_message",
                g.overlay_buttons.clone(),
            ),
            system(OverlaySystem, g.overlay_system_button),
            Row::toggle(
                DisableSwipe,
                "settings/disable_overlay_swipe",
                g.disable_overlay_swipe,
            ),
        ]);
        screen.section(Some(K("settings/mouse_input"))).extend([
            hold(MouseHold, g.mouse_input_hold_time),
            buttons(
                MouseButtons,
                "settings/overlay_buttons",
                "settings/mouse_input_setup_message",
                Some(g.mouse_input_buttons.clone()),
            ),
        ]);
        s.add(
            screen.section(Some(K("settings/keyboard"))),
            stream::KEYBOARD,
        );
        s.add(screen.section(Some(K("settings/mouse"))), stream::MOUSE);
        s.add(
            screen.section(Some(K("artemis/settings/switch_motion"))),
            stream::MOTION,
        );
        screen
    }
    fn developer(&self) -> Screen {
        let mut screen = Screen::new(L(self.page.title()));
        let g = &self.settings.global;
        let options = screen.section(Some(L("Developer Options")));
        options.extend([
            Row::toggle(DebugView, "settings/debugging_view", g.write_log),
            Row::choice(
                DebugCorner,
                "settings/debug_stats_corner",
                g.debug_stats_corner as usize,
                [
                    K("settings/corner_top_left"),
                    K("settings/corner_top_right"),
                    K("settings/corner_bottom_left"),
                    K("settings/corner_bottom_right"),
                ],
            ),
        ]);
        #[cfg(feature = "switch-stream-startup")]
        if !self.caps.desktop {
            options.push(Row::new(
                AnimateStreamStartup,
                L("Animate stream startup"),
                Control::Toggle(g.animate_stream_startup),
            ));
        }
        #[cfg(feature = "switch-usb-probe")]
        screen.section(Some(L("USB"))).push(
            Row::action(UsbProbe, L("Test USB display link"))
                .with_detail(Some(L("Connect a PC with a USB data cable"))),
        );
        screen.section(Some(L("Logs"))).extend([
            Row::new(
                RecordLogs,
                L("Record Diagnostic Logs"),
                Control::Toggle(g.record_diag_logs),
            ),
            Row::action(UploadLogs, L("Review Diagnostic Logs"))
                .with_detail(Some(L("stream_diag + vpn"))),
            Row::action(ClearLogs, L("Clear Diagnostic Logs"))
                .with_detail(Some(L("Delete local logs"))),
        ]);
        screen
    }

    /// The Y action on a layout selector may only edit user layouts.
    pub fn edit_layout(&self, index: usize) -> Result<Effect, Error> {
        if self.page != Page::Controls
            || index < 2
            || index - 2 >= self.settings.mapping_layouts.len()
        {
            return Err(Error::Disabled);
        }
        Ok(Effect::EditLayout(index))
    }
    /// Finish "Create new" with the current interface language, then open its editor.
    pub fn create_layout(&mut self, catalog: &Catalog) -> Result<Effect, Error> {
        if self.page != Page::Controls {
            return Err(Error::Hidden);
        }
        let index = self.settings.mapping_layouts.len() + 2;
        self.settings.mapping_layouts.push(settings::MappingLayout {
            title: catalog.get("settings/keys_mapping_new_title").into(),
            mapping: Default::default(),
        });
        self.settings.global.current_mapping_layout = index as i32;
        Ok(Effect::EditLayout(index))
    }

    pub fn apply(&mut self, field: Field, edit: Edit) -> Result<Effect, Error> {
        self.screen().validate(field, &edit)?;
        let g = &mut self.settings.global;
        if self.page == Page::Mesh {
            return mesh::apply(g, &self.mesh, field, edit);
        }
        let z = &mut self.settings.zoom_pan;
        use Edit::*;
        match (field, edit) {
            (Language, Select(i)) => {
                g.app_locale = APP_LOCALES[i].0.into();
                return Ok(Effect::Restart);
            }
            (PairingName, Text(name)) => {
                let name = name.trim();
                if name.is_empty() || name.contains(char::is_control) {
                    return Err(Error::Invalid);
                }
                g.pairing_name = name.to_owned();
            }
            (Theme, Select(i)) => g.theme = THEMES[i].0,
            (ShowDeveloperOptions, Toggle(v)) => g.show_developer_options = v,
            (ShowFps, Toggle(v)) => self.settings.show_fps = v,
            (FpsPosition, Select(i)) => self.settings.fps_position = Some(i as u8),
            (PerformanceProfile, Select(i)) => {
                crate::scenarios::apply(self.settings, self.caps.external_nx, i)?
            }
            (JitterBuffer, Toggle(v)) => g.jitter_buffer = v,
            (SpikeBuffer, Toggle(v)) => g.spike_buffer = v,
            (GradualRelease, Toggle(v)) => g.gradual_release = v,
            (RubylightPhaseLock, Toggle(v)) => g.rubylight_phase_lock = v,
            (TripleBuffering, Toggle(v)) => g.disable_triple_buffer = !v,
            (EarlyImageAcquisition, Toggle(v)) => g.early_image_acquisition = v,
            #[cfg(feature = "switch-display-clock")]
            (VsyncAlignedPacing, Toggle(v)) => g.vsync_aligned_pacing = v,
            (AutoDisplayQueueRecovery, Toggle(v)) => g.auto_display_queue_recovery = v,
            (PreallocateFrames, Toggle(v)) => g.preallocate_frames = v,
            (Encryption, Toggle(v)) => g.stream_encryption = v,
            (InputPolling, Select(i)) => g.input_poll_hz = settings::INPUT_RATES[i],
            (RawUsbMouse, Toggle(v)) => g.raw_usb_mouse = v,
            (HostOs, Select(i)) => g.host_device_os = OS[i],
            (MappingLayout, Select(i)) => {
                if i == self.settings.mapping_layouts.len() + 2 {
                    return Ok(Effect::Action(MappingLayout));
                }
                g.current_mapping_layout = i as i32;
            }
            (GuideButtons, Buttons(v)) => g.guide_key_buttons = v,
            (OverlayButtons, Buttons(v)) => g.overlay_buttons = Some(v),
            (MouseButtons, Buttons(v)) => g.mouse_input_buttons = v,
            (GuideSystem, Select(i)) => system_button(
                &mut g.guide_system_button,
                g.overlay_system_button,
                i as i32,
            )?,
            (OverlaySystem, Select(i)) => system_button(
                &mut g.overlay_system_button,
                g.guide_system_button,
                i as i32,
            )?,
            (OverlayHold, Select(i)) => g.overlay_hold_time = i as i32,
            (MouseHold, Select(i)) => g.mouse_input_hold_time = i as i32,
            (DebugCorner, Select(i)) => g.debug_stats_corner = i as i32,
            (DisableSwipe, Toggle(v)) => g.disable_overlay_swipe = v,
            (ShowWebConfig, Toggle(v)) => g.show_host_web_config = v,
            (ShowPerformance, Toggle(v)) => g.show_performance_tab = v,
            #[cfg(feature = "switch-stream-startup")]
            (AnimateStreamStartup, Toggle(v)) => g.animate_stream_startup = v,
            (RecordLogs, Toggle(v)) => g.record_diag_logs = v,
            (DebugView, Toggle(v)) => {
                g.write_log = v;
                return Ok(Effect::DebugView(v));
            }
            #[cfg(feature = "switch-usb-probe")]
            (UsbProbe, Activate) => return Ok(Effect::Action(field)),
            (UploadLogs | ClearLogs, Activate) => return Ok(Effect::Action(field)),
            (Zoom, Slide(v)) => {
                z.zoom = 1. + 3. * v;
                *z = z.normalized();
            }
            (PanX | PanY, Slide(v)) => *z = z.with_pan(field == PanY, v * 2. - 1.),
            (ResetZoom, Activate) => *z = ZoomPan::default(),
            (f, e) => {
                let p = &mut self.settings.stream;
                let effect = stream::edit(p, self.caps, false, f, e)?;
                match f {
                    SwapAb => return Ok(Effect::SwapAb(p.swap_ui_ab)),
                    SwapXy => return Ok(Effect::SwapXy(p.swap_ui_xy)),
                    RememberZoom if !p.remember_zoom_pan => *z = ZoomPan::default(),
                    _ => return Ok(effect),
                }
            }
        }
        Ok(Effect::None)
    }
}
const THEMES: [(settings::Theme, &str); 5] = [
    (settings::Theme::AriaDark, "Aria Dark"),
    (settings::Theme::AriaLight, "Aria Light"),
    (settings::Theme::Pink, "Pink"),
    (settings::Theme::BorealisGrey, "Switch Light"),
    (settings::Theme::SwitchDark, "Switch Dark"),
];
const OS: [HostDeviceOs; 3] = [
    HostDeviceOs::Windows,
    HostDeviceOs::MacOs,
    HostDeviceOs::Linux,
];
fn system_button(target: &mut i32, other: i32, next: i32) -> Result<(), Error> {
    if next != 0 && next == other {
        return Err(Error::DuplicateSystemButton);
    }
    *target = next;
    Ok(())
}
