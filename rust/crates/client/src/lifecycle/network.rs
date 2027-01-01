//! One application-owned NIFM reader. A stream borrows it without taking
//! responsibility for joining a synchronous service call on disconnect.
use std::{
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc::{self, Receiver, SyncSender},
        Mutex, MutexGuard,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

static EPOCH: AtomicU32 = AtomicU32::new(0);

pub(crate) fn interrupt() {
    EPOCH.fetch_add(1, Ordering::Relaxed);
}

// The UI takes this lock once per stream, never per gameplay tick. The
// service thread owns only channels and never needs the lock to finish.
pub(crate) struct Reader<T>(Mutex<Option<Refresh<T>>>);

pub(crate) struct Session<'a, T>(MutexGuard<'a, Option<Refresh<T>>>);

impl<T: Send + 'static> Reader<T> {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(None))
    }

    pub(crate) fn session(
        &self,
        read: impl Fn() -> T + Send + 'static,
    ) -> Result<Session<'_, T>, &'static str> {
        let mut slot = self
            .0
            .try_lock()
            .map_err(|_| "Network refresh already in use")?;
        if let Some(worker) = slot.as_mut() {
            if !matches!(worker.pending, Pending::Idle) {
                worker.pending = Pending::Discard;
            }
        } else {
            *slot = Some(Refresh::start(read).map_err(|_| "Cannot start network refresh thread")?);
        }
        Ok(Session(slot))
    }

    /// Borrow the existing reader for a browser wake probe without
    /// holding its session lock across UI frames or a cancelled reconnect.
    pub(crate) fn wake_probe(
        &self,
        due: bool,
        read: impl Fn() -> T + Send + 'static,
    ) -> Result<Option<T>, &'static str> {
        let mut slot = self.0.try_lock().map_err(|_| "Network reader busy")?;
        if slot.is_none() {
            *slot = Some(Refresh::start(read).map_err(|_| "Cannot start network reader")?);
        }
        Ok(slot.as_mut().unwrap().poll(due))
    }

    pub(crate) fn browser_ready(&self) -> bool {
        self.0
            .try_lock()
            .is_ok_and(|mut slot| slot.as_mut().is_none_or(Refresh::browser_ready))
    }

    pub(crate) fn finish(&self, deadline: Instant) -> bool {
        self.0
            .try_lock()
            .is_ok_and(|mut slot| slot.as_mut().is_none_or(|worker| worker.finish(deadline)))
    }
}

impl<T: Send + 'static> Session<'_, T> {
    pub(crate) fn poll(&mut self, due: bool) -> Option<T> {
        self.0.as_mut()?.poll(due)
    }
}

struct Refresh<T> {
    requests: Option<SyncSender<()>>,
    replies: Receiver<T>,
    worker: Option<JoinHandle<()>>,
    pending: Pending,
}

enum Pending {
    Idle,
    Reading(u32),
    Discard,
}

impl<T: Send + 'static> Refresh<T> {
    fn start(read: impl Fn() -> T + Send + 'static) -> std::io::Result<Self> {
        let (requests, rx) = mpsc::sync_channel(1);
        let (tx, replies) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                while rx.recv().is_ok() {
                    if tx.try_send(read()).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            requests: Some(requests),
            replies,
            worker: Some(worker),
            pending: Pending::Idle,
        })
    }

    // The browser needs a current snapshot for actions such as pairing.
    // Never reuse a gameplay reply or enter the service behind a stuck read.
    fn browser_ready(&mut self) -> bool {
        if !matches!(self.pending, Pending::Idle) {
            if matches!(self.replies.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                return false;
            }
            self.pending = Pending::Idle;
        }
        true
    }

    fn poll(&mut self, due: bool) -> Option<T> {
        if !matches!(self.pending, Pending::Idle) {
            let result = self.replies.try_recv().ok()?;
            let pending = std::mem::replace(&mut self.pending, Pending::Idle);
            if matches!(pending, Pending::Reading(epoch) if epoch == EPOCH.load(Ordering::Relaxed))
            {
                return Some(result);
            }
            // Refresh immediately after a pre-suspend or previous stream reply.
        } else if !due {
            return None;
        }
        self.requests.as_ref()?.try_send(()).ok()?;
        self.pending = Pending::Reading(EPOCH.load(Ordering::Relaxed));
        None
    }

    // Only application exit waits. Keep ownership on timeout: a live thread
    // must never resume into an NRO that the loader has already unloaded.
    fn finish(&mut self, deadline: Instant) -> bool {
        self.requests.take();
        while self.worker.as_ref().is_some_and(|t| !t.is_finished()) {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            thread::sleep(remaining.min(Duration::from_millis(2)));
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_probe_reuses_the_reader_and_never_blocks_the_browser() {
        let reader = Reader::<u32>::new();
        let (release, blocked) = mpsc::channel();
        let timeout = Duration::from_secs(3);
        assert_eq!(
            reader
                .wake_probe(true, move || { blocked.recv_timeout(timeout).unwrap_or(7) })
                .unwrap(),
            None
        );
        for _ in 0..100 {
            assert_eq!(reader.wake_probe(false, || unreachable!()).unwrap(), None);
        }
        release.send(7).unwrap();
        drop(release);
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(sample) = reader.wake_probe(false, || unreachable!()).unwrap() {
                assert_eq!(sample, 7);
                break;
            }
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        assert!(reader.finish(deadline));
    }

    #[test]
    fn busy_ticks_never_queue_and_suspended_reads_cannot_change_the_link() {
        let (started, running) = mpsc::channel();
        let (finish, reply) = mpsc::channel();
        let timeout = Duration::from_secs(3);
        let main = thread::current().id();
        let mut worker = Refresh::start(move || {
            assert_ne!(main, thread::current().id());
            started.send(()).unwrap();
            reply.recv_timeout(timeout).unwrap()
        })
        .unwrap();
        assert_eq!(worker.poll(false), None);
        assert_eq!(worker.poll(true), None);
        running.recv_timeout(timeout).unwrap();
        for _ in 0..20 {
            assert_eq!(worker.poll(true), None);
        }
        // Let the old read complete while suspended. The first poll to
        // see it must schedule a fresh read without applying the old one.
        interrupt();
        finish.send(Some(1)).unwrap();
        let deadline = Instant::now() + timeout;
        while running.try_recv().is_err() {
            assert!(Instant::now() < deadline);
            assert_eq!(worker.poll(false), None);
            thread::yield_now();
        }
        finish.send(None).unwrap();
        loop {
            assert!(Instant::now() < deadline);
            if let Some(result) = worker.poll(false) {
                assert_eq!(result, None); // current network unavailable
                break;
            }
            thread::yield_now();
        }
        assert_eq!(worker.poll(false), None);
        assert!(running.try_recv().is_err());
        assert!(worker.finish(Instant::now() + timeout));
    }

    #[test]
    fn disconnect_and_reconnect_do_not_wait_for_an_old_read() {
        let (started, running) = mpsc::channel();
        let (finish, reply) = mpsc::channel();
        let timeout = Duration::from_secs(3);
        let reader = Reader::new();
        let mut worker = reader
            .session(move || {
                started.send(()).unwrap();
                reply.recv_timeout(timeout).unwrap()
            })
            .unwrap();
        worker.poll(true);
        running.recv_timeout(timeout).unwrap();
        drop(worker);
        assert!(!reader.browser_ready());
        for _ in 0..20 {
            let mut worker = reader.session(|| panic!("duplicate reader")).unwrap();
            assert_eq!(worker.poll(true), None);
        }
        let mut worker = reader.session(|| panic!("duplicate reader")).unwrap();
        assert!(running.try_recv().is_err());
        finish.send(1).unwrap();
        let deadline = Instant::now() + timeout;
        while running.try_recv().is_err() {
            assert!(Instant::now() < deadline);
            assert_eq!(worker.poll(false), None);
            thread::yield_now();
        }
        finish.send(3).unwrap();
        loop {
            assert!(Instant::now() < deadline);
            if let Some(result) = worker.poll(false) {
                assert_eq!(result, 3);
                break;
            }
            thread::yield_now();
        }
        drop(worker);
        assert!(reader.finish(Instant::now() + timeout));
    }

    #[test]
    fn app_exit_keeps_the_busy_worker_owned_until_it_can_join() {
        let (started, running) = mpsc::channel();
        let (finish, reply) = mpsc::channel();
        let timeout = Duration::from_secs(3);
        let mut worker = Refresh::start(move || {
            started.send(()).unwrap();
            reply.recv_timeout(timeout).unwrap()
        })
        .unwrap();
        worker.poll(true);
        running.recv_timeout(timeout).unwrap();
        assert!(!worker.finish(Instant::now() + Duration::from_millis(10)));
        assert!(worker.worker.is_some());
        finish.send(1).unwrap();
        assert!(worker.finish(Instant::now() + timeout));
        assert!(worker.worker.is_none());
        assert!(worker.browser_ready());
        assert_eq!(worker.poll(true), None);
    }
}
