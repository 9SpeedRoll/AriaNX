//! The optional raw USB mouse for one stream. Its native half is rawmouse.c.
//! What happened is saved to usb-mouse.txt when the stream ends.
use crate::hud::MouseCapture;
use artemis_pad::{
    usb_mouse::{Layout, Merge},
    MouseSource, Peripherals,
};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU8, Ordering},
    time::{Duration, Instant},
};

/// Longer without a read than this and the queued motion is no longer wanted.
const STALE: Duration = Duration::from_millis(100);
/// The native queue. One read must be able to empty it, or old motion that was
/// dropped as stale would be followed by the rest of the same backlog.
const RING: usize = 1024;

/// Read by the HUD. Zero is off, otherwise one more than the capture state.
static STATE: AtomicU8 = AtomicU8::new(0);

fn publish(state: Option<MouseCapture>) {
    STATE.store(state.map_or(0, |s| s as u8 + 1), Ordering::Relaxed);
}

pub(crate) fn state() -> Option<MouseCapture> {
    use MouseCapture::*;
    [Waiting, Captured, Unsupported]
        .get(usize::from(STATE.load(Ordering::Relaxed)).checked_sub(1)?)
        .copied()
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Status {
    claimed: u32,
    generation: u32,
    reports: u32,
    dropped: u32,
    result: u32,
    descriptor_length: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Report {
    length: u8,
    data: [u8; 63],
}

extern "C" {
    fn artemis_raw_mouse_start() -> bool;
    fn artemis_raw_mouse_stop();
    fn artemis_raw_mouse_status(out: *mut Status);
    fn artemis_raw_mouse_descriptor(out: *mut u8, capacity: u32) -> u32;
    fn artemis_raw_mouse_read(out: *mut Report, capacity: u32) -> u32;
}

pub(crate) struct RawMouse {
    log: PathBuf,
    generation: u32,
    layout: Option<Layout>,
    descriptor: Vec<u8>,
    merge: Merge,
    read: Instant,
    reports: Vec<Report>,
}

impl RawMouse {
    pub fn start(home: &std::path::Path) -> Option<Box<Self>> {
        // SAFETY: the owner stops the worker when dropped.
        unsafe { artemis_raw_mouse_start() }.then(|| {
            publish(Some(MouseCapture::Waiting));
            Box::new(Self {
                log: home.join("usb-mouse.txt"),
                generation: 0,
                layout: None,
                descriptor: Vec::new(),
                merge: Merge::default(),
                read: Instant::now(),
                reports: vec![
                    Report {
                        length: 0,
                        data: [0; 63],
                    };
                    RING
                ],
            })
        })
    }

    fn status() -> Status {
        let mut status = Status::default();
        // SAFETY: the shim writes one matching record.
        unsafe { artemis_raw_mouse_status(&mut status) };
        status
    }
}

impl MouseSource for RawMouse {
    fn captured(&self) -> bool {
        self.layout.is_some() && Self::status().claimed != 0
    }

    fn merge(&mut self, frame: &mut Peripherals) {
        let status = Self::status();
        if status.claimed == 0 {
            // The system mouse is in the frame. Forget any held raw button.
            self.merge = Merge::default();
            publish(Some(MouseCapture::Waiting));
            return;
        }
        if status.generation != self.generation {
            self.generation = status.generation;
            let mut bytes = vec![0; 4096];
            // SAFETY: the shim writes at most the capacity given.
            let length = unsafe { artemis_raw_mouse_descriptor(bytes.as_mut_ptr(), 4096) };
            bytes.truncate(length as usize);
            self.layout = Layout::parse(&bytes);
            self.descriptor = bytes;
            self.merge = Merge::default();
        }
        publish(Some(match self.layout {
            Some(_) => MouseCapture::Captured,
            None => MouseCapture::Unsupported,
        }));
        let stale = self.read.elapsed() > STALE;
        self.read = Instant::now();
        // SAFETY: the shim writes at most the capacity given. One reader.
        let count = unsafe { artemis_raw_mouse_read(self.reports.as_mut_ptr(), RING as u32) };
        if let Some(layout) = &self.layout {
            let reports = self
                .reports
                .iter()
                .take(count as usize)
                .map(|r| &r.data[..usize::from(r.length).min(r.data.len())]);
            self.merge.apply(layout, reports, stale, frame);
        }
    }
}

impl Drop for RawMouse {
    fn drop(&mut self) {
        // SAFETY: joins the worker, after which its records no longer change.
        unsafe { artemis_raw_mouse_stop() };
        publish(None);
        let status = Self::status();
        let descriptor: String = self.descriptor.iter().map(|b| format!("{b:02x}")).collect();
        let text = format!(
            "claims {}\nreports {}\ndropped {}\nlast result {:#x}\nlayout {:?}\ndescriptor {descriptor}\n",
            status.generation, status.reports, status.dropped, status.result, self.layout,
        );
        let _ = std::fs::write(&self.log, text);
    }
}
