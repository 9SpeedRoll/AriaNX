use crate::{
    stream::{self, Stream},
    Capabilities, Control, Edit, Effect, Error,
    Field::{self, *},
    Label::{self, Key as K},
    Row, Screen,
};
use artemis_settings::{self as settings, Profile, ProfileStore, Settings, MAX_PROFILES};

/// One independent draft, never a mutable reference to the global Settings.
/// Dropping the editor cancels it. Confirm consumes it exactly once.
pub struct ProfileEditor {
    draft: Profile,
    layouts: Vec<Label>,
    builtin_layout_titles: [String; 2],
    selected_layout: usize,
    caps: Capabilities,
}

impl ProfileEditor {
    pub fn create(settings: &Settings, caps: Capabilities) -> Self {
        let mut p = settings.snapshot();
        p.name.clear();
        p.id.clear();
        Self::open(p, settings, caps)
    }
    pub fn edit(
        settings: &Settings,
        store: &ProfileStore,
        id: &str,
        caps: Capabilities,
    ) -> Result<Self, Error> {
        let p = store.get(id).ok_or(Error::MissingProfile)?.clone();
        Ok(Self::open(p, settings, caps))
    }
    fn open(mut draft: Profile, settings: &Settings, caps: Capabilities) -> Self {
        if draft.mapping_layout_title.is_empty() {
            draft.mapping_layout_title = settings.snapshot().mapping_layout_title;
        }
        draft.audio_backend = settings::AudioBackend::Audren;
        draft.console_motion_fallback &= caps.console_motion;
        Self {
            selected_layout: settings.mapping_layout_index(&draft.mapping_layout_title),
            builtin_layout_titles: settings.builtin_layout_titles.clone(),
            draft,
            caps,
            layouts: stream::layouts(settings),
        }
    }
    pub(crate) fn set_external_nx(&mut self, ready: bool) {
        self.caps.external_nx = ready;
    }

    pub(crate) fn set_screen(&mut self, screen: (i32, i32)) {
        self.caps.screen = screen;
    }

    pub fn draft(&self) -> &Profile {
        &self.draft
    }

    pub fn screen(&self) -> Screen {
        let p = &self.draft;
        let stream = Stream {
            p,
            caps: self.caps,
            named: true,
        };
        let mut screen = Screen::new(K(if p.id.is_empty() {
            "artemis/settings/create_profile"
        } else {
            "host/edit_profile"
        }));
        let rows = screen.section(Some(K("artemis/settings/profiles")));
        rows.push(Row::new(
            ProfileName,
            K("artemis/settings/profile_name"),
            Control::Text {
                current: p.name.clone(),
                limit: 40,
                hint: Some(K("artemis/settings/profile_name_hint")),
            },
        ));
        rows.push(Row::toggle(
            Hidden,
            "artemis/settings/hide_profile",
            p.hidden,
        ));

        let rows = screen.section(Some(K("artemis/settings/profile_section_video")));
        stream.add(rows, &[Fps, Resolution, LagWarning, AspectRatio]);
        stream.add(rows, stream::CUSTOM);
        stream.add(
            rows,
            &[
                NativeScale,
                Hardware,
                Codec,
                Hdr,
                DecoderThreads,
                Bitrate,
                RecommendedBitrate,
                FullRange,
            ],
        );

        let rows = screen.section(Some(K("artemis/settings/profile_section_presentation")));
        if self.caps.upscaling {
            stream.add(rows, stream::IMAGE);
        }
        stream.add(rows, &[Scale, RememberZoom]);

        stream.add(
            screen.section(Some(K("artemis/settings/switch_motion"))),
            stream::MOTION,
        );
        stream.add(
            screen.section(Some(K("artemis/settings/profile_section_audio"))),
            &[
                PlayAudio,
                AudioConfiguration,
                AudioBackend,
                Amplification,
                Volume,
            ],
        );
        let rows = screen.section(Some(K("artemis/settings/profile_section_stream")));
        stream.add(rows, &[Sops, TerminateApp]);
        stream.add(
            screen.section(Some(Label::Frontend("Frame pacing"))),
            stream::PACING,
        );
        stream.add(
            screen.section(Some(Label::Frontend("Network"))),
            stream::NETWORK,
        );

        let rows = screen.section(Some(K("artemis/settings/profile_section_controller")));
        rows.push(Row::choice(
            MappingLayout,
            "settings/keys_mapping_title",
            self.selected_layout,
            self.layouts.clone(),
        ));
        stream.add(
            rows,
            &[
                SwapAb,
                SwapXy,
                DeadzoneLeft,
                DeadzoneRight,
                Rumble,
                SwapStick,
            ],
        );
        stream.add(
            screen.section(Some(K("artemis/settings/profile_section_keyboard"))),
            stream::KEYBOARD,
        );
        stream.add(
            screen.section(Some(K("artemis/settings/profile_section_mouse"))),
            stream::MOUSE,
        );
        screen.section(None).extend([
            Row::action(Confirm, K("common/confirm")),
            Row::action(Cancel, K("common/cancel")),
        ]);
        screen
    }

    pub fn apply(&mut self, field: Field, edit: Edit) -> Result<Effect, Error> {
        self.screen().validate(field, &edit)?;
        match (field, edit) {
            (ProfileName, Edit::Text(s)) => self.draft.name = s,
            (Hidden, Edit::Toggle(v)) => self.draft.hidden = v,
            (MappingLayout, Edit::Select(i)) => {
                self.draft.mapping_layout_title = match &self.layouts[i] {
                    Label::Key(_) => self.builtin_layout_titles[i].clone(),
                    Label::Value(name) => name.clone(),
                    _ => return Err(Error::Invalid),
                };
                self.selected_layout = i;
            }
            (Confirm | Cancel, Edit::Activate) => return Ok(Effect::Action(field)),
            (f, e) => return stream::edit(&mut self.draft, self.caps, true, f, e),
        }
        Ok(Effect::None)
    }

    /// An empty host key leaves existing assignments alone. Missing/deleted
    /// drafts are rejected before any host assignment changes.
    pub fn confirm(self, store: &mut ProfileStore, host_key: &str) -> Result<String, Error> {
        self.stage(store, host_key)
    }

    // Use a temporary store to make disk failures retryable without
    // duplicating the editor, layout labels, or host assignment.
    pub(crate) fn stage(&self, store: &mut ProfileStore, host_key: &str) -> Result<String, Error> {
        let p = &self.draft;
        let id = if p.id.is_empty() {
            if store.list().len() >= MAX_PROFILES {
                return Err(Error::ProfileLimit);
            }
            store.create(&p.name, Some(p))
        } else {
            let id = p.id.clone();
            if !store.update(p.clone()) {
                return Err(Error::MissingProfile);
            }
            id
        };
        store.select_for_host(host_key, &id);
        Ok(id)
    }
}
