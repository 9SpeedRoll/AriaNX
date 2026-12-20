//! A manual refresh keeps the cached grid interactive. Host-changing commands
//! wait for the authenticated snapshot and retain the user's original selection.
use super::{Console, Effect, Reply, Result};

pub(super) enum Reload {
    Other,
    Required,
    Manual,
    Queued(Box<Effect>),
}

impl Console {
    pub(super) fn after_reload(&mut self, reply: Reply, effect: Effect) -> Result<()> {
        let Reply::Apps(index, fresh) = reply else {
            return Err("Expected a refreshed application list".into());
        };
        let prior = self.apps.as_ref().ok_or("Connection closed.")?;
        let (host, selected) = match &effect {
            Effect::Launch(action) => (action.host, Some(&action.app)),
            Effect::Forwarder { host, app } => (*host, Some(app)),
            Effect::Quit { host, app_id } => (*host, prior.apps.iter().find(|a| a.id == *app_id)),
            _ => return Err("Unexpected application action".into()),
        };
        let old = prior.host.info();
        let new = fresh.host.info();
        let unchanged = index == host
            && self.browser.host_index() == host
            && old.current_game == new.current_game
            && old.current_game_uuid == new.current_game_uuid
            && selected.is_some_and(|app| {
                let mut matches = fresh.apps.iter().filter(|a| a.id == app.id);
                matches
                    .next()
                    .is_some_and(|a| a.name == app.name && a.uuid == app.uuid)
                    && matches.next().is_none()
            });
        // Even on mismatch, publish the fresh list so the user can choose
        // again. Launch and quit still do their final checks on the wire.
        self.apply(Reply::Apps(index, fresh))?;
        if !unchanged {
            return Err("Host or application changed. Please choose again.".into());
        }
        self.dispatch(effect).map(|_| ())
    }
}
