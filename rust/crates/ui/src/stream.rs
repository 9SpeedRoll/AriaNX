//! Controls shared by SettingsTab and ProfileEditorDialog.
use crate::{
    Capabilities, Control, Edit, Effect, Error,
    Field::{self, *},
    Label::{self, Frontend as F, Key as K, Literal as L, Value as V},
    Row,
};
use artemis_locale::KEYBOARD_LOCALES;
use artemis_settings::{self as settings, Profile, FRAME_RATES};
use settings::{AspectRatio as Aspect, PointerMode, ScaleMode, VideoCodec};

const HEIGHTS: [i32; 8] = [-1, 360, 480, 540, 720, 1080, 1440, 2160];
const HIGH_FRAME_RATES: [i32; 3] = [144, 165, 240];

fn heights() -> &'static [i32] {
    &HEIGHTS[..if settings::limits().desktop { 8 } else { 7 }]
}

/// The Switch's rates, then the ones only a PC display can show.
fn frame_rates() -> Vec<i32> {
    let mut rates = FRAME_RATES.to_vec();
    if settings::limits().desktop {
        rates.extend(HIGH_FRAME_RATES);
    }
    rates
}
const QUEUES: [i32; 5] = [1, 2, 3, 4, 5];
const SCALES: [i32; 4] = [50, 75, 100, 200];
const THREADS: [i32; 4] = [0, 2, 3, 4];
const MODES: [i32; 4] = [0, 2, 3, 4];
const PACKETS: [i32; 4] = [0, 1024, 1346, 1392];
const FINGERS: [i32; 4] = [3, 4, 5, -1];
const SCALE_MODES: [ScaleMode; 3] = [ScaleMode::Fit, ScaleMode::Fill, ScaleMode::Stretch];
const CODECS: [VideoCodec; 3] = [VideoCodec::H264, VideoCodec::H265, VideoCodec::Av1];

pub(crate) fn index<T: PartialEq>(options: &[T], value: T, fallback: usize) -> usize {
    options.iter().position(|v| *v == value).unwrap_or(fallback)
}

// Global settings can carry a valid legacy value between C++ presets.
// Keep that choice visible and selectable, without inventing new presets
// for fresh installations or the named profile editor.
fn choices(presets: &[i32], current: i32, named: bool) -> Vec<i32> {
    let mut values = presets.to_vec();
    if !named && current > 0 {
        if let Err(i) = values.binary_search(&current) {
            values.insert(i, current);
        }
    }
    values
}

/// BitrateSteps.cpp uses a zero-anchored grid on both sides of 20 Mbps.
pub fn bitrate_from_progress(progress: f32) -> i32 {
    let limits = settings::limits();
    let progress = progress.clamp(0., 1.);
    // A PC slider reaches five times further, so it is squared to keep the
    // common low rates easy to pick.
    let progress = if limits.desktop {
        progress * progress
    } else {
        progress
    };
    let raw = 500 + (progress * (limits.max_bitrate_kbps - 500) as f32).round() as i32;
    let step = bitrate_step(raw);
    ((raw + step / 2) / step) * step
}
pub(crate) fn bitrate_step(kbps: i32) -> i32 {
    match kbps {
        ..20000 => 500,
        100_000.. if settings::limits().desktop => 5000,
        _ => 1000,
    }
}
pub fn bitrate_progress(kbps: i32) -> f32 {
    let limits = settings::limits();
    let linear = (kbps.clamp(500, limits.max_bitrate_kbps) - 500) as f32
        / (limits.max_bitrate_kbps - 500) as f32;
    if limits.desktop {
        linear.sqrt()
    } else {
        linear
    }
}

/// Rounded to a value the slider can also select.
fn recommended_bitrate(p: &Profile, caps: Capabilities) -> i32 {
    bitrate_from_progress(bitrate_progress(p.recommended_bitrate_kbps(caps.screen)))
}

pub(crate) struct Stream<'a> {
    pub p: &'a Profile,
    pub caps: Capabilities,
    pub named: bool,
}

pub(crate) const PACING: &[Field] = &[LowLatency, QueueSize];
pub(crate) const NETWORK: &[Field] = &[PreventPacketLoss, PacketSize, AdaptiveSocketBuffer];
pub(crate) const CUSTOM: &[Field] = &[CustomResolution, CustomWidth, CustomHeight];
pub(crate) const IMAGE: &[Field] = &[
    Dithering,
    DitheringStrength,
    Upscaling,
    FsrPreset,
    Rcas,
    RcasStrength,
];
pub(crate) const KEYBOARD: &[Field] = &[KeyboardType, KeyboardLocale, KeyboardFingers];
pub(crate) const MOUSE: &[Field] = &[
    Pointer,
    GamingTrackpad,
    SwapDirectButtons,
    SwapMouseKeys,
    SwapScroll,
    SwapMouseSticks,
    MouseSpeed,
    MouseWheelSpeed,
];
pub(crate) const MOTION: &[Field] = &[ControllerType, ForwardMotion, ConsoleFallback];

impl Stream<'_> {
    pub fn add(&self, rows: &mut Vec<Row>, fields: &[Field]) {
        rows.extend(fields.iter().filter_map(|&f| self.row(f)))
    }

    fn row(&self, f: Field) -> Option<Row> {
        let p = self.p;
        let named = self.named;
        let toggle = |key, value| Row::toggle(f, key, value);
        let slider = |key, progress, detail| Row::slider(f, key, progress, detail);
        let percent = |value: f32| {
            if named {
                format!("{:.0}%", value * 100.)
            } else {
                format!("{}%", (value * 100.).round() as i32)
            }
        };
        let upscaling = p.upscaling_mode != 0;
        Some(match f {
            Fps if named => Row::choice(
                f,
                "settings/fps",
                p.frame_rate_preset_index(),
                settings::frame_rate_presets()
                    .iter()
                    .map(|x| L(x.2))
                    .collect::<Vec<_>>(),
            ),
            Fps => Row::choice(
                f,
                "settings/fps",
                index(&frame_rates(), p.fps, 0),
                frame_rates()
                    .into_iter()
                    .map(|n| V(n.to_string()))
                    .collect::<Vec<_>>(),
            ),
            Resolution => {
                let heights = choices(heights(), p.resolution_height, named);
                Row::choice(
                    f,
                    "settings/resolution",
                    index(&heights, p.resolution_height, 4),
                    heights
                        .into_iter()
                        .map(|h| match h {
                            -1 => K("settings/resolution_native"),
                            _ => V(format!("{h}p")),
                        })
                        .collect::<Vec<_>>(),
                )
            }
            LagWarning if !self.caps.desktop && p.high_resolution_may_lag() => Row::new(
                f,
                K("settings/resolution_high_warning"),
                Control::ReadOnly(None),
            ),
            AspectRatio => Row::choice(
                f,
                "settings/aspect_ratio",
                usize::from(p.aspect_ratio == Aspect::Standard),
                [
                    K("settings/aspect_ratio_16_9"),
                    K("settings/aspect_ratio_4_3"),
                ],
            ),
            NativeScale if p.resolution_height < 0 => Row::choice(
                f,
                "settings/resolution_scale",
                index(&SCALES, p.native_resolution_scale, 2),
                [L("0.5x"), L("0.75x"), L("1.0x"), L("2.0x")],
            ),
            Codec => Row::choice(
                f,
                "settings/video_codec",
                index(&CODECS, p.video_codec, 0),
                if named {
                    [L("H.264"), L("H.265"), L("AV1")]
                } else {
                    [K("settings/h264"), K("settings/h265"), K("settings/av1")]
                },
            ),
            Hdr if self.caps.hdr => toggle("settings/request_hdr", p.request_hdr),
            DecoderThreads => Row::new(
                f,
                F("Software decoder threads"),
                Control::Choice {
                    selected: index(&THREADS, p.decoder_threads, 3),
                    options: vec![K("settings/zero_threads"), L("2"), L("3"), L("4")],
                },
            ),
            Hardware if !self.caps.desktop => {
                toggle("settings/use_hw_decoding", p.use_hw_decoding).enabled(false)
            }
            Bitrate => slider(
                "settings/video_bitrate",
                bitrate_progress(p.bitrate_kbps),
                format!("{:.1} Mbps", p.bitrate_kbps as f64 / 1000.),
            ),
            RecommendedBitrate => {
                let kbps = recommended_bitrate(p, self.caps);
                // Keep the row after it is accepted so focus does not jump.
                let title = if p.bitrate_kbps == kbps {
                    "Using recommended bitrate"
                } else {
                    "Use recommended bitrate"
                };
                Row::action(f, F(title))
                    .with_detail(Some(V(format!("{:.1} Mbps", kbps as f64 / 1000.))))
            }
            Dithering => toggle("settings/dithering", p.dithering).enabled(named || upscaling),
            DitheringStrength if p.dithering && (named || upscaling) => slider(
                "settings/dithering",
                (p.dithering_strength - 1.) / 9.,
                if named {
                    format!("{:.1}", p.dithering_strength)
                } else {
                    format!("{}", p.dithering_strength as i32)
                },
            ),
            Upscaling => Row::choice(
                f,
                "settings/upscaling",
                index(&MODES, p.upscaling_mode, 0),
                [K("hints/off"), L("FSR1"), L("SGSR1"), L("NIS")],
            ),
            FsrPreset if named => Row::choice(
                f,
                "artemis/settings/fsr_preset",
                p.fsr_preset as usize,
                [
                    K("hints/off"),
                    K("artemis/settings/fsr_preset_performance"),
                    K("artemis/settings/fsr_preset_balanced"),
                    K("artemis/settings/fsr_preset_quality"),
                ],
            )
            .enabled(upscaling),
            Rcas => toggle("settings/rcas_sharpening", p.rcas),
            RcasStrength if p.rcas => slider(
                "settings/rcas_sharpening",
                p.rcas_strength,
                percent(p.rcas_strength),
            ),
            // Audren is the Switch audio driver. A PC has nothing to choose.
            AudioBackend if !self.caps.desktop => {
                Row::choice(f, "settings/audio_backend", 0, [L("Audren")]).enabled(!named)
            }
            Sops => toggle("settings/usops", p.sops),
            PlayAudio => toggle("settings/paop", p.play_audio_on_pc),
            AudioConfiguration => Row::choice(
                f,
                "settings/stream_audio_configuration",
                p.stream_audio_configuration as usize,
                [K("settings/audio_stereo"), K("settings/audio_51_surround")],
            ),
            TerminateApp => toggle(
                "settings/terminate_app_on_disconnect",
                p.terminate_app_on_disconnect,
            ),
            Amplification => toggle("settings/volume_amplification", p.volume_amplification),
            Volume if named => slider(
                "streaming/volume",
                p.volume as f32 / 100.,
                format!("{}%", p.volume),
            ),
            CustomResolution => toggle(
                "artemis/settings/use_custom_resolution",
                p.custom_resolution_enabled,
            ),
            CustomWidth | CustomHeight if p.custom_resolution_enabled => {
                let width = f == CustomWidth;
                let (key, current) = if width {
                    ("artemis/settings/custom_width", p.custom_width)
                } else {
                    ("artemis/settings/custom_height", p.custom_height)
                };
                // Written from the clamp itself, so the two cannot drift apart.
                let (min, max) = custom_range(width, self.caps.desktop);
                Row::new(
                    f,
                    K(key),
                    Control::Number {
                        current,
                        digits: if named { 5 } else { 4 },
                        hint: (!named).then(|| V(format!("{min} - {max}"))),
                    },
                )
            }
            FullRange => toggle(
                "artemis/settings/force_full_range",
                p.force_full_range_video,
            ),
            PreventPacketLoss => toggle(
                "artemis/settings/prevent_packet_loss",
                p.prevent_packet_loss,
            ),
            LowLatency => Row::new(
                f,
                F("Frame pacing"),
                Control::Choice {
                    selected: index(&settings::PacingPreset::ALL, p.pacing_preset(), 3),
                    options: settings::PacingPreset::ALL
                        .into_iter()
                        .map(|v| F(v.label()))
                        .collect(),
                },
            ),
            QueueSize => {
                let depths = choices(&QUEUES, p.frames_queue_size, named);
                Row::choice(
                    f,
                    "artemis/settings/frames_queue_size",
                    index(&depths, p.frames_queue_size, 0),
                    depths
                        .into_iter()
                        .map(|n| V(n.to_string()))
                        .collect::<Vec<_>>(),
                )
            }
            AdaptiveSocketBuffer => Row::new(
                f,
                F("Adaptive socket buffer"),
                Control::Toggle(p.adaptive_socket_buffer && self.caps.external_nx),
            )
            .enabled(self.caps.external_nx),
            PacketSize => Row::choice(
                f,
                "artemis/settings/packet_size",
                index(&PACKETS, p.packet_size, 4),
                [
                    K("artemis/settings/packet_size_auto"),
                    L("1024"),
                    L("1346"),
                    L("1392"),
                    K("artemis/settings/packet_size_custom"),
                ],
            )
            .with_detail((named && p.packet_size > 0).then(|| V(p.packet_size.to_string()))),
            Scale => Row::choice(
                f,
                "artemis/settings/video_scale_mode",
                index(&SCALE_MODES, p.scale_mode, 1),
                [
                    K("artemis/settings/fit"),
                    K("artemis/settings/fill"),
                    K("artemis/settings/stretch"),
                ],
            ),
            RememberZoom => toggle("artemis/settings/remember_zoom_pan", p.remember_zoom_pan),
            ControllerType => Row::new(
                f,
                F("Controller type"),
                Control::Choice {
                    selected: usize::from(p.playstation_controller),
                    options: vec![L("Xbox"), L("PlayStation")],
                },
            ),
            ForwardMotion => toggle(
                "artemis/settings/forward_motion",
                p.playstation_controller && p.forward_motion,
            )
            .enabled(p.playstation_controller),
            ConsoleFallback => toggle(
                "artemis/settings/console_motion_fallback",
                p.playstation_controller
                    && p.forward_motion
                    && p.console_motion_fallback
                    && self.caps.console_motion,
            )
            .enabled(p.playstation_controller && p.forward_motion && self.caps.console_motion),
            SwapAb => toggle("settings/swap_ui_ab", p.swap_ui_ab),
            SwapXy => toggle("settings/swap_ui_xy", p.swap_ui_xy),
            DeadzoneLeft | DeadzoneRight => {
                let (key, value) = if f == DeadzoneLeft {
                    ("settings/deadzone/stick_left", p.deadzone_left)
                } else {
                    ("settings/deadzone/stick_right", p.deadzone_right)
                };
                Row::new(
                    f,
                    K(key),
                    Control::Number {
                        current: (value * 100.).round() as i32,
                        digits: if named { 3 } else { 2 },
                        hint: (!named).then_some(K("settings/deadzone/input_hint")),
                    },
                )
                .with_detail(Some(if named || value > 0. {
                    V(percent(value))
                } else {
                    K("hints/off")
                }))
            }
            Rumble => slider(
                "settings/rumble_force",
                p.rumble_force,
                percent(p.rumble_force),
            ),
            SwapStick => toggle("settings/swap_stick_to_dpad", p.swap_stick_to_dpad),
            KeyboardType => Row::choice(
                f,
                "settings/keyboard_type",
                p.keyboard_type as usize,
                [
                    K("settings/keyboard_compact"),
                    K("settings/keyboard_fullsized"),
                    K("settings/keyboard_numpad"),
                    L("Compact+"),
                ],
            ),
            KeyboardLocale => Row::choice(
                f,
                "settings/keyboard_layout",
                p.keyboard_locale as usize,
                KEYBOARD_LOCALES.map(L),
            ),
            // Profile normalization turns Off (-1) into zero on save.
            KeyboardFingers => Row::choice(
                f,
                "settings/keyboard_fingers",
                index(
                    &FINGERS,
                    p.keyboard_fingers,
                    if p.keyboard_fingers == 0 { 3 } else { 0 },
                ),
                [L("3"), L("4"), L("5"), K("hints/off")],
            ),
            Pointer => Row::choice(
                f,
                "artemis/overlay/pointer_mode",
                p.pointer_mode.choice(),
                [
                    F("Touchpad"),
                    F("Touchscreen"),
                    F("Direct mouse"),
                    K("hints/off"),
                ],
            ),
            GamingTrackpad if p.pointer_mode.choice() == 0 => Row::new(
                f,
                F("Gaming trackpad"),
                Control::Toggle(p.pointer_mode == PointerMode::GamingTrackpad),
            ),
            SwapDirectButtons if p.pointer_mode.choice() == 2 => Row::new(
                f,
                F("Swap direct mouse buttons"),
                Control::Toggle(p.pointer_mode == PointerMode::AbsoluteSwapped),
            ),
            SwapMouseKeys => toggle("settings/swap_mouse_keys", p.swap_mouse_keys),
            SwapScroll => toggle("settings/swap_mouse_scroll", p.swap_mouse_scroll),
            SwapMouseSticks => toggle("settings/swap_mouse_sticks", p.swap_mouse_sticks),
            MouseWheelSpeed => Row::new(
                f,
                F("USB wheel speed"),
                Control::Slider {
                    progress: p.mouse_wheel_percent as f32 / 100.,
                    detail: format!("{}%", p.mouse_wheel_percent),
                },
            ),
            MouseSpeed => {
                let progress = p.mouse_speed_multiplier as f32 / 100.;
                slider(
                    "settings/mouse_speed",
                    progress,
                    format!("{:.1}x", 0.1 + progress * 1.9),
                )
            }
            _ => return None,
        })
    }
}

pub(crate) fn layouts(s: &settings::Settings) -> Vec<Label> {
    [
        K("settings/keys_mapping_default"),
        K("settings/keys_mapping_swap"),
    ]
    .into_iter()
    .chain(s.mapping_layouts.iter().map(|v| V(v.title.clone())))
    .collect()
}

/// The custom size a global setting accepts. The Switch also scales anything
/// above 1080p's pixel count down when it is saved.
fn custom_range(width: bool, desktop: bool) -> (i32, i32) {
    match (width, desktop) {
        (true, true) => (640, 7680),
        (false, true) => (360, 4320),
        (true, false) => (640, 1920),
        (false, false) => (360, 1440),
    }
}

/// Call only after Screen::validate. Option indices are the visible order above.
pub(crate) fn edit(
    p: &mut Profile,
    caps: Capabilities,
    named: bool,
    f: Field,
    e: Edit,
) -> Result<Effect, Error> {
    use Edit::*;
    // Settings::set_rcas_strength and set_rumble_force store whole percent.
    // Preserve the named profile's float and avoid losing a step at e.g. 53%.
    let strength = |v: f32| {
        if named {
            v
        } else {
            settings::whole_percent(v) as f32 / 100.
        }
    };
    match (f, e) {
        (Fps, Select(i)) if named => {
            (p.fps, p.client_refresh_rate_x100, _) = settings::frame_rate_presets()[i]
        }
        (Fps, Select(i)) => p.fps = frame_rates()[i],
        (Resolution, Select(i)) => {
            p.resolution_height = choices(heights(), p.resolution_height, named)[i]
        }
        (AspectRatio, Select(i)) => {
            p.aspect_ratio = [Aspect::Wide, Aspect::Standard][i];
            if !named {
                p.resolution_height = p.global_resolution_height();
            }
        }
        (NativeScale, Select(i)) => p.native_resolution_scale = SCALES[i],
        (Codec, Select(i)) => p.video_codec = CODECS[i],
        (Hdr, Toggle(v)) => p.request_hdr = v,
        (DecoderThreads, Select(i)) => p.decoder_threads = THREADS[i],
        (Bitrate, Slide(v)) => p.bitrate_kbps = bitrate_from_progress(v),
        // A typed rate is kept exactly, within the platform's range.
        (Bitrate, Number(n)) => p.bitrate_kbps = n.clamp(500, settings::limits().max_bitrate_kbps),
        (RecommendedBitrate, Activate) => p.bitrate_kbps = recommended_bitrate(p, caps),
        (Dithering, Toggle(v)) => p.dithering = v,
        (DitheringStrength, Slide(v)) => {
            p.dithering_strength = 1. + if named { 9. * v } else { (9. * v).round() }
        }
        (Upscaling, Select(i)) => p.upscaling_mode = MODES[i],
        (FsrPreset, Select(i)) => p.set_fsr_preset(i as i32),
        (Rcas, Toggle(v)) => p.rcas = v,
        (RcasStrength, Slide(v)) => p.rcas_strength = strength(v),
        (AudioBackend, Select(_)) => p.audio_backend = settings::AudioBackend::Audren,
        (Sops, Toggle(v)) => p.sops = v,
        (PlayAudio, Toggle(v)) => p.play_audio_on_pc = v,
        (AudioConfiguration, Select(i)) => p.stream_audio_configuration = i as i32,
        (TerminateApp, Toggle(v)) => p.terminate_app_on_disconnect = v,
        (Amplification, Toggle(v)) => {
            p.volume_amplification = v;
            if !v && !named {
                p.volume = p.volume.min(100)
            }
        }
        (Volume, Slide(v)) => p.volume = settings::whole_percent(v),
        (CustomResolution, Toggle(v)) => p.custom_resolution_enabled = v,
        (CustomWidth | CustomHeight, Number(n)) => {
            let width = f == CustomWidth;
            if named {
                let value = if n < 160 {
                    if width {
                        1920
                    } else {
                        1080
                    }
                } else {
                    n.min(7680)
                };
                if width {
                    p.custom_width = value
                } else {
                    p.custom_height = value
                }
            } else {
                let mut custom = p.custom_resolution();
                let (min, max) = custom_range(width, caps.desktop);
                if width {
                    custom.width = n.clamp(min, max)
                } else {
                    custom.height = n.clamp(min, max)
                }
                p.set_custom_resolution(custom);
            }
        }
        (FullRange, Toggle(v)) => p.force_full_range_video = v,
        (PreventPacketLoss, Toggle(v)) => p.prevent_packet_loss = v,
        (LowLatency, Select(i)) => p.set_pacing_preset(settings::PacingPreset::ALL[i]),
        (QueueSize, Select(i)) => {
            p.frames_queue_size = choices(&QUEUES, p.frames_queue_size, named)[i]
        }
        (AdaptiveSocketBuffer, Toggle(v)) => p.adaptive_socket_buffer = v,
        (PacketSize, Select(4)) => {
            return Ok(Effect::PacketPrompt {
                current: if p.packet_size > 0 {
                    p.packet_size
                } else {
                    1392
                },
            })
        }
        (PacketSize, Select(i)) => p.packet_size = PACKETS[i],
        (PacketSize, Number(n)) => p.packet_size = if n == 0 { 0 } else { n.clamp(200, 65535) },
        (Scale, Select(i)) => p.scale_mode = SCALE_MODES[i],
        (RememberZoom, Toggle(v)) => p.remember_zoom_pan = v,
        (ControllerType, Select(i)) => p.playstation_controller = i == 1,
        (ForwardMotion, Toggle(v)) => p.forward_motion = v,
        (ConsoleFallback, Toggle(v)) => p.console_motion_fallback = v,
        (SwapAb, Toggle(v)) => p.swap_ui_ab = v,
        (SwapXy, Toggle(v)) => p.swap_ui_xy = v,
        (DeadzoneLeft, Number(n)) => p.deadzone_left = n.min(100) as f32 / 100.,
        (DeadzoneRight, Number(n)) => p.deadzone_right = n.min(100) as f32 / 100.,
        (Rumble, Slide(v)) => p.rumble_force = strength(v),
        (SwapStick, Toggle(v)) => p.swap_stick_to_dpad = v,
        (KeyboardType, Select(i)) => {
            p.keyboard_type = i as i32;
            if named {
                p.keyboard_type_override = true
            }
        }
        (KeyboardLocale, Select(i)) => p.keyboard_locale = i as i32,
        (KeyboardFingers, Select(i)) => p.keyboard_fingers = FINGERS[i],
        (Pointer, Select(i)) => p.pointer_mode = p.pointer_mode.with_choice(i),
        (GamingTrackpad, Toggle(v)) => p.pointer_mode = p.pointer_mode.with_gaming(v),
        (SwapDirectButtons, Toggle(v)) => p.pointer_mode = p.pointer_mode.with_swapped(v),
        (SwapMouseKeys, Toggle(v)) => p.swap_mouse_keys = v,
        (SwapScroll, Toggle(v)) => p.swap_mouse_scroll = v,
        (SwapMouseSticks, Toggle(v)) => p.swap_mouse_sticks = v,
        (MouseWheelSpeed, Slide(v)) => p.mouse_wheel_percent = settings::whole_percent(v).max(1),
        (MouseSpeed, Slide(v)) => p.mouse_speed_multiplier = settings::whole_percent(v),
        _ => return Err(Error::Invalid),
    }
    if named && matches!(f, Upscaling | Rcas | RcasStrength) {
        p.clear_mismatched_fsr_preset();
    }
    Ok(Effect::None)
}
