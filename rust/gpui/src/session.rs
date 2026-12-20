//! The SDL thread owns only the media surface and input. The GPUI browser
//! receives low-rate snapshots. Never wait for a paint on the media thread.
use crate::{Input, Section, Snapshot, Update};
use artemis_desktop::{Platform, StreamFrontend};
use artemis_display::{Action, Page};
use std::{cell::Cell, sync::mpsc};

pub struct Session<'a> {
    pub input: &'a mpsc::Receiver<Input>,
    pub updates: &'a async_channel::Sender<Update>,
    pub revision: Cell<u64>,
    pub last: std::cell::RefCell<Option<(String, Vec<String>)>>,
}
impl Platform for Session<'_> {
    fn frontend(&self) -> Option<&dyn StreamFrontend> {
        Some(self)
    }
}
impl StreamFrontend for Session<'_> {
    fn publish(&self, page: Page, keys: Vec<Vec<&'static str>>, activate: bool) -> bool {
        let layout = (
            page.title.clone(),
            page.rows.iter().map(|r| r.label.clone()).collect(),
        );
        let changed = self.last.borrow().as_ref() != Some(&layout);
        let serial = self.revision.get() + u64::from(changed);
        let mut snap = Snapshot::panel(page, serial, Section::Player);
        snap.keys = keys;
        if self
            .updates
            .try_send(Update::Stream(Box::new(snap), activate))
            .is_err()
        {
            return false;
        }
        if changed {
            self.revision.set(serial);
            *self.last.borrow_mut() = Some(layout);
        }
        true
    }
    fn command(&self) -> Option<Action> {
        match self.input.try_recv() {
            Ok(input) if input.revision == self.revision.get() => Some(input.gesture),
            Err(mpsc::TryRecvError::Disconnected) => Some(Action::Buttons(u64::MAX)),
            _ => None,
        }
    }
}
