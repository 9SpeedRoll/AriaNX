use super::*;
use artemis_host::CommandShortcut;
use artemis_settings::{PointerMode, ScaleMode};

/// A disabled row is visible but skipped by controller navigation. Sliders use 0..=1.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub action: Action,
    pub title: String,
    pub detail: String,
    pub enabled: bool,
    pub progress: Option<f32>,
}

fn row(action: Action, title: impl Into<String>, detail: impl Into<String>) -> Row {
    Row {
        action,
        title: title.into(),
        detail: detail.into(),
        enabled: action != Action::Info,
        progress: None,
    }
}
fn battery_label(battery: pad::Battery) -> String {
    use pad::BatteryState::*;
    match (battery.state, battery.percentage) {
        (NotPresent, _) => "No battery".into(),
        (Unknown, _) | (_, 101..) => "Unknown".into(),
        (Charging, value) => format!("{value}% · Charging"),
        (Full, value) => format!("{value}% · Full"),
        (_, value) => format!("{value}%"),
    }
}

fn toggle(a: Action, title: &str, on: bool) -> Row {
    row(a, title, if on { "On" } else { "Off" })
}
fn slider(a: Action, title: &str, value: f32, text: String) -> Row {
    Row {
        progress: Some(value.clamp(0., 1.)),
        ..row(a, title, text)
    }
}
fn percent(a: Action, title: &str, value: f32) -> Row {
    slider(a, title, value, format!("{:.0}%", value * 100.))
}
pub const SWITCH_WINDOW: Shortcut = Shortcut {
    id: "switch_window",
    name: "Switch window",
    keys: &[0xa4, 9],
};

fn shortcut(s: Shortcut, os: pad::HostDeviceOs) -> Row {
    use pad::HostDeviceOs::*;
    let mut keys = String::new();
    for &key in s.keys {
        if !keys.is_empty() {
            keys.push('+');
        }
        let label = match (os, key) {
            (MacOS, 0x5b) => "Command",
            (Linux, 0x5b) => "Super",
            (_, 0x5b) => "Win",
            (MacOS, 0xa4) => "Option",
            (_, 0xa4) => "Alt",
            (_, 0xa2) => "Ctrl",
            (_, 0xa0) => "Shift",
            (_, 0x25) => "Left",
            (_, 0x27) => "Right",
            (_, 0x1b) => "Esc",
            (_, 0x09) => "Tab",
            (_, 0x0d) => "Enter",
            (_, 0x20) => "Space",
            _ => {
                keys.push_str(&pad::key_symbol(key).unwrap_or_else(|| format!("0x{key:X}")));
                continue;
            }
        };
        keys.push_str(label);
    }
    row(Action::Shortcut(s), s.name, keys)
}
fn buttons(values: &[i32]) -> String {
    if values.is_empty() {
        "Off".into()
    } else {
        format!("{} buttons", values.len())
    }
}

impl Overlay {
    /// Match the stream's packet type. Multi-touch emulates a mouse when
    /// the host did not negotiate native touch. Both absolute modes send mouse events.
    pub fn pointer_warning(&self, native_touch: bool) -> Option<&'static str> {
        let touch = match self.live.profile.pointer_mode {
            PointerMode::Disabled => return None,
            PointerMode::Multitouch => native_touch,
            _ => false,
        };
        self.host.denies_pointer_input(touch).then_some(if touch {
            "Host denies touch input"
        } else {
            "Host denies mouse input"
        })
    }

    pub fn rows(&self) -> Vec<Row> {
        let mut rows = self.menu_rows();
        // B and the footer's Back already leave a submenu. Keep the row only
        // where it is all there is to focus.
        if rows.iter().any(|r| r.enabled && r.title != "Back") {
            rows.retain(|r| r.action != Action::Back || r.title != "Back");
        }
        for row in &mut rows {
            if row.action == Action::Open(Page::Mouse) && self.host.denies_pointer_input(false) {
                row.detail = "Host denies mouse input".into();
            }
        }
        if let Some((action, message)) = self.feedback {
            if let Some(row) = rows.iter_mut().find(|r| r.action == action) {
                row.detail = message.into();
            }
        }
        rows
    }

    pub(crate) fn menu_rows(&self) -> Vec<Row> {
        use Action::*;
        let l = &self.live;
        let p = &l.profile;
        let server = &self.host;
        let count = format!("{} / {}", self.count(), pad::MAX_CONTROLLERS);
        let command = |index| Command {
            index,
            generation: self.generation,
        };
        let back = || row(Back, "Back", "");
        let pointer = || {
            let mode = ["Touchpad", "Touchscreen", "Direct mouse", "Off"][p.pointer_mode.choice()];
            row(Pointer, "Pointer mode", mode)
        };
        match self.page {
            Page::Quick => {
                let mut rows = vec![
                    row(Open(Page::Keyboard), "Show keyboard", ""),
                    row(Open(Page::Mouse), "Mouse mode", ""),
                    pointer(),
                    slider(
                        Volume,
                        "Volume",
                        p.volume as f32 / self.max_volume(),
                        format!("{}%", p.volume),
                    ),
                    shortcut(pad::close_window(self.os), self.os),
                    row(
                        Open(Page::Shortcuts),
                        "Host shortcuts",
                        "Send keyboard shortcuts to the host",
                    ),
                ];
                if !self.can_quit() || !p.terminate_app_on_disconnect {
                    rows.push(row(
                        Confirm { quit: false },
                        "Disconnect",
                        "Keep PC session",
                    ));
                }
                if self.can_quit() {
                    rows.push(row(
                        Open(Page::ConfirmQuit),
                        "Disconnect & end session",
                        "Quit on PC",
                    ));
                }
                rows.push(row(Open(Page::More), "More", "Touch screen & commands"));
                rows
            }
            Page::More => {
                let mut rows = Vec::new();
                if server.paired && server.can_send_commands() {
                    for (kind, title) in [
                        (CommandShortcut::Restart, "Restart server"),
                        (CommandShortcut::ResetDisplay, "Reset display"),
                    ] {
                        if let Some(i) = server.command_shortcut(kind) {
                            rows.push(row(command(i), title, &server.commands()[i as usize]));
                        }
                    }
                    rows.push(row(
                        Open(Page::Commands),
                        "Server commands",
                        "Run a command advertised by the server",
                    ));
                }
                rows.push(toggle(
                    Touch,
                    "Touch screen",
                    p.pointer_mode != PointerMode::Disabled,
                ));
                rows.push(back());
                rows
            }
            Page::Shortcuts => pad::shortcut_menu(self.os)
                .into_iter()
                .filter(|s| s.id != "close_window")
                .chain([if self.os == pad::HostDeviceOs::MacOS {
                    pad::Shortcut {
                        name: "Switch app",
                        keys: &[0x5b, 9],
                        ..SWITCH_WINDOW
                    }
                } else {
                    SWITCH_WINDOW
                }])
                .map(|s| shortcut(s, self.os))
                .chain([back()])
                .collect(),
            Page::Commands => server
                .commands()
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    // Preserve wire indices even for empty entries.
                    if name.trim().is_empty() {
                        row(Info, "Unnamed command", "")
                    } else {
                        row(command(i as u8), name, "")
                    }
                })
                .chain([back()])
                .collect(),
            Page::Options => {
                let mut rows = vec![
                    row(Open(Page::MouseOptions), "Mouse", ""),
                    row(Open(Page::KeyboardOptions), "Keyboard", ""),
                    row(Open(Page::Controllers), "Controllers", count),
                ];
                if server.paired && server.capabilities().clipboard_sync {
                    rows.push(row(
                        Open(Page::Clipboard),
                        "Clipboard",
                        "Fetch, edit or paste text",
                    ));
                }
                rows.extend([
                    row(Open(Page::PictureOptions), "Picture", ""),
                    row(LowLatency, "Frame pacing", p.pacing_preset().label()),
                    toggle(
                        Amplification,
                        "Volume amplification",
                        p.volume_amplification,
                    ),
                ]);
                rows
            }
            Page::MouseOptions => {
                let mut rows = vec![
                    slider(
                        MouseSpeed,
                        "Mouse speed",
                        p.mouse_speed_multiplier as f32 / 100.,
                        format!("{:.1}x", l.mouse_settings().speed()),
                    ),
                    slider(
                        MouseWheelSpeed,
                        "USB wheel speed",
                        p.mouse_wheel_percent as f32 / 100.,
                        format!("{}%", p.mouse_wheel_percent),
                    ),
                ];
                if matches!(p.pointer_mode.choice(), 0 | 2) {
                    rows.push(row(
                        Open(Page::PointerOptions),
                        "Advanced pointer options",
                        "",
                    ));
                }
                rows.extend([
                    row(
                        MouseHold,
                        "Mouse hold time",
                        if l.mouse_hold == 0 {
                            "Immediate".into()
                        } else {
                            format!("{} s", l.mouse_hold)
                        },
                    ),
                    row(MouseButtons, "Mouse buttons", buttons(&l.mouse_buttons)),
                    toggle(SwapMouseButtons, "Swap mouse buttons", p.swap_mouse_keys),
                    toggle(SwapMouseSticks, "Swap mouse sticks", p.swap_mouse_sticks),
                    toggle(InvertScroll, "Invert scrolling", p.swap_mouse_scroll),
                    back(),
                ]);
                rows
            }
            Page::KeyboardOptions => vec![
                row(
                    KeyboardType,
                    "Keyboard layout",
                    match p.keyboard_type {
                        1 => "Full",
                        2 => "Numpad",
                        3 => "Compact+",
                        _ => "Compact",
                    },
                ),
                row(
                    KeyboardLocale,
                    "Keyboard language",
                    crate::keyboard::locale_name(p.keyboard_locale as usize),
                ),
                row(
                    KeyboardFingers,
                    "Keyboard gesture",
                    match p.keyboard_fingers {
                        3..=5 => format!("{} fingers", p.keyboard_fingers),
                        _ => "Off".into(),
                    },
                ),
                back(),
            ],
            Page::PictureOptions => {
                let mut rows = vec![toggle(
                    FullRange,
                    "Force full range",
                    p.force_full_range_video,
                )];
                if self.caps.upscaling {
                    rows.push(row(
                        Upscaling,
                        "Upscaling",
                        match p.upscaling_mode {
                            2 => "FSR1",
                            3 => "SGSR1",
                            4 => "NIS",
                            _ => "Off",
                        },
                    ));
                    let on = matches!(p.upscaling_mode, 2..=4);
                    rows.push(Row {
                        enabled: on,
                        ..toggle(Dithering, "Dithering", p.dithering)
                    });
                    if on && p.dithering {
                        rows.push(slider(
                            DitherStrength,
                            "Dithering strength",
                            (p.dithering_strength - 1.) / 9.,
                            format!("{:.1}", p.dithering_strength),
                        ));
                    }
                    rows.push(toggle(Rcas, "RCAS sharpening", p.rcas));
                    if p.rcas {
                        rows.push(percent(
                            RcasStrength,
                            "Sharpening strength",
                            p.rcas_strength,
                        ));
                    }
                }
                rows.push(back());
                rows
            }
            Page::PointerOptions => {
                let option = match p.pointer_mode {
                    PointerMode::NaturalTrackpad | PointerMode::GamingTrackpad => toggle(
                        TrackpadGaming,
                        "Gaming trackpad",
                        p.pointer_mode == PointerMode::GamingTrackpad,
                    ),
                    PointerMode::Absolute | PointerMode::AbsoluteSwapped => toggle(
                        SwapDirectButtons,
                        "Swap direct mouse buttons",
                        p.pointer_mode == PointerMode::AbsoluteSwapped,
                    ),
                    _ => return vec![back()],
                };
                vec![option, back()]
            }
            Page::Controllers => {
                let mut rows = vec![
                    row(Connected, "Connected controllers", count),
                    row(Open(Page::Diagnostics), "Controller diagnostics", ""),
                    percent(Rumble, "Rumble force", p.rumble_force),
                    toggle(SwapStick, "Swap stick and D-pad", p.swap_stick_to_dpad),
                    toggle(SwapAb, "Swap A/B", p.swap_ui_ab),
                    toggle(SwapXy, "Swap X/Y", p.swap_ui_xy),
                    row(GuideButtons, "Guide buttons", buttons(&l.guide_buttons)),
                ];
                if self.caps.switch_system_buttons {
                    rows.push(row(
                        GuideSystem,
                        "Guide system button",
                        match l.guide_system {
                            1 => "Capture",
                            2 => "Home",
                            _ => "Off",
                        },
                    ));
                }
                rows.push(back());
                rows
            }
            Page::Diagnostics => {
                let mut rows = Vec::new();
                if self.count() > 0 {
                    rows.push(row(
                        Slot,
                        "Controller slot",
                        format!("P{}", self.slot() + 1),
                    ));
                    if let Some(d) = self.diagnostics {
                        rows.extend([
                            row(Info, "Controller", format!("{:?}", d.identity)),
                            row(Info, "Battery", battery_label(d.battery)),
                            row(
                                Info,
                                "Buttons and triggers",
                                format!("{:#06x} · {:?}", d.state.flags, d.state.triggers),
                            ),
                            row(
                                Info,
                                "Sticks",
                                format!("{:?} · {:?}", d.state.left, d.state.right),
                            ),
                            row(
                                Info,
                                "Motion",
                                format!(
                                    "{:.0} Hz · {} dropped",
                                    d.sample_rate_hz, d.dropped_samples
                                ),
                            ),
                            row(Info, "Last rumble", format!("{:?}", d.last_rumble)),
                        ]);
                    }
                    rows.extend([
                        row(RumbleTest, "Test both motors", "250 ms"),
                        row(RumbleAll, "Test all controllers", "250 ms"),
                    ]);
                } else {
                    rows.push(row(Info, "No controllers connected", ""));
                }
                rows.push(back());
                rows
            }
            Page::Clipboard => {
                let mut rows = vec![row(
                    Info,
                    "Clipboard",
                    format!("{} bytes", self.clipboard.len()),
                )];
                let mut add = |a, title| {
                    rows.push(Row {
                        enabled: self.pending.is_none(),
                        ..row(a, title, "")
                    })
                };
                if server.can_read_clipboard() {
                    add(Fetch, "Fetch from host");
                }
                add(Edit, "Edit text");
                if server.can_write_clipboard() {
                    add(Upload, "Upload");
                    add(Paste, "Upload and paste");
                }
                rows.push(back());
                rows
            }
            Page::Display => {
                let z = l.zoom;
                vec![
                    row(Rotate, "Rotation", format!("{}°", l.rotation as u16)),
                    row(
                        Scale,
                        "Scale mode",
                        match p.scale_mode {
                            ScaleMode::Fit => "Fit",
                            ScaleMode::Fill => "Fill",
                            ScaleMode::Stretch => "Stretch",
                        },
                    ),
                    toggle(Remember, "Remember zoom and pan", p.remember_zoom_pan),
                    slider(Zoom, "Zoom", (z.zoom - 1.) / 3., format!("{:.1}x", z.zoom)),
                    slider(
                        PanX,
                        "Horizontal pan",
                        (z.pan_x + 1.) / 2.,
                        format!("{:.2}", z.pan_x),
                    ),
                    slider(
                        PanY,
                        "Vertical pan",
                        (z.pan_y + 1.) / 2.,
                        format!("{:.2}", z.pan_y),
                    ),
                    row(ResetZoom, "Reset zoom and pan", ""),
                ]
            }
            Page::Performance => self.performance_rows(),
            Page::ConfirmQuit => {
                // Default to Back. Recheck the live grant before exposing the action.
                let mut rows = vec![row(Back, "Cancel", "Unsaved work may be lost")];
                if self.can_quit() {
                    rows.push(row(
                        Confirm { quit: true },
                        "Disconnect & end session",
                        "Quit on PC",
                    ));
                }
                rows
            }
            Page::Mouse | Page::Keyboard | Page::Closed => vec![],
        }
    }

    fn live_readings(&self, rows: &mut Vec<Row>) {
        use Action::Info;
        if let Some(m) = &self.metrics {
            for (title, value) in [
                ("Bitrate", &m.network),
                ("Receive latency", &m.receive),
                ("Decode latency", &m.decode),
                ("Render latency", &m.render),
                ("GPU render", &m.gpu),
                ("Packet loss", &m.packet_loss),
                ("Host FPS", &m.host_fps),
                ("Received FPS", &m.received_fps),
                ("Decoded FPS", &m.decoded_fps),
                ("Rendered FPS", &m.fps),
                ("Post-processing", &m.post_process),
                ("Frame queue", &m.frame_queue),
                ("Presentation", &m.presentation),
            ] {
                rows.push(row(Info, title, value));
            }
            if let Some(rate) = &m.rtp_fps {
                rows.push(row(Info, "Source FPS (RTP)", rate));
            }
        } else {
            rows.push(row(
                Info,
                "Configured bitrate",
                format!("{} kbps", self.live.profile.bitrate_kbps),
            ));
        }
        rows.extend(
            self.platform
                .iter()
                .map(|(title, value)| row(Info, title, value)),
        );
        rows.push(row(
            Info,
            "Video codec",
            self.video_codec.unwrap_or("Waiting for video"),
        ));
    }

    fn performance_rows(&self) -> Vec<Row> {
        use Action::*;
        if let Some(page) = &self.results {
            let mut rows = Vec::new();
            for (i, mode) in page.columns.iter().take(page.details.len()).enumerate() {
                rows.push(row(
                    ModeDetails(i),
                    &mode[0],
                    if self.detail == Some(i) {
                        "Viewing"
                    } else {
                        "Details"
                    },
                ));
            }
            if self.detail.is_some() {
                rows.push(row(Results, "Back to comparison", ""));
                return rows;
            }
            if page.kind != crate::ResultKind::Current {
                rows.push(row(OlderRun, "Older run", ""));
                rows.push(row(NewerRun, "Newer run", ""));
            }
            rows.push(row(Results, "Back to live stats", ""));
            return rows;
        }
        let mut rows = Vec::new();
        if self.dashboard_details.is_none() {
            self.live_readings(&mut rows);
        }
        let b = &self.benchmark;
        let diagnostics = [
            (
                DrainTest,
                "Drain / refill test",
                "Cancel drain / refill",
                "Skips + repeats",
            ),
            (
                RecoveryTest,
                "Recovery + phase test",
                "Cancel recovery + phase",
                "May skip frames",
            ),
            (
                BacklogProbe,
                "GPU backlog probe",
                "Cancel GPU probe",
                "Skips + repeats",
            ),
            (
                BacklogSearch,
                "GPU rotation test",
                "Cancel rotation test",
                "Gap and redraw",
            ),
        ];
        // A resumed stream has a new overlay and no prior row selection.
        let selected = if matches!(
            self.comparison_status,
            ComparisonStatus::ProbeRunning { attempt: 1.., .. }
        ) {
            diagnostics[3]
        } else {
            diagnostics[self.diagnostic]
        };
        if self.comparison_status.running() {
            rows.push(row(
                ComparePacing,
                if matches!(
                    self.comparison_status,
                    ComparisonStatus::DrainRunning { .. } | ComparisonStatus::ProbeRunning { .. }
                ) {
                    selected.2
                } else {
                    "Cancel comparison"
                },
                self.comparison_status.detail(),
            ));
        } else if self.comparison_status == ComparisonStatus::DrainSaving {
            rows.push(row(Info, selected.1, self.comparison_status.detail()));
        } else {
            rows.extend([
                if b.running() {
                    row(StopBenchmark, "Stop benchmark", "")
                } else {
                    row(StartBenchmark, "Start benchmark", "")
                },
                Row {
                    enabled: b.can_save() && self.caps.benchmark_export,
                    ..row(ViewBenchmark, "View benchmark", "")
                },
                Row {
                    enabled: b.can_save() && self.caps.benchmark_export,
                    ..row(SaveBenchmark, "Save benchmark", "")
                },
                Row {
                    enabled: b.can_reset(),
                    ..row(ResetBenchmark, "Reset benchmark", "")
                },
            ]);
            if self.caps.benchmark_export && !b.running() {
                rows.push(row(BenchmarkHistory, "Benchmark history", ""));
                let drain_saved = self.comparison_status == ComparisonStatus::DrainSaved;
                rows.push(row(
                    ComparePacing,
                    "Compare all 4 modes",
                    if drain_saved {
                        ComparisonStatus::Idle.detail()
                    } else {
                        self.comparison_status.detail()
                    },
                ));
                if self.caps.drain_test
                    && self.live.profile.fps == 60
                    && self.comparison_status != ComparisonStatus::Saving
                {
                    for (action, title, _, warning) in diagnostics {
                        let status = if drain_saved && action == selected.0 {
                            "Saved"
                        } else if action == BacklogSearch {
                            "1m 10s, no resets"
                        } else if action == BacklogProbe {
                            "1m 10s"
                        } else {
                            "2m 40s"
                        };
                        rows.push(row(action, title, format!("{status} · {warning}")));
                    }
                }
                rows.push(row(Results, "Comparison history", ""));
            }
        }
        if let Some(details) = &self.dashboard_details {
            rows.extend(
                details
                    .iter()
                    .map(|(title, value)| row(Info, *title, value)),
            );
        }
        rows.push(toggle(ShowFps, "Show FPS and latency", self.live.show_fps));
        if self.live.show_fps {
            let positions = [
                "Top left",
                "Top center",
                "Top right",
                "Middle left",
                "Center",
                "Middle right",
                "Bottom left",
                "Bottom center",
                "Bottom right",
            ];
            rows.push(row(
                FpsPosition,
                "FPS position",
                positions[self.live.fps_position as usize],
            ));
        }
        if self.developer {
            rows.extend([
                toggle(Logs, "Show logs", self.live.logs),
                toggle(Debug, "Debug info", self.live.debug),
            ]);
        }
        rows
    }
}
