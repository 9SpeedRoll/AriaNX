use artemis_locale::Catalog;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    ProfileName,
    Hidden,
    Confirm,
    Cancel,
    Language,
    PairingName,
    Theme,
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
    Encryption,
    PerformanceProfile,
    ShowFps,
    FpsPosition,
    JitterBuffer,
    SpikeBuffer,
    GradualRelease,
    PreallocateFrames,
    RubylightPhaseLock,
    TripleBuffering,
    VsyncAlignedPacing,
    DisplayQueueRecoveryHelp,
    EarlyImageAcquisition,
    AutoDisplayQueueRecovery,
    RubylightPhaseHelp,
    Dithering,
    DitheringStrength,
    Upscaling,
    FsrPreset,
    Rcas,
    RcasStrength,
    AudioBackend,
    Sops,
    PlayAudio,
    AudioConfiguration,
    TerminateApp,
    Amplification,
    Volume,
    CustomResolution,
    CustomWidth,
    CustomHeight,
    FullRange,
    PreventPacketLoss,
    LowLatency,
    QueueSize,
    PacketSize,
    AdaptiveSocketBuffer,
    Scale,
    Zoom,
    PanX,
    PanY,
    RememberZoom,
    ResetZoom,
    Notes,
    HostOs,
    SwapAb,
    SwapXy,
    MappingLayout,
    DeadzoneLeft,
    DeadzoneRight,
    Rumble,
    SwapStick,
    GuideButtons,
    InputPolling,
    RawUsbMouse,
    GuideSystem,
    OverlayHold,
    OverlayButtons,
    OverlaySystem,
    DebugCorner,
    PinchToZoom,
    DisableSwipe,
    MouseHold,
    MouseButtons,
    KeyboardType,
    KeyboardLocale,
    KeyboardFingers,
    Pointer,
    AdvancedPointer,
    GamingTrackpad,
    SwapDirectButtons,
    SwapMouseKeys,
    SwapScroll,
    SwapMouseSticks,
    MouseSpeed,
    MouseWheelSpeed,
    ControllerType,
    ForwardMotion,
    ConsoleFallback,
    ShowDeveloperOptions,
    ShowWebConfig,
    ShowPerformance,
    DebugView,
    #[cfg(feature = "switch-stream-startup")]
    AnimateStreamStartup,
    RecordLogs,
    #[cfg(feature = "switch-usb-probe")]
    UsbProbe,
    UploadLogs,
    ClearLogs,
    Provider,
    WireGuardPath,
    NetBirdServer,
    NetBirdKey,
    NetBirdDirect,
    TailscaleConnect,
    TailscalePath,
    ActiveVpn,
    VpnRoute,
    PreferLan,
    AutoConnect,
    Connect,
    Status,
    Address,
    Peers,
    LastError,
    WireGuardBackend,
    NetBirdBackend,
    Ice,
    TailscaleBackend,
}

/// Runtime strings (user names, file paths) never become translation keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Label {
    Key(&'static str),
    Literal(&'static str),
    /// Trusted Rust UI text with translations outside the C++ resource files.
    Frontend(&'static str),
    Value(String),
}
impl Label {
    pub fn resolve<'a>(&'a self, catalog: &'a Catalog) -> &'a str {
        match self {
            Self::Key(key) => catalog.get(key),
            Self::Literal(text) => text,
            Self::Frontend(text) => catalog.frontend(text),
            Self::Value(text) => text,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Toggle(bool),
    Choice {
        selected: usize,
        options: Vec<Label>,
    },
    Slider {
        progress: f32,
        detail: String,
    },
    Number {
        current: i32,
        digits: u8,
        hint: Option<Label>,
    },
    Text {
        current: String,
        limit: usize,
        hint: Option<Label>,
    },
    /// None means the platform default combo. Some(empty) means disabled.
    Buttons {
        current: Option<Vec<i32>>,
        prompt: Label,
    },
    Action(Option<Label>),
    ReadOnly(Option<Label>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub field: Field,
    pub title: Label,
    pub enabled: bool,
    pub control: Control,
    /// A short explanation under the title, inside the same row.
    pub help: Option<Label>,
    /// Fills `{}` in the help with this default, shown as On or Off.
    pub help_default: Option<bool>,
    detail_override: Option<Label>,
}
impl Row {
    pub(crate) fn new(field: Field, title: Label, control: Control) -> Self {
        Self {
            field,
            title,
            enabled: !matches!(control, Control::ReadOnly(_)),
            control,
            help: None,
            help_default: None,
            detail_override: None,
        }
    }
    /// Value shown next to the title. Button icons and toggle state belong
    /// to the platform's native controls.
    pub fn detail(&self, catalog: &Catalog) -> Option<String> {
        if let Some(label) = &self.detail_override {
            return Some(label.resolve(catalog).into());
        }
        match &self.control {
            Control::Choice { selected, options } => {
                options.get(*selected).map(|v| v.resolve(catalog).into())
            }
            Control::Slider { detail, .. } => Some(detail.clone()),
            Control::Number { current, .. } => Some(current.to_string()),
            Control::Text { current, hint, .. } if current.is_empty() => {
                hint.as_ref().map(|v| v.resolve(catalog).into())
            }
            Control::Text { current, .. } => Some(current.clone()),
            Control::Action(Some(label)) | Control::ReadOnly(Some(label)) => {
                Some(label.resolve(catalog).into())
            }
            Control::Buttons {
                current: Some(v), ..
            } if v.is_empty() => Some(catalog.get("hints/off").into()),
            _ => None,
        }
    }
    pub(crate) fn with_detail(mut self, detail: Option<Label>) -> Self {
        self.detail_override = detail;
        self
    }
    pub(crate) fn with_help(mut self, help: Label) -> Self {
        self.help = Some(help);
        self
    }
    #[cfg(feature = "switch-display-clock")]
    pub(crate) fn with_default(mut self, on: bool, help: Label) -> Self {
        self.help_default = Some(on);
        self.with_help(help)
    }
    pub(crate) fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
    pub(crate) fn toggle(field: Field, key: &'static str, value: bool) -> Self {
        Self::new(field, Label::Key(key), Control::Toggle(value))
    }
    pub(crate) fn choice(
        field: Field,
        key: &'static str,
        selected: usize,
        options: impl Into<Vec<Label>>,
    ) -> Self {
        let options = options.into();
        let selected = if selected < options.len() {
            selected
        } else {
            0
        };
        Self::new(
            field,
            Label::Key(key),
            Control::Choice { selected, options },
        )
    }
    pub(crate) fn slider(field: Field, key: &'static str, progress: f32, detail: String) -> Self {
        Self::new(
            field,
            Label::Key(key),
            Control::Slider {
                progress: progress.clamp(0., 1.),
                detail,
            },
        )
    }
    pub(crate) fn action(field: Field, title: Label) -> Self {
        Self::new(field, title, Control::Action(None))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub title: Option<Label>,
    pub rows: Vec<Row>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Screen {
    pub title: Label,
    pub sections: Vec<Section>,
}
impl Screen {
    pub(crate) fn new(title: Label) -> Self {
        Self {
            title,
            sections: Vec::new(),
        }
    }
    pub(crate) fn section(&mut self, title: Option<Label>) -> &mut Vec<Row> {
        self.sections.push(Section {
            title,
            rows: Vec::new(),
        });
        &mut self.sections.last_mut().unwrap().rows
    }
    pub fn rows(&self) -> impl Iterator<Item = &Row> {
        self.sections.iter().flat_map(|s| &s.rows)
    }
    pub fn row(&self, field: Field) -> Option<&Row> {
        self.rows().find(|r| r.field == field)
    }

    pub(crate) fn validate(&self, field: Field, edit: &Edit) -> Result<(), Error> {
        let row = self.row(field).ok_or(Error::Hidden)?;
        if !row.enabled {
            return Err(Error::Disabled);
        }
        let valid = match (&row.control, edit) {
            (Control::Toggle(_), Edit::Toggle(_)) => true,
            (Control::Choice { options, .. }, Edit::Select(i)) => *i < options.len(),
            (Control::Slider { .. }, Edit::Slide(p)) => p.is_finite() && (0.0..=1.0).contains(p),
            (Control::Slider { .. }, Edit::Number(n)) => field == Field::Bitrate && *n > 0,
            (Control::Number { digits, .. }, Edit::Number(n)) => {
                (0..10_i32.pow(*digits as u32)).contains(n)
            }
            (Control::Text { limit, .. }, Edit::Text(s)) => {
                !s.is_empty() && s.chars().count() <= *limit && !s.contains('\0')
            }
            (Control::Buttons { .. }, Edit::Buttons(buttons)) => {
                field != Field::OverlayButtons || !buttons.is_empty()
            }
            (Control::Action(_), Edit::Activate) => true,
            (Control::Action(_), Edit::VerifiedPath(path)) => {
                matches!(field, Field::TailscalePath | Field::WireGuardPath)
                    && !path.is_empty()
                    && !path.contains('\0')
            }
            (Control::Action(_), Edit::SetupKey(value)) => {
                field == Field::NetBirdKey && !value.contains('\0') && value.len() <= 4096
            }
            (Control::Choice { .. }, Edit::Number(n)) => {
                field == Field::PacketSize && (0..=99999).contains(n)
            }
            _ => false,
        };
        valid.then_some(()).ok_or(Error::Invalid)
    }
}

/// No Debug implementation because the setup key is a credential.
pub enum Edit {
    Toggle(bool),
    Select(usize),
    Slide(f32),
    Number(i32),
    Text(String),
    Buttons(Vec<i32>),
    Activate,
    /// Returned by a platform file picker after file validation.
    VerifiedPath(String),
    /// Empty clears the stored key. The platform handles file import or IME.
    SetupKey(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Hidden,
    Disabled,
    Invalid,
    MissingProfile,
    ProfileLimit,
    DuplicateSystemButton,
}

impl Error {
    pub fn message_key(self) -> Option<&'static str> {
        (self == Self::DuplicateSystemButton).then_some("settings/system_button_duplication_error")
    }
}

/// Apply platform effects after dismissing the current selector. Persist global
/// changes before a restart or network operation and on leaving the tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    None,
    Restart,
    SwapAb(bool),
    SwapXy(bool),
    DebugView(bool),
    PacketPrompt {
        current: i32,
    },
    EditLayout(usize),
    Connect(i32),
    Disconnect,
    ReconnectNetBird,
    /// Dispatch a file picker, maintenance dialog or profile confirm/cancel.
    Action(Field),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    /// Pixels of the current output, for profiles that use its native size.
    pub screen: (i32, i32),
    pub hdr: bool,
    pub upscaling: bool,
    pub console_motion: bool,
    pub external_nx: bool,
    /// None hides the WireGuard diagnostic. Some(false) identifies a stub.
    pub wireguard: Option<bool>,
    pub netbird: bool,
    pub tailscale: bool,
    /// A PC client. Switch-only rows and advice are left out.
    pub desktop: bool,
}

impl Default for Capabilities {
    fn default() -> Self {
        // deko3d deliberately disables HDR. Network backends are opt-in.
        Self {
            screen: (1920, 1080),
            hdr: false,
            upscaling: true,
            console_motion: true,
            external_nx: false,
            wireguard: None,
            netbird: false,
            tailscale: false,
            desktop: false,
        }
    }
}
