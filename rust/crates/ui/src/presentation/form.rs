use super::*;
use crate::{
    bitrate_from_progress, bitrate_progress, setup_key_actions, setup_key_from_file, Control, Edit,
    Error, Screen,
};
use std::{fs, io::Read};

fn slider(f: Field, progress: f32, forward: bool, profile: bool) -> f32 {
    let direction = if forward { 1. } else { -1. };
    if f == Field::Bitrate {
        let kbps = bitrate_from_progress(progress);
        // Stepping down from a boundary uses the finer step below it.
        let step = crate::stream::bitrate_step(if forward { kbps } else { kbps - 1 });
        return bitrate_progress(kbps + step * direction as i32);
    }
    if matches!(f, Field::PanX | Field::PanY) {
        // Keep the odd hundredths a typed value or a pan button can leave.
        return (progress + 0.01 * direction).clamp(0., 1.);
    }
    let steps = match f {
        Field::DitheringStrength if profile => 90.,
        Field::DitheringStrength => 9.,
        Field::Zoom => 30.,
        _ => 100.,
    };
    // Mouse speed and volume convert progress to integer percent by truncation.
    let bias = if matches!(
        f,
        Field::Volume | Field::MouseSpeed | Field::MouseWheelSpeed
    ) {
        0.0001
    } else {
        0.
    };
    (((progress * steps).round() + direction + bias) / steps).clamp(0., 1.)
}

impl Menu {
    fn model(&mut self) -> Option<Screen> {
        let mut screen = match &mut self.source {
            Source::Global { draft, page, .. } => {
                let mut tab = SettingsPage::new(draft, *page, self.caps);
                tab.mesh = self.mesh.clone();
                tab.screen()
            }
            Source::Host { editor, .. } => editor.as_ref()?.screen(),
        };
        // Expansion belongs to this form, never to the saved settings or profile.
        // Touchscreen and Off have no advanced pointer controls.
        for section in &mut screen.sections {
            if let Some(index) = section
                .rows
                .iter()
                .position(|r| matches!(r.field, Field::GamingTrackpad | Field::SwapDirectButtons))
            {
                let toggle = crate::Row::new(
                    Field::AdvancedPointer,
                    crate::Label::Frontend("Advanced pointer options"),
                    Control::Toggle(self.pointer_options_open),
                );
                if self.pointer_options_open {
                    section.rows.insert(index, toggle);
                } else {
                    section.rows[index] = toggle;
                }
                break;
            }
        }
        Some(screen)
    }
    pub(super) fn form(&mut self, focus: Option<Field>) {
        if focus.is_none() {
            self.pointer_options_open = false;
        }
        let Some(screen) = self.model() else { return };
        let mut rows = Vec::new();
        for section in &screen.sections {
            let title = section
                .title
                .as_ref()
                .map(|s| s.resolve(&self.catalog))
                .unwrap_or("");
            for row in &section.rows {
                let detail = match &row.control {
                    Control::Toggle(v) => {
                        self.catalog.frontend(artemis_locale::on_off(*v)).to_owned()
                    }
                    Control::Buttons { current: None, .. } => "Minus + Plus".into(),
                    Control::Buttons {
                        current: Some(buttons),
                        ..
                    } if !buttons.is_empty() => buttons
                        .iter()
                        .take(BUTTON_NAMES.len())
                        .map(|b| BUTTON_NAMES.get(*b as usize).copied().unwrap_or("?"))
                        .collect::<Vec<_>>()
                        .join(" + "),
                    _ => row.detail(&self.catalog).unwrap_or_default(),
                };
                let mut item = Item::new(Op::Field(row.field), row.title.resolve(&self.catalog))
                    .value(&detail);
                if let Control::Slider { progress, .. } = row.control {
                    item.percent = Some((progress * 100.).round() as u8);
                }
                if let Control::Toggle(on) = row.control {
                    item.toggle = Some(on);
                }
                if let Some(help) = &row.help {
                    item.help = help.resolve(&self.catalog).into();
                    if let Some(on) = row.help_default {
                        let word = self.catalog.frontend(artemis_locale::on_off(on));
                        item.help = item.help.replace("{}", word);
                    }
                }
                item.enabled = row.enabled;
                item.adjustable = row.enabled
                    && matches!(
                        row.control,
                        Control::Choice { .. } | Control::Toggle(_) | Control::Slider { .. }
                    );
                item.section = title.into();
                rows.push(item);
            }
        }
        self.panel = Panel::new(screen.title.resolve(&self.catalog), rows);
        if let Some(field) = focus {
            self.panel.focus(&Op::Field(field))
        }
    }

    pub(super) fn form_command(&mut self, cmd: Command, live: &mut Live<'_>) -> io::Result<Signal> {
        if matches!(cmd, Command::Next | Command::Previous) {
            if let Source::Global { page, .. } = &mut self.source {
                let pages: Vec<_> = Page::visible(self.caps, self.show_developer_options).collect();
                let index = pages.iter().position(|p| p == page).ok_or_else(invalid)?;
                let offset = if matches!(cmd, Command::Next) {
                    1
                } else {
                    pages.len() - 1
                };
                *page = pages[(index + offset) % pages.len()];
                self.form(None);
            }
            return Ok(Signal::Stay);
        }
        let Some(field) = self.focused_field() else {
            return Ok(Signal::Stay);
        };
        let accept = matches!(cmd, Command::Accept);
        if matches!(cmd, Command::Save) || (accept && field == Field::Confirm) {
            return self.save(live);
        }
        if accept && field == Field::Cancel {
            return Ok(self.back(live));
        }
        if !matches!(
            cmd,
            Command::Accept | Command::Left | Command::Right | Command::Edit
        ) {
            return Ok(Signal::Stay);
        }
        let Some(screen) = self.model() else {
            return Err(invalid());
        };
        let Some(row) = screen.row(field) else {
            return Ok(Signal::Stay);
        };
        let title = row.title.resolve(&self.catalog).to_owned();
        if matches!(cmd, Command::Accept | Command::Edit) && self.types_value() {
            return Ok(self.type_pan(field, title));
        }
        let activate = accept || matches!(cmd, Command::Edit);
        let forward = !matches!(cmd, Command::Left);
        let edit = match &row.control {
            Control::Choice { selected, options } if activate => {
                let mut items: Vec<_> = options
                    .iter()
                    .enumerate()
                    .map(|(i, v)| Item::new(Op::Select(field, i), v.resolve(&self.catalog)))
                    .collect();
                if field == Field::PerformanceProfile {
                    for (i, item) in items.iter_mut().enumerate() {
                        if let Some(detail) = crate::scenarios::detail(i, self.caps.external_nx) {
                            item.value = detail;
                        }
                    }
                }
                // The physical Y shortcut has no touch event. Expose each
                // editable layout separately after the normal selector rows.
                if field == Field::MappingLayout {
                    if let Source::Global { draft, .. } = &self.source {
                        for (i, layout) in draft.mapping_layouts.iter().enumerate() {
                            items.push(
                                Item::new(Op::EditLayout(i + 2), self.catalog.get("common/edit"))
                                    .value(&layout.title),
                            );
                        }
                    }
                }
                let mut panel = Panel::new(&title, items);
                panel.focus = *selected;
                panel.current = Some(*selected);
                self.modal = Some(panel);
                return Ok(Signal::Stay);
            }
            Control::Choice { selected, options } => {
                let offset = if forward { 1 } else { options.len() - 1 };
                Edit::Select((selected + offset) % options.len())
            }
            Control::Toggle(v) => Edit::Toggle(if activate { !*v } else { forward }),
            // A keyboard can just give the number. The arrows still step.
            Control::Slider { detail, .. }
                if activate && field == Field::Bitrate && self.caps.desktop =>
            {
                let shown = detail.split(' ').next().unwrap_or_default();
                let initial = shown.strip_suffix(".0").unwrap_or(shown).to_owned();
                return Ok(self.keyboard(field, title, "Mbps".into(), initial, 7, false));
            }
            Control::Slider { progress, .. } => Edit::Slide(slider(
                field,
                *progress,
                forward,
                matches!(self.source, Source::Host { .. }),
            )),
            Control::Number {
                current, digits, ..
            } if !activate => {
                let max = 10_i32.pow(*digits as u32) - 1;
                let min =
                    if *digits == 5 && matches!(field, Field::CustomWidth | Field::CustomHeight) {
                        160
                    } else {
                        0
                    };
                Edit::Number((*current + if forward { 1 } else { -1 }).clamp(min, max))
            }
            Control::Number {
                current,
                digits,
                hint,
            } => {
                return Ok(self.keyboard(
                    field,
                    title,
                    hint.as_ref()
                        .map(|h| h.resolve(&self.catalog).to_owned())
                        .unwrap_or_default(),
                    current.to_string(),
                    *digits as usize,
                    true,
                ))
            }
            Control::Text {
                current,
                limit,
                hint,
            } if activate => {
                return Ok(self.keyboard(
                    field,
                    title,
                    hint.as_ref()
                        .map(|h| h.resolve(&self.catalog).to_owned())
                        .unwrap_or_default(),
                    current
                        .chars()
                        .filter(|ch| !ch.is_control())
                        .take(*limit)
                        .collect(),
                    *limit,
                    false,
                ))
            }
            Control::Buttons { current, prompt } if activate => {
                self.pending = Some(Pending::Buttons(field));
                return Ok(Signal::Buttons(ButtonRequest {
                    title,
                    prompt: prompt.resolve(&self.catalog).into(),
                    current: current.clone(),
                    can_clear: field != Field::OverlayButtons,
                }));
            }
            Control::Action(_) if activate => Edit::Activate,
            _ => return Ok(Signal::Stay),
        };
        // Session controls can use the live configuration without committing edits.
        if accept && self.caps.tailscale {
            if field == Field::Connect && self.mesh.active_provider == Some(4) {
                return Ok(Signal::Effect(Effect::Disconnect));
            }
            if matches!(field, Field::TailscaleConnect | Field::Connect)
                && self.mesh.active_provider.is_none()
                && live.settings.global.remote_access_provider == 4
                && matches!(&self.source, Source::Global { draft, effects, .. }
                    if draft.global == live.settings.global && effects.is_empty())
            {
                return Ok(Signal::Effect(Effect::Action(field)));
            }
        }
        // Starting sign-in is an explicit action. Persist the selected provider
        // first, replacing any deferred connection from the provider selector.
        if matches!(field, Field::TailscaleConnect | Field::Connect)
            && matches!(&self.source, Source::Global { draft, .. } if draft.global.remote_access_provider == 4)
            && self.mesh.active_provider.is_none()
            && self.caps.tailscale
        {
            if !accept {
                return Ok(Signal::Stay);
            }
            let mut saved = self.save(live)?;
            if let Signal::Saved(effects) = &mut saved {
                effects.retain(|e| !same_effect(e, &Effect::Connect(4)));
                effects.push(if field == Field::TailscaleConnect {
                    Effect::Action(field)
                } else {
                    Effect::Connect(4)
                });
            }
            return Ok(saved);
        }
        self.change(field, edit)
    }

    fn pan_range(&self) -> String {
        let limit = match &self.source {
            Source::Global { draft, .. } => draft.zoom_pan.pan_limit(),
            Source::Host { .. } => 0.,
        };
        format!("-{limit:.2} ... {limit:.2}")
    }

    /// Type one axis on the number pad. Zero starts empty, ready for a value.
    fn type_pan(&mut self, field: Field, title: String) -> Signal {
        let Source::Global { draft, .. } = &self.source else {
            return Signal::Stay;
        };
        let z = draft.zoom_pan.normalized();
        if z.pan_limit() == 0. {
            self.message = self.catalog.frontend("Zoom in to move the picture").into();
            return Signal::Stay;
        }
        let pan = if field == Field::PanY {
            z.pan_y
        } else {
            z.pan_x
        };
        let initial = if pan == 0. {
            String::new()
        } else {
            format!("{pan:.2}")
        };
        let hint = self.pan_range();
        let mut signal = self.keyboard(field, title, hint, initial, 5, true);
        if let Signal::Keyboard(request) = &mut signal {
            request.signed = true;
        }
        signal
    }

    fn keyboard(
        &mut self,
        field: Field,
        title: String,
        hint: String,
        initial: String,
        limit: usize,
        numeric: bool,
    ) -> Signal {
        self.pending = Some(Pending::Text(field));
        Signal::Keyboard(KeyboardRequest {
            title,
            hint,
            initial,
            limit,
            numeric,
            signed: false,
            sensitive: field == Field::NetBirdKey,
        })
    }

    fn change(&mut self, field: Field, edit: Edit) -> io::Result<Signal> {
        if let (Field::AdvancedPointer, Edit::Toggle(open)) = (field, &edit) {
            self.pointer_options_open = *open;
            self.form(Some(field));
            return Ok(Signal::Stay);
        }
        let result = match &mut self.source {
            Source::Host {
                editor: Some(ed), ..
            } => ed.apply(field, edit),
            Source::Global { draft, page, .. } => {
                let mut tab = SettingsPage::new(draft, *page, self.caps);
                tab.mesh = self.mesh.clone();
                match tab.apply(field, edit) {
                    Ok(Effect::Action(Field::MappingLayout)) => tab.create_layout(&self.catalog),
                    result => result,
                }
            }
            _ => return Err(invalid()),
        };
        let effect = match result {
            Ok(effect) => effect,
            Err(Error::DuplicateSystemButton) => {
                self.message = self
                    .catalog
                    .get("settings/system_button_duplication_error")
                    .into();
                return Ok(Signal::Stay);
            }
            Err(_) => return Err(invalid()),
        };
        self.form(Some(field));
        match effect {
            Effect::None => Ok(Signal::Stay),
            Effect::PacketPrompt { current } => Ok(self.keyboard(
                field,
                self.catalog.get("artemis/settings/packet_size").into(),
                self.catalog.get("artemis/settings/packet_size_hint").into(),
                current.to_string(),
                5,
                true,
            )),
            Effect::Action(Field::NetBirdKey) => {
                let Source::Global { draft, .. } = &self.source else {
                    return Err(invalid());
                };
                let ops = [Op::LoadKey, Op::TypeKey, Op::ClearKey];
                let rows = setup_key_actions(!draft.global.netbird_setup_key.is_empty())
                    .iter()
                    .zip(ops)
                    .map(|(label, op)| Item::new(op, label.resolve(&self.catalog)))
                    .collect();
                self.modal = Some(Panel::new(
                    self.catalog.get("settings/netbird_setup_key"),
                    rows,
                ));
                Ok(Signal::Stay)
            }
            Effect::Action(Field::WireGuardPath) => {
                let Source::Global { draft, .. } = &self.source else {
                    return Err(invalid());
                };
                let configured = &draft.global.wireguard_config_path;
                let path = if configured.is_empty() {
                    &self.mesh.default_wireguard_path
                } else {
                    configured
                };
                if path.is_empty() {
                    return Ok(self.file(FileKind::WireGuard));
                }
                self.modal = Some(Panel::new(
                    self.catalog.get("settings/wireguard_config_path_title"),
                    vec![
                        Item::new(
                            Op::BrowseConfig,
                            self.catalog.get("settings/vpn_config_browse"),
                        ),
                        Item::new(
                            Op::ViewConfig(path.into()),
                            self.catalog.get("settings/vpn_config_view"),
                        ),
                    ],
                ));
                Ok(Signal::Stay)
            }
            Effect::Action(Field::TailscalePath) => Ok(self.file(FileKind::Tailscale)),
            Effect::Action(_) | Effect::EditLayout(_) => Ok(Signal::Effect(effect)),
            _ => {
                let Source::Global { effects, .. } = &mut self.source else {
                    return Err(invalid());
                };
                // A config edit can request an implicit restart from the last
                // live status. Never replace a pending explicit connect or
                // disconnect (the new options will already be persisted).
                if !matches!(field, Field::Provider | Field::Connect)
                    && matches!(effect, Effect::Connect(_) | Effect::ReconnectNetBird)
                    && effects
                        .iter()
                        .any(|e| matches!(e, Effect::Connect(_) | Effect::Disconnect))
                {
                    return Ok(Signal::Stay);
                }
                // Coalesce repeated changes to avoid e.g. opening every
                // provider visited while cycling a selector with the D-pad.
                effects.retain(|e| !same_effect(e, &effect));
                effects.push(effect);
                Ok(Signal::Stay)
            }
        }
    }
    /// Set a visible track from touch, in thousandths of its width. Keep the
    /// current focus so the viewport does not jump under a held finger.
    pub fn slide_to(&mut self, index: usize, position: u16) -> io::Result<()> {
        if self.closed || self.waiting() || self.modal.is_some() || self.confirming() {
            return Ok(());
        }
        let Some(item) = self.panel.rows.get(index) else {
            return Ok(());
        };
        let Op::Field(field) = item.op else {
            return Ok(());
        };
        if !item.enabled || item.percent.is_none() {
            return Ok(());
        }
        let mut value = f32::from(position.min(1000)) / 1000.;
        if matches!(
            field,
            Field::Volume | Field::MouseSpeed | Field::MouseWheelSpeed
        ) {
            // Avoid truncating exact percentages like 29% to the previous step.
            value = (value + f32::EPSILON).min(1.);
        }
        let focus = self.focused_field();
        self.message.clear();
        self.change(field, Edit::Slide(value))?;
        if let Some(previous) = focus {
            self.panel.focus(&Op::Field(previous));
        }
        Ok(())
    }

    /// Tapping the slider label opens fine adjustment, while physical A
    /// retains its normal one-step increment.
    pub fn open_slider(&mut self) -> bool {
        if self.closed || self.waiting() || self.modal.is_some() {
            return false;
        }
        let Some(item) = self.panel.rows.get(self.panel.focus) else {
            return false;
        };
        if !item.enabled || item.percent.is_none() {
            return false;
        }
        // PC sliders drag and take the arrow keys, so a click needs no
        // - and + list. Bitrate falls through to type a number.
        if self.caps.desktop {
            return self.focused_field() != Some(Field::Bitrate);
        }
        if self.types_value() {
            return false;
        }
        let title = format!("{} / {}", item.title, item.value);
        self.modal = Some(Panel::new(
            &title,
            vec![
                Item::new(Op::Adjust(false), "−"),
                Item::new(Op::Adjust(true), "+"),
                Item::new(Op::Cancel, self.catalog.get("hints/submit")),
            ],
        ));
        true
    }

    pub(super) fn edit_layout(&mut self, op: Op) -> io::Result<Signal> {
        let Op::Select(Field::MappingLayout, index) = op else {
            return Err(invalid());
        };
        if let Source::Global { draft, page, .. } = &mut self.source {
            if let Ok(effect) = SettingsPage::new(draft, *page, self.caps).edit_layout(index) {
                self.modal = None;
                return Ok(Signal::Effect(effect));
            }
        }
        Ok(Signal::Stay)
    }
    pub(super) fn activate(&mut self, op: Op, live: &mut Live<'_>) -> io::Result<Signal> {
        match op {
            Op::Cancel => Ok(Signal::Stay),
            Op::Discard => Ok(Signal::Close),
            Op::Select(field, index) => self.change(field, Edit::Select(index)),
            Op::EditLayout(index) => self.edit_layout(Op::Select(Field::MappingLayout, index)),
            Op::Adjust(forward) => {
                let result = self.form_command(
                    if forward {
                        Command::Right
                    } else {
                        Command::Left
                    },
                    live,
                )?;
                if result == Signal::Stay && self.open_slider() {
                    if let Some(modal) = &mut self.modal {
                        modal.focus = usize::from(forward);
                    }
                }
                Ok(result)
            }
            Op::ClearKey => self.change(Field::NetBirdKey, Edit::SetupKey(String::new())),
            Op::BrowseConfig => Ok(self.file(FileKind::WireGuard)),
            Op::ViewConfig(path) => Ok(Signal::Preview(path)),
            Op::LoadKey => Ok(self.file(FileKind::NetBird)),
            Op::TypeKey => Ok(self.keyboard(
                Field::NetBirdKey,
                self.catalog.get("settings/netbird_setup_key").into(),
                String::new(),
                String::new(),
                120,
                false,
            )),
            other => self.profile_action(other, live),
        }
    }
    pub(super) fn file(&mut self, kind: FileKind) -> Signal {
        self.pending = Some(Pending::File(kind));
        let (title, extensions, suggested): (&str, &'static [&'static str], &'static str) =
            match kind {
                FileKind::Import => (
                    "artemis/settings/import_profiles",
                    &[".json"],
                    "profile.json",
                ),
                FileKind::Export => (
                    "artemis/settings/export_profiles",
                    &[".json"],
                    "profile_export.json",
                ),
                FileKind::NetBird => (
                    "settings/netbird_setup_key_from_file",
                    &[".key", ".txt", ".conf"],
                    "",
                ),
                FileKind::Tailscale => (
                    "settings/tailscale_auth_key_file_title",
                    &[".key", ".txt", ".conf"],
                    "",
                ),
                FileKind::WireGuard => ("settings/wireguard_config_path_title", &[".conf"], ""),
            };
        Signal::File(FileRequest {
            kind,
            title: self.catalog.get(title).into(),
            extensions,
            suggested,
        })
    }

    pub(super) fn reply(&mut self, cmd: Command, live: &mut Live<'_>) -> io::Result<Signal> {
        let pending = self.pending.take().ok_or_else(invalid)?;
        match (pending, cmd) {
            (_, Command::Back) => Ok(Signal::Stay),
            (Pending::Text(f), Command::Text(text)) => {
                if text.is_empty() {
                    return Ok(Signal::Stay);
                }
                let edit = match f {
                    Field::NetBirdKey if text.chars().count() <= 120 => Edit::SetupKey(text),
                    Field::NetBirdServer | Field::ProfileName | Field::PairingName => {
                        Edit::Text(text)
                    }
                    Field::Bitrate => match text.trim().replace(',', ".").parse::<f64>() {
                        Ok(mbps) if mbps > 0. && mbps.is_finite() => {
                            Edit::Number((mbps * 1000.).round().min(f64::from(i32::MAX)) as i32)
                        }
                        _ => {
                            self.message = "Enter the bitrate in Mbps, such as 40".into();
                            return Ok(Signal::Stay);
                        }
                    },
                    Field::PanX | Field::PanY => {
                        match text.trim().replace(',', ".").parse::<f32>() {
                            Ok(pan) if pan.is_finite() => {
                                Edit::Slide((pan.clamp(-1., 1.) + 1.) / 2.)
                            }
                            _ => {
                                self.message = self.pan_range();
                                return Ok(Signal::Stay);
                            }
                        }
                    }
                    _ => {
                        if !text.bytes().all(|b| b.is_ascii_digit()) || text.len() > 5 {
                            return Err(invalid());
                        }
                        Edit::Number(text.parse().map_err(|_| invalid())?)
                    }
                };
                self.change(f, edit)
            }
            (Pending::Buttons(field), Command::Buttons(buttons)) => {
                self.change(field, Edit::Buttons(buttons))
            }
            (Pending::Rename(id), Command::Text(name)) => self.rename(id, name, live),
            (Pending::File(kind), Command::File(path)) => match kind {
                FileKind::Import | FileKind::Export => self.transfer(kind, path, live),
                FileKind::WireGuard | FileKind::Tailscale => {
                    let field = if kind == FileKind::WireGuard {
                        Field::WireGuardPath
                    } else {
                        Field::TailscalePath
                    };
                    self.change(
                        field,
                        Edit::VerifiedPath(path.to_str().ok_or_else(invalid)?.into()),
                    )
                }
                FileKind::NetBird => {
                    let mut data = String::new();
                    fs::File::open(path)?
                        .take(65537)
                        .read_to_string(&mut data)?;
                    if data.len() > 65536 {
                        return Err(invalid());
                    }
                    let key = setup_key_from_file(&data).ok_or_else(invalid)?;
                    self.change(Field::NetBirdKey, Edit::SetupKey(key.into()))
                }
            },
            (pending, _) => {
                self.pending = Some(pending);
                Ok(Signal::Stay)
            }
        }
    }
}

fn same_effect(a: &Effect, b: &Effect) -> bool {
    use Effect::*;
    matches!(
        (a, b),
        (Restart, Restart)
            | (SwapAb(_), SwapAb(_))
            | (SwapXy(_), SwapXy(_))
            | (DebugView(_), DebugView(_))
            | (
                Connect(_) | Disconnect | ReconnectNetBird,
                Connect(_) | Disconnect | ReconnectNetBird
            )
    )
}
