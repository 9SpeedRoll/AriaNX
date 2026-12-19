use crate::{sample::hid::Raw, Backend, Pads, Peripherals, Sample};
use artemis_input::{Motors, MAX_CONTROLLERS};
use std::{
    marker::PhantomData,
    rc::Rc,
    sync::atomic::{AtomicBool, Ordering},
};

extern "C" {
    fn artemis_pad_open() -> u32;
    fn artemis_pad_sample(out: *mut Raw, capacity: u32) -> u32;
    fn artemis_pad_peripherals(out: *mut Peripherals);
    fn artemis_pad_rumble(device: u32, low: u16, high: u16, left: u16, right: u16) -> u32;
    fn artemis_pad_suspend() -> u32;
    fn artemis_pad_close();
}

static OPEN: AtomicBool = AtomicBool::new(false);

/// Owns the shim's single HID state. Never move it or share it across threads.
pub struct Libnx(PhantomData<Rc<()>>);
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
        Ok(Self::new(Libnx(PhantomData)))
    }
}

impl Backend for Libnx {
    fn peripherals(&mut self) -> Peripherals {
        let mut frame = Peripherals::default();
        // SAFETY: the shim writes one matching repr(C) record and retains no pointer.
        unsafe {
            artemis_pad_peripherals(&mut frame);
        }
        frame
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
