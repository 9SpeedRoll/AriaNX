//! A manual refresh keeps the cached grid interactive. Host-changing commands
//! wait for the authenticated snapshot and retain the user's original selection.
use super::{App, Console, Effect, Reply, Result};

pub(super) enum Reload {
    Other,
    Required,
    /// Discard a superseded reply and any queued command after a failed stream.
    Retired,
    Manual,
    Queued(Box<Effect>),
}

impl Console {
    pub(super) fn after_reload(&mut self, reply: Reply, mut effect: Effect) -> Result<()> {
        let Reply::Apps(index, fresh) = reply else {
            return Err("Expected a refreshed application list".into());
        };
        let prior = self.apps.as_ref().ok_or("Connection closed.")?;
        let (host, selected) = match &effect {
            Effect::Launch(action) => (action.host, Some(&action.app)),
            Effect::Forwarder {
                host,
                app,
                from_favorite: false,
                ..
            } => (*host, Some(app)),
            Effect::Quit { host, app_id } => (*host, App::unique(&prior.apps, *app_id)),
            _ => return Err("Unexpected application action".into()),
        };
        let old = prior.host.info();
        let new = fresh.host.info();
        let order = selected
            .and_then(|app| app.resolve_in(&fresh.apps))
            .map(|app| app.server_order);
        // A learned MAC may select a different saved profile after refresh.
        // Never launch a configuration the user did not confirm.
        let saved = self.library.hosts.list().get(host).ok_or("Unknown host")?;
        let unchanged = super::model(&self.library, Some(prior), None).profile_key(saved)
            == super::model(&self.library, Some(&fresh), None).profile_key(saved)
            && index == host
            && self.browser.host_index() == host
            && old.current_game == new.current_game
            && old.current_game_uuid == new.current_game_uuid;
        // Even on mismatch, publish the fresh list so the user can choose
        // again. Launch and quit still do their final checks on the wire.
        self.apply(Reply::Apps(index, fresh))?;
        let Some(order) = order.filter(|_| unchanged) else {
            return Err("Host or application changed. Please choose again.".into());
        };
        match &mut effect {
            Effect::Launch(action) => action.app.server_order = order,
            Effect::Forwarder { app, .. } => app.server_order = order,
            _ => {}
        }
        self.dispatch(effect).map(|_| ())
    }
}
