//! Own the Switch socket service lifetime across callers and background DNS.
use std::{
    io,
    sync::{Condvar, Mutex},
    thread::JoinHandle,
};

use crate::Error;

const MAX_WORKERS: usize = 4;

pub(super) struct Network {
    state: Mutex<State>,
    idle: Condvar,
}

struct State {
    closing: bool,
    requests: usize,
    workers: Vec<JoinHandle<()>>,
}

impl Network {
    pub(super) const fn new() -> Self {
        Self {
            state: Mutex::new(State {
                closing: false,
                requests: 0,
                workers: Vec::new(),
            }),
            idle: Condvar::new(),
        }
    }

    pub(super) fn begin(&self) -> Result<RequestGuard<'_>, Error> {
        let mut state = self.state.lock().unwrap();
        if state.closing {
            return Err(Error::Cancelled);
        }
        state.requests += 1;
        Ok(RequestGuard(self))
    }

    pub(super) fn shutdown(&self) {
        let mut state = self.state.lock().unwrap();
        state.closing = true;
        let mut state = self.idle.wait_while(state, |s| s.requests != 0).unwrap();
        // All receivers have dropped. Workers never lock this mutex, so keep
        // it through join to serialize concurrent shutdown callers as well.
        state.join_all();
    }
}

impl State {
    fn join_all(&mut self) {
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

pub(super) struct RequestGuard<'a>(&'a Network);

impl RequestGuard<'_> {
    pub(super) fn spawn(
        &self,
        start: impl FnOnce() -> io::Result<JoinHandle<()>>,
    ) -> Result<(), Error> {
        let mut state = self.0.state.lock().unwrap();
        if state.closing {
            return Err(Error::Cancelled);
        }
        let mut i = 0;
        while i < state.workers.len() {
            if state.workers[i].is_finished() {
                let _ = state.workers.swap_remove(i).join();
            } else {
                i += 1;
            }
        }
        if state.workers.len() >= MAX_WORKERS {
            return Err(Error::Connection);
        }
        // Spawn and register under the same lock. A failed spawn consumes
        // no slot. An abandoned lookup remains joinable after a timeout.
        let worker = start().map_err(|_| Error::Connection)?;
        state.workers.push(worker);
        Ok(())
    }
}

impl Drop for RequestGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap();
        state.requests -= 1;
        if state.requests == 0 && state.closing {
            self.0.idle.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::switch::{dial, run_worker};
    use std::{
        io::Read,
        net::{TcpListener, TcpStream},
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Arc,
        },
        thread,
        time::{Duration, Instant},
    };

    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(3)
    }

    #[test]
    fn failed_spawn_leaves_no_worker_or_shutdown_obligation() {
        let network = Network::new();
        let request = network.begin().unwrap();
        for _ in 0..=MAX_WORKERS {
            assert_eq!(
                request.spawn(|| Err(io::Error::other("spawn failed"))),
                Err(Error::Connection)
            );
        }
        assert!(network.state.lock().unwrap().workers.is_empty());
        request
            .spawn(|| thread::Builder::new().spawn(|| {}))
            .unwrap();
        drop(request);
        network.shutdown();
        assert!(network.state.lock().unwrap().workers.is_empty());
    }

    #[test]
    fn timed_out_workers_remain_bounded_and_release_slots_on_exit() {
        let network = Network::new();
        let request = network.begin().unwrap();
        let mut gates = Vec::new();
        for _ in 0..MAX_WORKERS {
            let (release, blocked) = mpsc::channel::<()>();
            gates.push(release);
            let until = Instant::now() + Duration::from_millis(20);
            let result = run_worker(&request, until, None, move || {
                let _ = blocked.recv_timeout(Duration::from_secs(5));
                Err(Error::Connection)
            });
            assert_eq!(result.unwrap_err(), Error::Timeout);
        }
        for _ in 0..20 {
            let retry = run_worker(&request, deadline(), None, || Err(Error::Http));
            assert_eq!(retry.unwrap_err(), Error::Connection);
        }
        drop(gates);
        network.state.lock().unwrap().join_all();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let retry = run_worker(&request, deadline(), None, move || {
            dial([address], deadline())
        });
        assert_eq!(retry.unwrap().peer_addr().unwrap(), address);
        drop(request);
        network.shutdown();
    }

    fn start_shutdown(network: Arc<Network>) -> (thread::JoinHandle<()>, mpsc::Receiver<()>) {
        let (started, ready) = mpsc::channel();
        let (done, finished) = mpsc::channel();
        let handle = thread::spawn(move || {
            started.send(()).unwrap();
            network.shutdown();
            done.send(()).unwrap();
        });
        ready.recv_timeout(Duration::from_secs(3)).unwrap();
        assert_eq!(
            finished.recv_timeout(Duration::from_millis(60)),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        (handle, finished)
    }

    #[test]
    fn shutdown_joins_cancelled_resolver_and_drops_late_socket() {
        let network = Arc::new(Network::new());
        let request = network.begin().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (release, blocked) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_flag = cancelled.clone();
        let result = run_worker(
            &request,
            deadline(),
            Some(&|| cancelled.load(Ordering::Acquire)),
            move || {
                // Simulate a cancellation just as the OS resolver blocks.
                worker_flag.store(true, Ordering::Release);
                blocked.recv_timeout(Duration::from_secs(3)).unwrap();
                dial([address], deadline())
            },
        );
        assert_eq!(result.unwrap_err(), Error::Cancelled);
        drop(request);

        let (shutdown, done) = start_shutdown(network.clone());
        release.send(()).unwrap();
        done.recv_timeout(Duration::from_secs(3)).unwrap();
        shutdown.join().unwrap();
        listener.set_nonblocking(true).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_nonblocking(false).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        assert!(network.state.lock().unwrap().workers.is_empty());
        assert!(matches!(network.begin(), Err(Error::Cancelled)));
        network.shutdown();
    }

    #[test]
    fn shutdown_also_waits_for_a_socket_already_handed_to_a_request() {
        let network = Arc::new(Network::new());
        let request = network.begin().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let socket = run_worker(&request, deadline(), None, move || {
            TcpStream::connect(address).map_err(|_| Error::Connection)
        })
        .unwrap();
        let (shutdown, done) = start_shutdown(network.clone());
        assert!(matches!(network.begin(), Err(Error::Cancelled)));
        drop(socket);
        drop(request);
        done.recv_timeout(Duration::from_secs(3)).unwrap();
        shutdown.join().unwrap();
    }
}
