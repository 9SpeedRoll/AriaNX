use crate::{sample::hid::Raw, Backend, Pads, Peripherals, Sample, TouchSnapshot};
use artemis_input::{ConsoleSample, Motors, MAX_CONTROLLERS};
use std::{
    cell::Cell,
    marker::PhantomData,
    sync::atomic::{AtomicBool, Ordering},
};

extern "C" {
    fn artemis_pad_open() -> u32;
    fn artemis_pad_sample(out: *mut Raw, capacity: u32) -> u32;
    fn artemis_pad_previous(device: u32, index: u32, out: *mut Raw) -> u32;
    fn artemis_pad_peripherals(out: *mut Peripherals);
    fn artemis_pad_previous_touch(index: u32, out: *mut TouchSnapshot) -> u32;
    fn artemis_pad_console_start() -> u32;
    fn artemis_pad_console_read(out: *mut ConsoleSample) -> u32;
    fn artemis_pad_console_stop();
    fn artemis_pad_rumble(device: u32, low: u16, high: u16, left: u16, right: u16) -> u32;
    fn artemis_pad_suspend() -> u32;
    fn artemis_pad_close();
}

static OPEN: AtomicBool = AtomicBool::new(false);

/// Single owner, Send but not Sync. The UI opens and closes the shim.
/// A scoped worker can borrow it exclusively while the UI presents.
pub struct Libnx(PhantomData<Cell<()>>, Option<Box<dyn crate::MouseSource>>);
pub type SwitchPads = Pads<Libnx>;

impl Pads<Libnx> {
    /// Open on the UI thread after the application's padConfigureInput.
    /// Returns a libnx Result code or u32::MAX if another sampler owns HID.
    pub fn open() -> Result<Self, u32> {
        if OPEN.swap(true, Ordering::AcqRel) {
            return Err(u32::MAX);
        }
        // SAFETY: OPEN grants exclusive access until the Libnx guard is dropped.
        let rc = unsafe { artemis_pad_open() };
        if rc != 0 {
            OPEN.store(false, Ordering::Release);
            return Err(rc);
        }
        Ok(Self::new(Libnx(PhantomData, None)))
    }

    /// Replace the system mouse until the sampler is dropped.
    pub fn set_mouse_source(&mut self, source: Box<dyn crate::MouseSource>) {
        self.backend.1 = Some(source);
    }
}

impl Backend for Libnx {
    fn mouse_captured(&self) -> bool {
        self.1.as_ref().is_some_and(|source| source.captured())
    }
    fn start_console_motion(&mut self) -> bool {
        // SAFETY: The sampler holds exclusive access to the shim.
        unsafe { artemis_pad_console_start() != 0 }
    }
    fn read_console_motion(&mut self) -> Option<ConsoleSample> {
        const _: () = assert!(std::mem::size_of::<ConsoleSample>() == 56);
        let mut sample = ConsoleSample::default();
        // SAFETY: the shim copies one repr(C) record and retains no pointer.
        (unsafe { artemis_pad_console_read(&mut sample) } != 0).then_some(sample)
    }
    fn stop_console_motion(&mut self) {
        // SAFETY: the exclusive owner is the only caller. Stop is idempotent.
        unsafe { artemis_pad_console_stop() }
    }
    fn peripherals(&mut self) -> Peripherals {
        let mut frame = Peripherals::default();
        // SAFETY: the shim writes one matching repr(C) record and retains no pointer.
        unsafe {
            artemis_pad_peripherals(&mut frame);
        }
        if let Some(source) = &mut self.1 {
            source.merge(&mut frame);
        }
        frame
    }
    fn previous_touch(&self, index: u32) -> Option<TouchSnapshot> {
        let mut snapshot = TouchSnapshot::default();
        // SAFETY: The Libnx guard owns this exclusive snapshot until the next poll.
        (unsafe { artemis_pad_previous_touch(index, &mut snapshot) } != 0).then_some(snapshot)
    }
    fn sample(&mut self, out: &mut [Sample; MAX_CONTROLLERS]) -> usize {
        let mut raw = [Raw::default(); MAX_CONTROLLERS];
        // SAFETY: the shim writes at most capacity Raw records and retains no pointer.
        let count = unsafe { artemis_pad_sample(raw.as_mut_ptr(), raw.len() as u32) } as usize;
        for (dest, source) in out.iter_mut().zip(raw).take(count) {
            *dest = source.into();
        }
        count.min(MAX_CONTROLLERS)
    }
    fn previous_pad(&self, device: u32, index: u32) -> Option<artemis_input::Pad> {
        let mut raw = Raw::default();
        // SAFETY: the exclusive sampler copies one Raw record and retains no pointer.
        let found = unsafe { artemis_pad_previous(device, index, &mut raw) };
        (found != 0).then(|| Sample::from(raw).pad)
    }
    fn rumble(&mut self, device: u32, motors: Motors) -> bool {
        let [low, high] = motors.main;
        let [left, right] = motors.triggers;
        // SAFETY: exclusive guard, scalar arguments, token checked in the shim.
        unsafe { artemis_pad_rumble(device, low, high, left, right) == 0 }
    }
    fn suspend(&mut self) -> bool {
        // SAFETY: exclusive guard; repeated shutdown is supported.
        unsafe { artemis_pad_suspend() == 0 }
    }
}

impl Drop for Libnx {
    fn drop(&mut self) {
        // SAFETY: release ownership only after the last native call completes.
        unsafe {
            artemis_pad_close();
        }
        OPEN.store(false, Ordering::Release);
    }
}
