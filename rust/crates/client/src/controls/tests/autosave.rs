use super::*;
use artemis_overlay::SaveStatus;
use std::path::PathBuf;

struct Folder(PathBuf);
impl Folder {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("artemis-save-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    /// Reports by name, with the paired CSV checked.
    fn reports(&self) -> Vec<PathBuf> {
        let Ok(dir) = std::fs::read_dir(self.0.join("benchmarks")) else {
            return vec![];
        };
        let mut files: Vec<_> = dir.map(|e| e.unwrap().path()).collect();
        files.sort();
        let json: Vec<_> = files
            .iter()
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .cloned()
            .collect();
        assert_eq!(files.len(), json.len() * 2, "stray files: {files:?}");
        assert!(json.iter().all(|p| p.with_extension("csv").is_file()));
        json
    }
    fn samples(&self) -> Vec<u64> {
        self.reports()
            .iter()
            .map(|p| {
                let data: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap();
                data["stats"]["sample_count"].as_u64().unwrap()
            })
            .collect()
    }
    /// A file where the folder belongs makes every write fail.
    fn block(&self) {
        std::fs::write(self.0.join("benchmarks"), "").unwrap();
    }
    fn unblock(&self) {
        std::fs::remove_file(self.0.join("benchmarks")).unwrap();
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn rig(dir: &Folder) -> Rig {
    let mut s = Settings::default();
    s.global.show_performance_tab = true;
    let mut r = Rig::new(s);
    r.menu.configure("App", &dir.0, (1280, 720));
    r.open();
    r.benchmark();
    r
}

fn tick(r: &mut Rig) {
    let mut s = StreamSnapshot::default();
    s.pipeline.first_present = Some(Duration::ZERO);
    r.now += 250;
    r.menu.observe_dashboard(r.now, &s, &Default::default());
}

fn record(r: &mut Rig, samples: usize) {
    r.activate(Action::StartBenchmark);
    assert_eq!(r.menu.model.benchmark_save, SaveStatus::Idle);
    for _ in 0..samples {
        tick(r);
    }
    r.activate(Action::StopBenchmark);
}

fn row(r: &Rig) -> String {
    let rows = r.menu.model.rows();
    rows.into_iter()
        .find(|r| r.action == Action::SaveBenchmark)
        .unwrap()
        .detail
}

/// Wait for the write itself, without letting the menu collect the result.
fn written(r: &Rig) {
    for _ in 0..500 {
        if r.menu.saves.finished() {
            return;
        }
        thread::sleep(Duration::from_millis(2));
    }
    panic!("write did not finish");
}

#[test]
fn stopping_a_benchmark_saves_it_exactly_once() {
    let dir = Folder::new("once");
    let mut r = rig(&dir);
    record(&mut r, 3);
    assert_eq!(row(&r), "Saving...");
    // Save during the write must not start a second one.
    r.activate(Action::SaveBenchmark);
    r.wait_job();
    assert_eq!(row(&r), "Saved");
    assert_eq!(r.menu.page().unwrap().footer, "Benchmark saved");
    assert_eq!(dir.samples(), [3]);
    // An emptied file shows whether anything writes it again.
    let file = &dir.reports()[0];
    std::fs::write(file, "").unwrap();
    r.activate(Action::SaveBenchmark);
    assert_eq!(r.menu.page().unwrap().footer, "Benchmark saved");
    for _ in 0..5 {
        tick(&mut r);
    }
    r.wait_job();
    r.menu.shutdown(|| {}).unwrap();
    assert_eq!(dir.reports().len(), 1);
    assert_eq!(std::fs::metadata(file).unwrap().len(), 0);
}

#[test]
fn a_closed_menu_collects_the_save_on_the_metrics_tick() {
    let dir = Folder::new("closed");
    let mut r = rig(&dir);
    record(&mut r, 2);
    while r.menu.visible() {
        r.menu.model.back();
    }
    written(&r);
    // The input lane is lent out, so no menu frame runs.
    tick(&mut r);
    assert!(r.menu.saves.idle());
    assert!(r.menu.page().is_none());
    assert_eq!(dir.samples(), [2]);
    r.reopen(Page::Performance);
    r.activate(Action::Open(Page::Benchmark));
    assert_eq!(row(&r), "Saved");
}

#[test]
fn another_page_keeps_its_own_footer() {
    let dir = Folder::new("page");
    let mut r = rig(&dir);
    record(&mut r, 2);
    r.menu.model.back();
    r.menu.model.select_tab(Page::Options);
    r.wait_job();
    assert_eq!(dir.samples(), [2]);
    assert_ne!(r.menu.page().unwrap().footer, "Benchmark saved");
}

#[test]
fn view_and_history_work_beside_the_save() {
    let dir = Folder::new("view");
    let mut r = rig(&dir);
    record(&mut r, 2);
    r.activate(Action::ViewBenchmark);
    r.wait_job();
    assert!(r.menu.model.results.as_ref().unwrap().kind == artemis_overlay::ResultKind::Current);
    r.activate(Action::Results);
    r.activate(Action::BenchmarkHistory);
    r.wait_job();
    assert!(r.menu.model.results.as_ref().unwrap().kind == artemis_overlay::ResultKind::Benchmark);
    assert_eq!(dir.samples(), [2]);
}

#[test]
fn failure_keeps_the_result_for_a_manual_retry() {
    let dir = Folder::new("retry");
    let mut r = rig(&dir);
    dir.block();
    record(&mut r, 4);
    r.wait_job();
    assert_eq!(row(&r), "Save failed");
    assert_eq!(r.menu.page().unwrap().footer, "Benchmark export failed");
    // Nothing retries in a loop while the stream runs.
    dir.unblock();
    for _ in 0..5 {
        tick(&mut r);
    }
    assert!(dir.reports().is_empty());
    r.activate(Action::SaveBenchmark);
    r.wait_job();
    assert_eq!(row(&r), "Saved");
    assert_eq!(dir.samples(), [4]);
    r.menu.shutdown(|| {}).unwrap();
    assert_eq!(dir.samples(), [4]);
}

#[test]
fn back_to_back_runs_keep_separate_files() {
    let dir = Folder::new("runs");
    let mut r = rig(&dir);
    // All three stop within the same second, so their file names would match.
    for samples in [2, 3, 4] {
        record(&mut r, samples);
    }
    r.wait_job();
    assert_eq!(row(&r), "Saved");
    assert_eq!(dir.samples(), [2, 3, 4]);
}

#[test]
fn an_older_save_never_labels_the_new_run() {
    let dir = Folder::new("label");
    let mut r = rig(&dir);
    record(&mut r, 2);
    r.activate(Action::StartBenchmark);
    r.wait_job();
    assert_eq!(r.menu.model.benchmark_save, SaveStatus::Idle);
    assert_eq!(dir.samples(), [2]);
    // One sample is not a saveable result.
    tick(&mut r);
    r.activate(Action::StopBenchmark);
    r.wait_job();
    assert_eq!(r.menu.model.benchmark_save, SaveStatus::Idle);
    r.menu.shutdown(|| {}).unwrap();
    assert_eq!(dir.samples(), [2]);
}

#[test]
fn reset_discards_waiting_and_failed_results() {
    let dir = Folder::new("reset");
    let mut r = rig(&dir);
    // The first write is active and the second still waits behind it.
    record(&mut r, 2);
    record(&mut r, 3);
    r.activate(Action::ResetBenchmark);
    assert_eq!(r.menu.model.benchmark_save, SaveStatus::Idle);
    r.wait_job();
    assert_eq!(dir.samples(), [2]);

    // Reset during a write that fails must also cancel the attempt at teardown.
    std::fs::remove_dir_all(dir.0.join("benchmarks")).unwrap();
    dir.block();
    record(&mut r, 4);
    r.activate(Action::ResetBenchmark);
    r.wait_job();
    dir.unblock();
    r.menu.shutdown(|| {}).unwrap();
    assert!(dir.reports().is_empty());
}

#[test]
fn disconnect_finishes_waiting_saves() {
    let dir = Folder::new("quit");
    let mut r = rig(&dir);
    record(&mut r, 2);
    record(&mut r, 3);
    r.menu.shutdown(|| {}).unwrap();
    assert_eq!(dir.samples(), [2, 3]);
}

#[test]
fn an_early_error_path_still_finishes_the_save() {
    let dir = Folder::new("drop");
    let mut r = rig(&dir);
    record(&mut r, 2);
    drop(r);
    assert_eq!(dir.samples(), [2]);
}

#[test]
fn disconnect_retries_a_failed_save_even_after_a_new_run() {
    let dir = Folder::new("last");
    let mut r = rig(&dir);
    dir.block();
    record(&mut r, 2);
    r.wait_job();
    r.activate(Action::StartBenchmark);
    dir.unblock();
    // Disconnecting during a recording does not save the unfinished run.
    for _ in 0..3 {
        tick(&mut r);
    }
    r.menu.shutdown(|| {}).unwrap();
    assert_eq!(dir.samples(), [2]);
}

#[test]
fn a_folder_that_never_recovers_does_not_block_disconnect() {
    let dir = Folder::new("stuck");
    let mut r = rig(&dir);
    dir.block();
    for _ in 0..4 {
        record(&mut r, 2);
    }
    r.menu.shutdown(|| {}).unwrap();
    dir.unblock();
    assert!(dir.reports().is_empty());
}
