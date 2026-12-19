use alloc::{collections::VecDeque, rc::Rc};
use artemis_decoder::Nv12Frame;
use core::marker::PhantomData;

/// The backend signals completion once the GPU can no longer read the source.
/// wait must block until completion, including on device teardown.
pub trait Fence {
    fn is_complete(&self) -> bool;
    fn wait(&mut self);
}

/// Holds CPU upload buffers alive across decoder resets and session stops.
/// Keep the GPU device alive until this queue has been drained or dropped.
pub struct Uploads<F: Fence> {
    entries: VecDeque<(F, Nv12Frame)>,
    capacity: usize,
    _owner: PhantomData<Rc<()>>,
}

impl<F: Fence> Uploads<F> {
    pub fn new(capacity: usize) -> Option<Self> {
        if !(1..=16).contains(&capacity) {
            return None;
        }
        Some(Self {
            entries: VecDeque::with_capacity(capacity),
            capacity,
            _owner: PhantomData,
        })
    }

    pub fn reap(&mut self) {
        while self
            .entries
            .front()
            .is_some_and(|(fence, _)| fence.is_complete())
        {
            self.entries.pop_front();
        }
    }

    /// Return the unsubmitted image on saturation. The backend must return
    /// a fence covering all GPU reads before returning from submit.
    pub fn try_submit(
        &mut self,
        image: Nv12Frame,
        submit: impl FnOnce(&Nv12Frame) -> F,
    ) -> Result<(), Nv12Frame> {
        self.reap();
        if self.entries.len() == self.capacity {
            return Err(image);
        }
        let fence = submit(&image);
        self.entries.push_back((fence, image));
        Ok(())
    }

    pub fn drain(&mut self) {
        while let Some((fence, _)) = self.entries.front_mut() {
            fence.wait();
            self.entries.pop_front();
        }
    }
}

impl<F: Fence> Drop for Uploads<F> {
    fn drop(&mut self) {
        self.drain();
    }
}
