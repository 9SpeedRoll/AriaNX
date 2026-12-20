//! GPUI pages share the existing drafts and persistence with the desktop runner.
//! This code runs on the library owner, never on the render thread.
use crate::{Input, Snapshot, Update, view::prompt::Prompt};
use artemis_client::{
    about::{About, Effect},
    console::Console,
    control::Result,
    preferences::{self, Applets, Outcome, Preferences, Reply},
};
use artemis_display::{Action, Page};
use artemis_host_ui::{ProfileAction, keys::*};
use artemis_ui::presentation::KeyboardRequest;
use std::sync::mpsc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Browser,
    Settings,
    Profiles,
    About,
    Player,
}

impl Snapshot {
    pub fn panel(page: Page, revision: u64, section: Section) -> Self {
        Self {
            revision,
            section,
            keys: Vec::new(),
            page,
            settings: None,
            favorites: false,
            add_controls: 0,
        }
    }
}

pub struct Dialogs<'a>(pub &'a async_channel::Sender<Update>);
impl Applets for Dialogs<'_> {
    fn keyboard(&mut self, r: &KeyboardRequest) -> Result<Reply<String>> {
        let (reply, receive) = mpsc::sync_channel(1);
        self.0
            .send_blocking(Update::Prompt(Prompt::text(r, reply)))
            .map_err(|_| "Aria closed")?;
        Ok(receive.recv().unwrap_or(Reply::Exit))
    }
    fn capture(&mut self) -> Result<Reply<u64>> {
        let (reply, receive) = mpsc::sync_channel(1);
        self.0
            .send_blocking(Update::Prompt(Prompt::buttons(reply)))
            .map_err(|_| "Aria closed")?;
        Ok(receive.recv().unwrap_or(Reply::Exit))
    }
}

pub enum Panel {
    Settings(Box<Preferences>, Section),
    About(About),
}
impl Panel {
    pub fn settings(console: &mut Console, host: Option<usize>) -> Result<Self> {
        let shortcut = console.take_profile_action();
        let tab = console.take_settings_tab();
        let library = console.library_mut();
        let (menu, section) = match host {
            Some(i) => (
                Preferences::profiles_at(library, i, shortcut.unwrap_or(ProfileAction::Pick))?,
                Section::Profiles,
            ),
            None => {
                let mut menu = Preferences::settings(library)?;
                if let Some(i) = tab {
                    menu.menu_mut().select_tab(i);
                }
                (menu, Section::Settings)
            }
        };
        Ok(Self::Settings(Box::new(menu), section))
    }
    pub fn about(console: &mut Console) -> Result<Self> {
        let catalog = artemis_locale::Catalog::new(
            &console.library_mut().settings.global.app_locale,
            &preferences::locale(),
        )?;
        Ok(Self::About(About::aria(
            &catalog,
            env!("CARGO_PKG_VERSION"),
        )))
    }
    pub fn snapshot(&self, revision: u64) -> Snapshot {
        match self {
            Self::Settings(menu, section) => Snapshot::panel(menu.display(), revision, *section),
            Self::About(about) => Snapshot::panel(about.display(), revision, Section::About),
        }
    }
    fn apply(
        &mut self,
        mut action: Action,
        console: &mut Console,
        updates: &async_channel::Sender<Update>,
    ) -> Result<Outcome> {
        match self {
            Self::About(about) => match about.input(action) {
                Some(Effect::Back) => Ok(Outcome::Close),
                Some(Effect::Web(url)) => {
                    let _ = updates.send_blocking(Update::Web(url.to_owned()));
                    Ok(Outcome::Stay)
                }
                Some(Effect::CheckUpdates) => {
                    Err("Update checks are unavailable in this build.".into())
                }
                None => Ok(Outcome::Stay),
            },
            Self::Settings(menu, _) => {
                let library = console.library_mut();
                let home = library.home().to_owned();
                if let Action::Buttons(ref mut key) = action {
                    let p = &library.settings.stream;
                    if p.swap_ui_ab && matches!(*key, A | B) {
                        *key ^= A | B;
                    }
                    if p.swap_ui_xy && matches!(*key, X | Y) {
                        *key ^= X | Y;
                    }
                }
                menu.touch_with(action, library, &home, &mut Dialogs(updates))
            }
        }
    }
    pub fn run(
        mut self,
        console: &mut Console,
        revision: &mut u64,
        input: &mpsc::Receiver<Input>,
        updates: &async_channel::Sender<Update>,
    ) -> bool {
        let mut notice = None;
        loop {
            *revision += 1;
            let mut snap = self.snapshot(*revision);
            if let Some(message) = notice.take() {
                snap.page.footer = message;
                snap.page.footer_status = true;
            }
            if updates.send_blocking(Update::Page(Box::new(snap))).is_err() {
                return false;
            }
            let event = loop {
                match input.recv_timeout(std::time::Duration::from_millis(200)) {
                    Ok(event) if event.revision == *revision => break Some(event),
                    Ok(_) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return false,
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if let Self::Settings(menu, _) = &mut self {
                            let mesh = &mut console.library_mut().mesh;
                            if mesh.poll() {
                                menu.menu_mut().set_mesh_status(mesh.status());
                                break None;
                            }
                        }
                    }
                }
            };
            let Some(event) = event else { continue };
            match self.apply(event.gesture, console, updates) {
                Ok(Outcome::Close | Outcome::Saved(_)) => return true,
                Ok(Outcome::Exit) => return false,
                Ok(Outcome::Stay | Outcome::Effect(artemis_ui::Effect::None)) => {}
                Ok(Outcome::Effect(_)) => {
                    notice = Some("This action is unavailable on Windows.".into())
                }
                Err(e) => notice = Some(e.to_string()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use artemis_client::hosts::Library;
    #[test]
    fn settings_and_about_stay_in_the_browser_and_save_the_draft() {
        let home = tempfile::tempdir().unwrap();
        let mut console = Console::new(Library::open(home.path()).unwrap());
        let (updates, _rx) = async_channel::bounded(2);
        let mut panel = Panel::settings(&mut console, None).unwrap();
        let first = panel.snapshot(1);
        assert!(first.page.save_touch && first.page.tabs.len() >= 2);
        for i in 0..first.page.tabs.len() {
            panel.apply(Action::Tab(i), &mut console, &updates).unwrap();
            assert_eq!(panel.snapshot(2).page.tab, i);
        }
        assert!(matches!(
            panel
                .apply(Action::Buttons(PLUS), &mut console, &updates)
                .unwrap(),
            Outcome::Saved(_)
        ));
        let mut about = Panel::about(&mut console).unwrap();
        assert!(matches!(
            about.apply(Action::Back, &mut console, &updates).unwrap(),
            Outcome::Close
        ));
    }
}
