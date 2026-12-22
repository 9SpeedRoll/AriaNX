//! Immediate control sends while the tunnel worker waits for the network.
//!
//! The worker owns the engine. It lends the engine to one sender thread only
//! for its bounded idle wait. Moonlight's input thread queues a packet, sets a
//! flag and returns. It never runs the engine or waits for a socket call.
//! If the worker is busy, it drains the same queue at the end of its turn.
use std::sync::{Condvar, Mutex, MutexGuard};

/// The queue side does not need to know what the worker lends.
pub(crate) trait Signal: Send + Sync {
    /// Call after publishing work, without holding the queue lock.
    fn signal(&self);
}

struct State<T> {
    loan: Option<T>,
    wanted: bool,
    stopped: bool,
}

pub(crate) struct Lane<T> {
    state: Mutex<State<T>>,
    sender: Condvar,
    owner: Condvar,
}

impl<T> Default for Lane<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                loan: None,
                wanted: false,
                stopped: false,
            }),
            sender: Condvar::new(),
            owner: Condvar::new(),
        }
    }
}

impl<T: Send> Signal for Lane<T> {
    fn signal(&self) {
        let mut s = self.lock();
        s.wanted = true;
        let parked = s.loan.is_some();
        drop(s);
        // While the worker is busy a wake would only find nothing to borrow.
        if parked {
            self.sender.notify_one();
        }
    }
}

impl<T> Lane<T> {
    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap()
    }

    /// The worker calls this immediately before it drains the queues.
    pub fn begin_drain(&self) {
        self.lock().wanted = false;
    }

    /// Refuses the loan if work arrived after the last drain. The worker must
    /// then take another turn instead of waiting.
    pub fn lend(&self, value: T) -> Result<(), T> {
        let mut s = self.lock();
        if s.wanted || s.stopped {
            return Err(value);
        }
        debug_assert!(s.loan.is_none());
        s.loan = Some(value);
        Ok(())
    }

    /// Waits only for a send already in progress. Call once per accepted loan.
    pub fn reclaim(&self) -> T {
        let mut s = self.lock();
        loop {
            if let Some(value) = s.loan.take() {
                return value;
            }
            s = self.owner.wait(s).unwrap();
        }
    }

    /// `work` borrows the loan. `finish` runs after returning it, so a slow
    /// socket call never keeps the worker from received video.
    pub fn serve<R>(&self, mut work: impl FnMut(&mut T) -> R, mut finish: impl FnMut(R)) {
        loop {
            let mut s = self
                .sender
                .wait_while(self.lock(), |s| {
                    !s.stopped && !(s.wanted && s.loan.is_some())
                })
                .unwrap();
            if s.stopped {
                return;
            }
            s.wanted = false;
            let mut value = s.loan.take().unwrap();
            drop(s);
            let result = work(&mut value);
            self.lock().loan = Some(value);
            self.owner.notify_one();
            finish(result);
        }
    }

    pub fn stop(&self) {
        self.lock().stopped = true;
        self.sender.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{mpsc, Arc},
        time::{Duration, Instant},
    };

    #[test]
    fn work_after_the_last_drain_refuses_the_loan() {
        let lane = Lane::default();
        lane.signal();
        assert_eq!(lane.lend(1), Err(1));
        lane.begin_drain();
        assert_eq!(lane.lend(1), Ok(()));
        assert_eq!(lane.reclaim(), 1);
        lane.stop();
        assert_eq!(lane.lend(2), Err(2));
    }

    #[test]
    fn every_item_is_taken_once_in_order_under_contention() {
        const COUNT: u32 = 20_000;
        let lane = Arc::new(Lane::<Vec<u32>>::default());
        let queue = Arc::new(Mutex::new(Vec::new()));
        let sender = {
            let (lane, queue) = (lane.clone(), queue.clone());
            std::thread::spawn(move || {
                lane.serve(|out| out.append(&mut queue.lock().unwrap()), |()| {})
            })
        };
        let producer = {
            let (lane, queue) = (lane.clone(), queue.clone());
            std::thread::spawn(move || {
                for i in 0..COUNT {
                    queue.lock().unwrap().push(i);
                    lane.signal();
                }
            })
        };
        let mut out = Vec::new();
        let until = Instant::now() + Duration::from_secs(20);
        while out.len() < COUNT as usize {
            assert!(Instant::now() < until, "lost a wakeup at {}", out.len());
            lane.begin_drain();
            out.append(&mut queue.lock().unwrap());
            match lane.lend(out) {
                Ok(()) => {
                    std::thread::yield_now();
                    out = lane.reclaim();
                }
                Err(value) => out = value,
            }
        }
        producer.join().unwrap();
        lane.stop();
        sender.join().unwrap();
        assert!(out.iter().copied().eq(0..COUNT));
    }

    // The worker's idle wait is deliberately far longer than the 1 ms used on
    // the Switch, so a pass cannot come from the wait expiring.
    #[test]
    fn parked_worker_does_not_delay_a_send() {
        let lane = Arc::new(Lane::<u8>::default());
        let (tx, rx) = mpsc::channel();
        let sender = {
            let lane = lane.clone();
            std::thread::spawn(move || lane.serve(|v| *v += 1, |()| tx.send(()).unwrap()))
        };
        lane.lend(0).unwrap();
        lane.signal();
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(lane.reclaim(), 1);
        lane.stop();
        sender.join().unwrap();
    }
}
