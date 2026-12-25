//! Playback has already returned the display and joined its worker. A
//! separate dialog owns input until dismissal, even if the network changes.
use super::{Console, Reload};
use artemis_display::Confirmation;

impl Console {
    pub fn stream_failed(&mut self, reason: &str) {
        self.retry = self.launched.take().map(super::Retry::Launch);
        self.relaunch = None;
        self.error(reason);
        self.stream_error = Some(std::mem::take(&mut self.message));
        self.shortcut = None;
        self.action = None;
        if let Some(pending) = &mut self.pending {
            pending.cancel.cancel();
            pending.reload = Reload::Retired;
        }
    }

    pub(super) fn stream_dialog(&self, ascii: bool) -> Option<Confirmation> {
        let reason = self.stream_error.as_deref()?;
        let catalog = self.catalog();
        let (title, accept, cancel) =
            catalog
                .as_deref()
                .filter(|_| !ascii)
                .map_or(("Error", "OK", "Close"), |c| {
                    (
                        c.get("error/dialog_header"),
                        c.frontend("OK"),
                        c.frontend("Close"),
                    )
                });
        let (title, accept, cancel) = match &self.retry {
            Some(super::Retry::Add(_)) => ("Could not add host", "Retry", "Back"),
            Some(super::Retry::Connect(..)) => ("Could not connect", "Retry", "Back"),
            Some(super::Retry::Launch(_)) => ("Stream stopped", "Retry", "Back"),
            None => (title, accept, cancel),
        };
        // The panel has three lines. Console::error supplies at most 74
        // printable ASCII bytes, so hard wrapping long words is safe here.
        let (first, rest) = if reason.len() > 37 {
            let split = reason[..37]
                .rfind(' ')
                .filter(|&i| i >= 20 && reason.len() - i <= 38)
                .unwrap_or(37);
            reason.split_at(split)
        } else {
            (reason, "")
        };
        Some(Confirmation {
            message: format!("{title}\n{first}\n{}", rest.trim_start()),
            cancel: format!("B  {cancel}"),
            accept: format!("A  {accept}"),
        })
    }
}
