//! Read saved results off the render thread.
use super::*;
use crate::benchmarks::{library, results};
use artemis_overlay::{ResultKind, ResultPage};

fn read(
    dir: &Path,
    kind: ResultKind,
    current: Option<u64>,
    direction: i8,
) -> std::io::Result<Option<ResultPage>> {
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let prefix = if kind == ResultKind::Comparison {
        "pacing_"
    } else {
        "benchmark_"
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(stamp) = name
            .to_str()
            .and_then(|s| s.strip_prefix(prefix))
            .and_then(|s| s.strip_suffix(".json"))
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        if current.is_none_or(|at| {
            if direction > 0 {
                stamp > at
            } else {
                stamp < at
            }
        }) {
            files.push((stamp, entry.path()));
        }
    }
    files.sort_unstable();
    if direction > 0 {
        files.reverse();
    }
    while let Some((stamp, path)) = files.pop() {
        // A damaged file must not hide the older runs behind it. The library
        // outside the stream lists it, so it can still be removed there.
        if let Ok(mut page) = results::open(&path, kind, stamp) {
            page.facts.name = library::Metadata::load(dir)
                .ok()
                .and_then(|m| m.name(&format!("{prefix}{stamp}")).map(Into::into));
            return Ok(Some(page));
        }
    }
    Ok(None)
}

impl<T: Transport + Clone + Send + 'static> StreamMenu<T> {
    pub(super) fn load_history(&mut self, direction: i8, kind: ResultKind) {
        let Some(home) = self.home.clone() else {
            return;
        };
        if self.worker.is_some() || self.comparison.is_some() {
            self.view.notice("Another operation is in progress");
            return;
        }
        let current = self.model.results.as_ref().map(|p| p.stamp);
        let run = if kind == ResultKind::Current {
            let Some(samples) = self.model.benchmark.frozen() else {
                return;
            };
            let Some((trace, report)) = self.capture.frozen.clone() else {
                return;
            };
            Some((samples, trace, report))
        } else {
            None
        };
        let (tx, rx) = std::sync::mpsc::channel();
        match jobs::spawn(move || {
            let page = if let Some((samples, trace, mut report)) = run {
                report.summary = trace.summarize(&samples);
                let frames = results::Frames {
                    shown: trace
                        .presented
                        .iter()
                        .map(|r| r[..5].try_into().unwrap())
                        .collect(),
                    network: trace
                        .network
                        .rows
                        .iter()
                        .map(|r| results::received(r[..8].try_into().unwrap()))
                        .collect(),
                    link: trace.link.clone(),
                    dropped: trace.presented_dropped,
                    menu_frames: trace.presented.iter().filter(|r| r[8] != 0).count() as u64,
                    shown_fps: Some(trace.shown_fps()),
                    elapsed_ms: Some(trace.elapsed_ms),
                    spacing: trace.spacing(),
                };
                let report = serde_json::from_str(&report.to_json())?;
                results::single(&report, &frames, 0, kind).map(|mut page| {
                    page.facts.route.clone_from(&trace.route);
                    page
                })
            } else {
                read(&home.join("benchmarks"), kind, current, direction)?
            };
            if let Some(page) = page {
                let _ = tx.send(page);
            }
            Ok(String::new())
        }) {
            Ok(handle) => {
                let job = Job::History {
                    direction,
                    page: self.model.page(),
                    wanted: true,
                    rx,
                };
                self.worker = Some((job, handle));
            }
            Err(_) => self.view.notice("Could not start history reader"),
        }
    }
}

#[test]
#[ignore = "set ARTEMIS_HISTORY_DIR to a directory of saved comparison files"]
fn saved_hardware_comparisons() {
    let dir = std::path::PathBuf::from(std::env::var_os("ARTEMIS_HISTORY_DIR").unwrap());
    let mut current = None;
    while let Some(page) = read(&dir, ResultKind::Comparison, current, -1).unwrap() {
        assert!(current.is_none_or(|stamp| page.stamp < stamp));
        assert_eq!(page.details.len(), 4);
        println!("{} | {} | {}", page.heading, page.notes[0], page.notes[1]);
        current = Some(page.stamp);
    }
    assert!(current.is_some());
}

#[test]
#[ignore = "set ARTEMIS_HISTORY_DIR to a directory of saved single runs"]
fn saved_single_runs() {
    let dir = std::path::PathBuf::from(std::env::var_os("ARTEMIS_HISTORY_DIR").unwrap());
    let page = read(&dir, ResultKind::Benchmark, None, -1)
        .unwrap()
        .unwrap();
    println!("{} | {} | {}", page.heading, page.notes[0], page.notes[3]);
    assert_eq!(page.columns[3][0], "Pipeline");
}
