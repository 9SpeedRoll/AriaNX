//! A single cancellable artwork request runs at a time. Only this controller
//! touches the page. The worker owns the SD cache and never receives row indices.
use crate::{
    control::{Connected, Result, Transport},
    desktop::Desktop,
    pair::Cancellation,
};
use artemis_display::{
    box_art::{Cache, Error, Outcome},
    Art, Layout, Page,
};
use artemis_host::App;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        mpsc::{sync_channel, Receiver, SyncSender, TryRecvError},
        Arc,
    },
    thread::{Builder, JoinHandle},
    time::{Duration, Instant},
};

type Fetch = Arc<dyn Fn(i32, &Cancellation) -> Result<Vec<u8>> + Send + Sync>;
const HISTORY: usize = 16;
const RETRY: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(4)];

fn same(a: &App, b: &App) -> bool {
    a.id == b.id && a.uuid == b.uuid && (!a.uuid.is_empty() || a.name == b.name)
}

struct Slot {
    key: String,
    app: App,
    visible: bool,
    art: Option<Art>,
    failures: usize,
    retry: Option<Instant>,
}

struct Request {
    key: String,
    app: App,
    cancel: Cancellation,
    fetch: Option<Fetch>,
}

struct Worker {
    send: SyncSender<Request>,
    results: Receiver<Outcome>,
    task: JoinHandle<()>,
}

impl Worker {
    fn start(home: PathBuf) -> Option<Self> {
        let (send, jobs) = sync_channel::<Request>(1);
        let (reply, results) = sync_channel(1);
        let task = Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                let mut cache = Cache::new(home);
                while let Ok(job) = jobs.recv() {
                    let mut result = if let Some(fetch) = job.fetch {
                        cache.load(&job.key, &job.app, |id| -> Result<Vec<u8>> {
                            job.cancel.check()?;
                            let bytes = fetch(id, &job.cancel)?;
                            job.cancel.check()?;
                            Ok(bytes)
                        })
                    } else {
                        Outcome {
                            art: cache.cached(&job.key, &job.app),
                            error: None,
                        }
                    };
                    if let Some(art) = &mut result.art {
                        if !job.cancel.cancelled() {
                            art.prepare_tiles();
                        }
                    }
                    if reply.send(result).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self {
            send,
            results,
            task,
        })
    }
}

pub struct ArtWorker {
    home: PathBuf,
    worker: Option<Worker>,
    key: String,
    fetch: Option<Fetch>,
    slots: VecDeque<Slot>,
    // This remains occupied until poll consumes the reply, even on cancellation.
    active: Option<(String, App, Cancellation)>,
}

impl ArtWorker {
    pub fn new(home: impl AsRef<Path>) -> Self {
        Self {
            home: home.as_ref().to_owned(),
            worker: None,
            key: String::new(),
            fetch: None,
            slots: VecDeque::new(),
            active: None,
        }
    }

    /// Use the saved Host::credential_id() and Browser::grid_apps from the same
    /// model as the page. Pause or clear before replacing a connection.
    pub fn populate(
        &mut self,
        page: &mut Page,
        host_key: &str,
        host: &Connected<Desktop>,
        apps: Vec<Option<&App>>,
    ) {
        self.populate_with(page, host_key, host, apps)
    }

    fn populate_with<T: Transport + Clone + Send + Sync + 'static>(
        &mut self,
        page: &mut Page,
        key: &str,
        host: &Connected<T>,
        apps: Vec<Option<&App>>,
    ) {
        if page.layout != Layout::Grid {
            self.clear();
            return;
        }
        let aligned = page.rows.len() == apps.len();
        for (i, row) in page.rows.iter_mut().enumerate() {
            row.hide_star = !aligned || apps[i].is_none();
            row.art = None;
        }
        if !aligned
            || !host.info().paired
            || key.len() != 64
            || !key.bytes().all(|b| matches!(b,b'0'..=b'9'|b'a'..=b'f'))
        {
            self.clear();
            return;
        }
        if self.key != key {
            self.clear();
            self.key = key.to_owned();
        }
        if self.fetch.is_none() {
            let host = host.clone();
            self.fetch = Some(Arc::new(move |id, cancel| {
                host.box_art_cancellable(id, cancel)
            }));
        }
        let visible = page
            .visible_rows()
            .rev()
            .filter_map(|i| Some((i, key, apps[i]?)));
        self.populate_visible(page, visible);
    }

    /// Read only locally cached art. Identical app IDs on two machines must
    /// never share a decoded texture, even if they have the same app UUID.
    pub fn favorites(&mut self, page: &mut Page, hosts: &artemis_library::HostLibrary) {
        if self.fetch.is_some() || page.layout != Layout::Grid {
            self.clear();
        }
        if page.layout != Layout::Grid {
            return;
        }
        let range = page.visible_rows();
        let visible: Vec<_> = hosts
            .list()
            .iter()
            .flat_map(|host| host.favorites.iter().map(move |favorite| (host, favorite)))
            .enumerate()
            .skip(range.start)
            .take(range.len())
            .map(|(i, (h, f))| (i, h.credential_id(), f.selection()))
            .collect();
        self.populate_visible(
            page,
            visible.iter().rev().map(|(i, k, a)| (*i, k.as_str(), a)),
        );
    }

    fn populate_visible<'a>(
        &mut self,
        page: &mut Page,
        visible: impl Iterator<Item = (usize, &'a str, &'a App)>,
    ) {
        for slot in &mut self.slots {
            slot.visible = false
        }
        // Promote the current viewport to the front. Bound cloned metadata
        // even if a server returns exceptionally large labels or identifiers.
        for (i, key, app) in visible {
            if app.id <= 0 || app.name.len() > 4096 || app.uuid.len() > 256 {
                continue;
            }
            let mut slot = self
                .slots
                .iter()
                .position(|s| s.key == key && same(&s.app, app))
                .and_then(|p| self.slots.remove(p))
                .unwrap_or_else(|| Slot {
                    key: key.to_owned(),
                    app: app.clone(),
                    visible: true,
                    art: None,
                    failures: 0,
                    retry: None,
                });
            slot.visible = true;
            page.rows[i].art = slot.art.clone();
            self.slots.push_front(slot);
        }
        self.slots.truncate(HISTORY);
        if !self.slots.iter().any(|s| s.visible) {
            self.clear();
            return;
        }
        if let Some((key, app, cancel)) = &self.active {
            if !self
                .slots
                .iter()
                .any(|s| s.visible && &s.key == key && same(&s.app, app))
            {
                cancel.cancel();
            }
        }
        self.schedule();
    }

    fn schedule(&mut self) {
        if self.active.is_some() {
            return;
        }
        let now = Instant::now();
        let Some(slot) = self.slots.iter_mut().find(|s| {
            s.visible && s.art.is_none() && (s.failures == 0 || s.retry.is_some_and(|at| at <= now))
        }) else {
            return;
        };
        if self.worker.is_none() {
            self.worker = Worker::start(self.home.clone());
        }
        let cancel = Cancellation::default();
        let request = Request {
            key: slot.key.clone(),
            app: slot.app.clone(),
            cancel: cancel.clone(),
            fetch: self.fetch.clone(),
        };
        if self
            .worker
            .as_ref()
            .is_some_and(|w| w.send.try_send(request).is_ok())
        {
            self.active = Some((slot.key.clone(), slot.app.clone(), cancel));
        } else {
            // A failed spawn is optional artwork loss, never a UI failure.
            slot.failed(true);
        }
    }

    pub(crate) fn pending(&self) -> bool {
        self.active.is_some()
            || self
                .slots
                .iter()
                .any(|s| s.visible && s.art.is_none() && s.retry.is_some())
    }

    /// Poll every input tick, including when idle. True means rebuild the page.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if let (Some(worker), Some((key, app, cancel))) = (&self.worker, &self.active) {
            match worker.results.try_recv() {
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => {
                    self.active = None;
                    self.worker = None;
                    self.clear();
                    return false;
                }
                Ok(result) => {
                    if !cancel.cancelled() {
                        if let Some(slot) = self
                            .slots
                            .iter_mut()
                            .find(|s| s.visible && &s.key == key && same(&s.app, app))
                        {
                            if result.art.is_some() {
                                slot.art = result.art;
                                changed = true;
                            } else {
                                slot.failed(result.error == Some(Error::Fetch));
                            }
                        }
                    }
                    self.active = None;
                }
            }
        }
        self.schedule();
        changed
    }

    /// Keep only decoded covers already on screen. Invisible slots cannot
    /// schedule work, even when poll drains a cancelled request.
    pub fn pause(&mut self) {
        // Favorites span multiple hosts and have no connected grid to restore.
        if self.key.is_empty() {
            self.clear();
            return;
        }
        if let Some((_, _, cancel)) = &self.active {
            cancel.cancel();
        }
        if self.fetch.take().is_none() {
            return;
        }
        self.slots.retain(|s| s.visible && s.art.is_some());
        for slot in &mut self.slots {
            slot.visible = false;
        }
    }

    pub fn show_cached(&self, page: &mut Page, key: &str, apps: Vec<Option<&App>>) {
        if page.layout != Layout::Grid || page.rows.len() != apps.len() || self.key != key {
            return;
        }
        for i in page.visible_rows() {
            let row = &mut page.rows[i];
            row.hide_star = apps[i].is_none();
            row.art = apps[i].and_then(|app| {
                self.slots
                    .iter()
                    .find(|s| s.key == key && same(&s.app, app))?
                    .art
                    .clone()
            });
        }
    }

    /// Cancel without joining on the UI thread. Discard all previous page state.
    pub fn clear(&mut self) {
        if let Some((_, _, cancel)) = &self.active {
            cancel.cancel();
        }
        self.slots.clear();
        self.fetch = None;
        self.key.clear();
    }
}

impl Slot {
    fn failed(&mut self, temporary: bool) {
        self.retry = RETRY
            .get(self.failures)
            .filter(|_| temporary)
            .map(|delay| Instant::now() + *delay);
        self.failures += 1;
    }
}

impl Drop for ArtWorker {
    fn drop(&mut self) {
        self.clear();
        if let Some(worker) = self.worker.take() {
            drop(worker.send);
            drop(worker.results);
            let _ = worker.task.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::Endpoint;
    use artemis_display::Action;
    use artemis_library::Host;
    use std::{
        fs,
        sync::{
            atomic::{AtomicUsize, Ordering},
            Mutex,
        },
        thread,
    };

    const PNG: &[u8] = include_bytes!("../../../../resources/img/moonlight_96.png");

    struct Home(PathBuf);
    impl Home {
        fn new() -> Self {
            static SERIAL: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "art-worker-{}-{}",
                std::process::id(),
                SERIAL.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Home {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Clone)]
    struct Fake(Fetch);
    impl Transport for Fake {
        fn send(&self, _: &str, r: &artemis_host::Request) -> Result<Vec<u8>> {
            assert!(r.path.starts_with("/serverinfo?"));
            Ok(include_bytes!("../../host/tests/server.xml").to_vec())
        }
        fn send_cancellable(
            &self,
            url: &str,
            r: &artemis_host::Request,
            cancel: &Cancellation,
        ) -> Result<Vec<u8>> {
            if r.path.starts_with("/serverinfo?") {
                return self.send(url, r);
            }
            assert!(r.https && r.path.starts_with("/appasset?"));
            let id = r
                .path
                .split("&appid=")
                .nth(1)
                .unwrap()
                .split('&')
                .next()
                .unwrap()
                .parse()
                .unwrap();
            (self.0)(id, cancel)
        }
    }
    fn host(
        fetch: impl Fn(i32, &Cancellation) -> Result<Vec<u8>> + Send + Sync + 'static,
    ) -> Connected<Fake> {
        Endpoint::direct("fixture.invalid".parse().unwrap())
            .connect(Fake(Arc::new(fetch)))
            .unwrap()
    }
    fn key(address: &str) -> String {
        Host {
            address: address.into(),
            ..Host::default()
        }
        .credential_id()
    }
    fn app(id: i32) -> App {
        App {
            id,
            name: format!("game {id}"),
            uuid: format!("uuid-{id}"),
            server_order: 0,
        }
    }
    fn grid(count: usize) -> Page {
        let mut p = Page::rows("Applications", vec!["tile"; count]);
        p.layout = Layout::Grid;
        p
    }
    fn wait(mut ready: impl FnMut() -> bool) {
        let start = Instant::now();
        while !ready() {
            assert!(start.elapsed() < Duration::from_secs(5), "worker timed out");
            thread::sleep(Duration::from_millis(2))
        }
    }

    #[test]
    fn navigation_tiles_have_no_star_or_request() {
        let home = Home::new();
        let mut worker = ArtWorker::new(&home.0);
        let client = host(|_, _| panic!("unexpected request"));
        for count in 0..=2 {
            let mut p = grid(count);
            worker.populate_with(&mut p, &key("pc"), &client, vec![None; count]);
            assert!(worker.worker.is_none());
            assert!(!worker.poll());
            if count != 0 {
                assert!(p.rows.iter().all(|r| r.hide_star));
                assert_eq!(p.buttons(4), None);
                assert_eq!(p.hit_test(320, 128), Some(Action::Activate(0)));
            }
        }
        let a = app(4);
        let mut page = grid(1);
        worker.populate_with(&mut page, "pc", &client, vec![Some(&a)]);
        worker.populate_with(&mut page, &key("pc"), &client, vec![Some(&a), None]);
        assert!(worker.worker.is_none());
    }

    #[test]
    fn favorite_art_does_not_cross_hosts_or_keep_an_old_connection() {
        let home = Home::new();
        let mut hosts = artemis_library::HostLibrary::default();
        let game = app(7);
        for address in ["pc", "other"] {
            let record = Host {
                address: address.into(),
                ..Host::default()
            };
            hosts.upsert(record.clone()).unwrap();
            assert!(hosts.set_favorite(&record, &game, true));
        }
        let mut worker = ArtWorker::new(&home.0);
        let pc = host(|_, _| Ok(PNG.to_vec()));
        let mut connected = grid(1);
        worker.populate_with(&mut connected, &key("pc"), &pc, vec![Some(&game)]);
        wait(|| {
            worker.poll();
            worker.active.is_none()
        });
        let mut page = grid(2);
        worker.favorites(&mut page, &hosts);
        wait(|| {
            worker.poll();
            worker.active.is_none()
        });
        worker.favorites(&mut page, &hosts);
        assert!(worker.fetch.is_none());
        assert!(page.rows[0].art.is_some());
        assert!(page.rows[1].art.is_none());
        assert!(worker.active.is_none());
        worker.pause();
        assert!(worker.slots.is_empty());
    }

    #[test]
    fn only_visible_unique_apps_are_fetched_and_redraws_reuse_art() {
        let home = Home::new();
        let mut worker = ArtWorker::new(&home.0);
        let calls = Arc::new(Mutex::new(vec![]));
        let log = calls.clone();
        let main = thread::current().id();
        let client = host(move |id, _| {
            assert_ne!(main, thread::current().id());
            log.lock().unwrap().push(id);
            Ok(PNG.to_vec())
        });
        let games: Vec<_> = (1..=18).map(app).collect();
        let mut page = grid(games.len());
        page.selected = 16;
        let mut mapping: Vec<_> = games.iter().map(Some).collect();
        mapping[14] = None;
        mapping[15] = mapping[13];
        mapping[17] = None;
        let key = key("pc");
        worker.populate_with(&mut page, &key, &client, mapping.clone());
        let mut redraws = 0;
        wait(|| {
            if worker.poll() {
                redraws += 1;
                worker.populate_with(&mut page, &key, &client, mapping.clone());
            }
            worker.active.is_none()
        });
        assert_eq!(redraws, 3);
        assert_eq!(*calls.lock().unwrap(), [13, 14, 17]);
        for (i, r) in page.rows.iter().enumerate() {
            assert_eq!(r.art.is_some(), matches!(i, 12 | 13 | 15 | 16));
            assert_eq!(r.hide_star, mapping[i].is_none());
        }
        mapping.swap(12, 14);
        worker.populate_with(&mut page, &key, &client, mapping);
        assert!(page.rows[12].art.is_none() && page.rows[14].art.is_some());
        assert!(worker.active.is_none());
    }

    #[test]
    fn cancelled_result_cannot_land_on_replacement_host_or_app() {
        let home = Home::new();
        let mut worker = ArtWorker::new(&home.0);
        let (tx, rx) = sync_channel(1);
        let old = host(move |_, cancel| {
            tx.send(()).unwrap();
            wait(|| cancel.cancelled());
            Ok(PNG.to_vec())
        });
        let fresh = host(|_, _| Ok(PNG.to_vec()));
        let game = app(42);
        let mut p = grid(1);
        worker.populate_with(&mut p, &key("old"), &old, vec![Some(&game)]);
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        worker.populate_with(&mut p, &key("new"), &fresh, vec![Some(&game)]);
        assert!(p.rows[0].art.is_none());
        wait(|| worker.poll());
        worker.populate_with(&mut p, &key("new"), &fresh, vec![Some(&game)]);
        assert!(p.rows[0].art.is_some());
        let mut replacement = game.clone();
        replacement.uuid = "different".into();
        worker.populate_with(&mut p, &key("new"), &fresh, vec![Some(&replacement)]);
        assert!(p.rows[0].art.is_none());
        worker.clear();
        wait(|| {
            assert!(!worker.poll());
            worker.active.is_none()
        });
        assert!(worker.slots.is_empty());
    }

    #[test]
    fn failure_retries_are_limited_and_do_not_request_redraw() {
        let home = Home::new();
        let mut worker = ArtWorker::new(&home.0);
        let client = host(|_, _| Err("offline".into()));
        let mut p = grid(1);
        let game = app(2);
        for attempt in 1..=3 {
            worker.populate_with(&mut p, &key("pc"), &client, vec![Some(&game)]);
            wait(|| {
                assert!(!worker.poll());
                worker.active.is_none()
            });
            let slot = &mut worker.slots[0];
            assert_eq!(slot.failures, attempt);
            assert_eq!(slot.retry.is_some(), attempt < 3);
            if attempt < 3 {
                slot.retry = Some(Instant::now());
            }
        }
        worker.populate_with(&mut p, &key("pc"), &client, vec![Some(&game)]);
        assert!(worker.active.is_none());
        worker.clear();
        let invalid = host(|_, _| Ok(b"invalid".to_vec()));
        worker.populate_with(&mut p, &key("pc"), &invalid, vec![Some(&game)]);
        wait(|| {
            assert!(!worker.poll());
            worker.active.is_none()
        });
        assert!(worker.slots[0].retry.is_none());
    }

    #[test]
    fn drop_cancels_in_flight_work_and_joins() {
        let home = Home::new();
        let mut worker = ArtWorker::new(&home.0);
        let (tx, rx) = sync_channel(2);
        let client = host(move |_, cancel| {
            tx.send("started").unwrap();
            wait(|| cancel.cancelled());
            tx.send("stopped").unwrap();
            Err("cancelled".into())
        });
        worker.populate_with(&mut grid(1), &key("pc"), &client, vec![Some(&app(1))]);
        assert_eq!(rx.recv_timeout(Duration::from_secs(3)).unwrap(), "started");
        drop(worker);
        assert_eq!(rx.try_recv().unwrap(), "stopped");
    }
}
