//! One outstanding NIFM read per play attempt. Only the main thread owns
//! the console and handles applet events, including nested presentation polls.
use std::{
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

static EPOCH: AtomicU32 = AtomicU32::new(0);

pub(crate) fn interrupt() {
    EPOCH.fetch_add(1, Ordering::Relaxed);
}

pub(crate) struct Refresh<T> {
    requests: Option<SyncSender<()>>,
    replies: Receiver<T>,
    worker: Option<JoinHandle<()>>,
    pending: Option<u32>,
}

impl<T: Send + 'static> Refresh<T> {
    pub(crate) fn start(read: impl Fn() -> T + Send + 'static) -> std::io::Result<Self> {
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
            pending: None,
        })
    }

    pub(crate) fn poll(&mut self, due: bool) -> Option<T> {
        if let Some(epoch) = self.pending {
            let result = self.replies.try_recv().ok()?;
            self.pending = None;
            if epoch == EPOCH.load(Ordering::Relaxed) {
                return Some(result);
            }
            // Discard a pre-suspend reply and refresh the current link now.
        } else if !due {
            return None;
        }
        self.requests.as_ref()?.try_send(()).ok()?;
        self.pending = Some(EPOCH.load(Ordering::Relaxed));
        None
    }

    pub(crate) fn shutdown_with_pump(mut self, mut pump: impl FnMut()) {
        self.requests.take();
        while self.worker.as_ref().is_some_and(|t| !t.is_finished()) {
            pump();
            thread::sleep(Duration::from_millis(2));
        }
    }
}

impl<T> Drop for Refresh<T> {
    fn drop(&mut self) {
        self.requests.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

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
        worker.shutdown_with_pump(|| {});
    }

    #[test]
    fn shutdown_joins_a_busy_read_and_reconnect_starts_empty() {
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
        let mut pumped = false;
        worker.shutdown_with_pump(|| {
            if !pumped {
                finish.send(1).unwrap();
                pumped = true;
            }
        });
        assert!(pumped && finish.send(2).is_err());
        let mut next = Refresh::start(|| 3).unwrap();
        assert_eq!(next.poll(false), None);
        assert_eq!(next.poll(true), None);
        let deadline = Instant::now() + timeout;
        loop {
            assert!(Instant::now() < deadline);
            if let Some(result) = next.poll(false) {
                assert_eq!(result, 3);
                break;
            }
            thread::yield_now();
        }
    }
}
