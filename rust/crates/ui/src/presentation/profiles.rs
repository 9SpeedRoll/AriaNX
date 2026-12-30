use super::*;
use artemis_settings::Profile;

/// Reserve live settings filenames irrespective of path spelling. The SD
/// card may be case-insensitive and the selected directory may alias home.
pub fn settings_document(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return true;
    };
    [
        "settings.json",
        "artemis_stream.json",
        "artemis_advanced_stream.json",
        "artemis_apollo_hosts.json",
        "artemis_motion.json",
        "artemis_video_scale.json",
        "artemis_zoom_pan.json",
        "artemis_display.json",
        "artemis_input.json",
        "artemis_wol_overrides.json",
    ]
    .iter()
    .any(|reserved| name.eq_ignore_ascii_case(reserved))
}

/// Import may read these locations, but no profile export or overwrite may
/// write into another client. Check the raw path before filesystem access,
/// including both separators and the case-insensitive SD card spelling.
// AriaNX-<16 hex of the host credential>-<app id>, as launch shortcuts are named.
fn is_shortcut(name: &str) -> bool {
    name.strip_prefix("arianx-").is_some_and(|rest| {
        let rest = rest.as_bytes();
        rest.len() > 17 && rest[..16].iter().all(u8::is_ascii_hexdigit) && rest[16] == b'-'
    })
}

pub fn profile_export_allowed(path: &Path) -> bool {
    let Some(raw) = path.to_str() else {
        return false;
    };
    !settings_document(path)
        && !raw.rsplit(['/', '\\', ':']).skip(1).any(|part| {
            // Both recovery mechanisms reject any unexpected directory
            // entries. Even creating an unrelated file can block recovery.
            let name = part.trim_end_matches(['.', ' ']).to_ascii_lowercase();
            part.trim_end_matches(' ') == ".."
                || name.ends_with(".artemis-swap")
                || name.starts_with("arianx-rust-")
                || is_shortcut(&name)
                || matches!(
                    name.as_str(),
                    "artemis-switch"
                        | "arianx-rust"
                        | "artemis-nx"
                        | "moonlight-switch"
                        | "arianx.nro.update"
                )
        })
}

fn profile<'a>(store: &'a ProfileStore, id: &str) -> io::Result<&'a Profile> {
    store
        .get(id)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Profile no longer exists"))
}

fn persist(live: &mut Live<'_>, next: ProfileStore) -> io::Result<()> {
    next.save(live.home)?;
    *live.store = next;
    Ok(())
}

impl Menu {
    /// Switch uses a picker and a file manager. Other frontends retain
    /// the full editor. A named preset must never become a settings draft.
    pub fn lock_profiles(&mut self, store: &ProfileStore) {
        if let Source::Host { editor, .. } = &mut self.source {
            *editor = None;
            self.read_only_profiles = true;
            self.browser(store, None);
        }
    }

    pub(super) fn browser(&mut self, store: &ProfileStore, focus: Option<&str>) {
        let Source::Host { host, manage, .. } = &self.source else {
            return;
        };
        let c = &self.catalog;
        let selected = store.selected_for_host(host).map_or("", |p| p.id.as_str());
        let mut rows = Vec::new();
        let title = if *manage {
            if store.list().is_empty() {
                let mut empty = Item::new(Op::Cancel, c.get("host/manage_profile_none"));
                empty.enabled = false;
                rows.push(empty);
            }
            "artemis/settings/manage_profiles"
        } else {
            rows.push(
                Item::new(
                    Op::Profile(String::new()),
                    c.get("host/stream_profile_global"),
                )
                .value(if selected.is_empty() {
                    c.frontend("Selected")
                } else {
                    ""
                }),
            );
            "host/stream_profile"
        };
        for p in store
            .list()
            .iter()
            .filter(|_| !*manage || !self.read_only_profiles)
        {
            let active = selected == p.id;
            if !*manage && p.hidden && !active {
                continue;
            }
            let (width, height) = p.dimensions(1280, 720);
            let mut detail = format!(
                "{}{}x{} {}fps",
                if !active {
                    String::new()
                } else if self.read_only_profiles || self.caps.desktop {
                    "Selected for this host  ".into()
                } else {
                    format!("{} · ", c.frontend("Selected"))
                },
                width,
                height,
                p.fps
            );
            if self.read_only_profiles || self.caps.desktop {
                detail.push_str(&format!("  {} Mbps", p.bitrate_kbps as f32 / 1000.0));
            }
            if p.hidden {
                detail.push_str(" / ");
                detail.push_str(c.get("artemis/settings/profile_hidden"));
            }
            if !self.caps.desktop && p.high_resolution_may_lag() {
                detail.push_str(" / ");
                detail.push_str(c.get("settings/may_lag"));
            }
            rows.push(Item::new(Op::Profile(p.id.clone()), &p.name).value(&detail));
        }
        if *manage {
            for (op, key) in [
                (Op::Create, "artemis/settings/create_profile"),
                (Op::Defaults, "artemis/settings/add_missing_defaults"),
                (Op::Export, "artemis/settings/export_profiles"),
                (Op::Import, "artemis/settings/import_profiles"),
            ] {
                if !self.read_only_profiles || matches!(op, Op::Export | Op::Import) {
                    rows.push(Item::new(op, c.get(key)));
                }
            }
        } else {
            rows.push(Item::new(
                Op::Manage,
                c.get("artemis/settings/manage_profiles"),
            ));
        }
        self.panel = Panel::new(c.get(title), rows);
        self.panel
            .focus(&Op::Profile(focus.unwrap_or(selected).to_owned()));
    }

    pub(super) fn save(&mut self, live: &mut Live<'_>) -> io::Result<Signal> {
        match &mut self.source {
            Source::Global { draft, effects, .. } => {
                // Preserve host and endpoint changes made outside the menu.
                let mut next = live.settings.clone();
                next.global = draft.global.clone();
                next.stream = draft.stream.clone();
                next.zoom_pan = draft.zoom_pan;
                next.mapping_layouts = draft.mapping_layouts.clone();
                if draft.show_fps != self.original_fps.0 {
                    next.show_fps = draft.show_fps;
                }
                if draft.fps_position != self.original_fps.1 {
                    next.fps_position = draft.fps_position;
                }
                next.save_with_fps(live.home, live.settings)?;
                *live.settings = next;
                Ok(Signal::Saved(std::mem::take(effects)))
            }
            Source::Host {
                editor,
                host,
                start,
                ..
            } => {
                let mut next = live.store.clone();
                // Keep the editor available to retry if validation or SD I/O fails.
                let draft = editor.as_deref().ok_or_else(invalid)?;
                let id = draft.stage(&mut next, host).map_err(|_| invalid())?;
                persist(live, next)?;
                *editor = None;
                if matches!(start, ProfileStart::New | ProfileStart::Edit) {
                    return Ok(Signal::Saved(Vec::new()));
                }
                self.browser(live.store, Some(&id));
                Ok(Signal::Stay)
            }
        }
    }

    pub(super) fn browser_command(
        &mut self,
        cmd: Command,
        live: &mut Live<'_>,
    ) -> io::Result<Signal> {
        let selected = self.panel.selected().cloned().ok_or_else(invalid)?;
        if self.read_only_profiles && !matches!(cmd, Command::Accept) {
            return Ok(Signal::Stay);
        }
        let op = match (selected, cmd) {
            (Op::Profile(id), Command::Edit) if !id.is_empty() => Op::Edit(id),
            (Op::Profile(id), Command::Delete) if !id.is_empty() => Op::Delete(id),
            (Op::Profile(id), Command::Save) if !id.is_empty() => Op::Rename(id),
            (op, Command::Accept) => op,
            _ => return Ok(Signal::Stay),
        };
        self.profile_action(op, live)
    }

    pub(super) fn profile_action(&mut self, op: Op, live: &mut Live<'_>) -> io::Result<Signal> {
        let Source::Host {
            host,
            fallback,
            manage,
            editor,
            ..
        } = &mut self.source
        else {
            return Err(invalid());
        };
        let c = &self.catalog;
        match op {
            Op::Profile(id) if *manage => {
                let p = profile(live.store, &id)?;
                self.modal = Some(Panel::new(
                    &format!("{} / {}", c.get("host/manage_profile"), p.name),
                    vec![
                        Item::new(Op::Edit(id.clone()), c.get("common/edit")),
                        Item::new(Op::Rename(id.clone()), c.get("host/rename_profile")),
                        Item::new(
                            Op::Duplicate(id.clone()),
                            c.get("artemis/settings/duplicate_profile"),
                        ),
                        Item::new(
                            Op::Hide(id.clone()),
                            c.get(if p.hidden {
                                "artemis/settings/show_profile"
                            } else {
                                "artemis/settings/hide_profile"
                            }),
                        ),
                        Item::new(Op::Delete(id), c.get("common/remove")),
                    ],
                ));
            }
            Op::Profile(id) => {
                if !id.is_empty() {
                    profile(live.store, &id)?;
                }
                let mut next = live.store.clone();
                next.select_for_host(host, &id);
                if id.is_empty() {
                    if let Some(saved) = fallback {
                        next.select_for_host(saved, "");
                    }
                }
                persist(live, next)?;
                return Ok(Signal::Saved(Vec::new()));
            }
            Op::Manage => {
                *manage = true;
                self.browser(live.store, None)
            }
            Op::Create | Op::Edit(_) => {
                let ed = if let Op::Edit(id) = op {
                    ProfileEditor::edit(live.settings, live.store, &id, self.caps)
                        .map_err(|_| invalid())?
                } else {
                    ProfileEditor::create(live.settings, self.caps)
                };
                *editor = Some(Box::new(ed));
                self.form(None)
            }
            Op::Rename(id) => {
                let p = profile(live.store, &id)?;
                self.pending = Some(Pending::Rename(id));
                return Ok(Signal::Keyboard(KeyboardRequest {
                    title: c.get("host/rename_profile_title").into(),
                    hint: String::new(),
                    initial: p.name.chars().take(40).collect(),
                    limit: 40,
                    numeric: false,
                    signed: false,
                    sensitive: false,
                }));
            }
            Op::Duplicate(id) => {
                let mut next = live.store.clone();
                let copy = next.duplicate(&id, "").ok_or_else(invalid)?;
                persist(live, next)?;
                self.browser(live.store, Some(&copy));
            }
            Op::Hide(id) => {
                let mut next = live.store.clone();
                let mut p = profile(&next, &id)?.clone();
                p.hidden = !p.hidden;
                next.update(p);
                persist(live, next)?;
                self.browser(live.store, Some(&id));
            }
            Op::Delete(id) => {
                let name = &profile(live.store, &id)?.name;
                self.modal = Some(Panel::new(
                    &format!("{} / {name}", c.get("host/delete_profile_message")),
                    vec![
                        Item::new(Op::Cancel, c.get("common/cancel")),
                        Item::new(Op::Remove(id), c.get("common/remove")),
                    ],
                ));
            }
            Op::Remove(id) => {
                let mut next = live.store.clone();
                if !next.remove(&id) {
                    return Err(invalid());
                }
                persist(live, next)?;
                self.browser(live.store, None);
            }
            Op::Defaults => {
                let mut next = live.store.clone();
                let count = next.add_missing_defaults();
                if count == 0 {
                    self.message = c.get("artemis/settings/add_missing_defaults_none").into()
                } else {
                    persist(live, next)?;
                    self.message = format!(
                        "{} ({count})",
                        c.get("artemis/settings/add_missing_defaults_done")
                    );
                    self.browser(live.store, None);
                }
            }
            Op::Import => return Ok(self.file(FileKind::Import)),
            Op::Overwrite(path) => self.export(live.store, &path)?,
            Op::Export => return Ok(self.file(FileKind::Export)),
            _ => return Err(invalid()),
        }
        Ok(Signal::Stay)
    }

    pub(super) fn rename(
        &mut self,
        id: String,
        name: String,
        live: &mut Live<'_>,
    ) -> io::Result<Signal> {
        if name.is_empty() {
            return Ok(Signal::Stay);
        }
        if name.contains('\0') || name.chars().count() > 40 {
            return Err(invalid());
        }
        let mut next = live.store.clone();
        if !next.rename(&id, &name) {
            return Err(invalid());
        }
        persist(live, next)?;
        self.browser(live.store, Some(&id));
        Ok(Signal::Stay)
    }

    fn export(&mut self, store: &ProfileStore, path: &Path) -> io::Result<()> {
        // Also guard the confirmed overwrite route at the point of writing.
        if !profile_export_allowed(path) {
            return Err(invalid());
        }
        store.export_json(path)?;
        self.message = format!(
            "{} {}",
            self.catalog.get("artemis/settings/export_profiles_done"),
            path.display()
        );
        Ok(())
    }

    pub(super) fn transfer(
        &mut self,
        kind: FileKind,
        path: PathBuf,
        live: &mut Live<'_>,
    ) -> io::Result<Signal> {
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            return Err(invalid());
        }
        match kind {
            FileKind::Import => {
                let mut next = live.store.clone();
                let count = next.import_json(path, true)?;
                persist(live, next)?;
                self.browser(live.store, None);
                self.message = format!(
                    "{} ({count})",
                    self.catalog.get("artemis/settings/import_profiles_done")
                );
            }
            FileKind::Export if !profile_export_allowed(&path) => return Err(invalid()),
            FileKind::Export if artemis_settings::open_saved(&path)?.is_some() => {
                let name = path.file_name().ok_or_else(invalid)?.to_string_lossy();
                let title = format!(
                    "{} / {name}",
                    self.catalog.get("artemis/settings/export_profiles")
                );
                self.modal = Some(Panel::new(
                    &title,
                    vec![
                        Item::new(Op::Cancel, self.catalog.get("common/cancel")),
                        Item::new(Op::Overwrite(path), self.catalog.get("common/confirm")),
                    ],
                ));
            }
            FileKind::Export => self.export(live.store, &path)?,
            _ => return Err(invalid()),
        }
        Ok(Signal::Stay)
    }
}
