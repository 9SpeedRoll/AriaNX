//! Write each stopped benchmark once, whether or not the menu is still open.
//! This has its own worker, so View, history and the clipboard stay available.
use super::*;
use artemis_overlay::SaveStatus;
use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, UNIX_EPOCH},
};

/// A full trace takes several megabytes. Never let a stuck card collect them.
const HELD: usize = 2;

#[derive(Clone)]
struct Export {
    samples: Arc<bench::Accumulator>,
    trace: Arc<trace::Trace>,
    report: bench::Report,
}

impl Export {
    fn write(self, home: &Path) -> Result<String> {
        let mut report = self.report;
        report.summary = self.trace.summarize(&self.samples);
        self.trace.save(&report, home)?;
        Ok(String::new())
    }
}

#[derive(Default)]
pub(super) struct Saves {
    active: Option<(Export, JoinHandle<Result<String>>)>,
    queue: VecDeque<Export>,
    failed: VecDeque<Export>,
    // Reset arrived during the active write. Never try that result again.
    forget: bool,
    last_second: u64,
}

impl Saves {
    #[cfg(test)]
    pub fn idle(&self) -> bool {
        self.active.is_none() && self.queue.is_empty()
    }

    #[cfg(test)]
    pub fn finished(&self) -> bool {
        self.active.as_ref().is_none_or(|(_, h)| h.is_finished())
    }

    /// File names have one-second resolution. A second short run would
    /// otherwise replace the first.
    pub fn distinct(&mut self, report: &mut bench::Report) {
        let second = |r: &bench::Report| {
            r.captured_at
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
        };
        // A larger step back means that the clock was corrected.
        if let Some(behind) = self
            .last_second
            .checked_sub(second(report))
            .filter(|s| *s < 10)
        {
            report.captured_at += Duration::from_secs(behind + 1);
        }
        self.last_second = second(report);
    }

    /// Reset drops a waiting or failed result. A write in progress completes.
    pub fn discard(&mut self, trace: &Arc<trace::Trace>) {
        self.queue.retain(|e| !Arc::ptr_eq(&e.trace, trace));
        self.failed.retain(|e| !Arc::ptr_eq(&e.trace, trace));
        self.forget |= self
            .active
            .as_ref()
            .is_some_and(|(e, _)| Arc::ptr_eq(&e.trace, trace));
    }

    fn fail(&mut self, export: Export) {
        if self.failed.len() == HELD {
            self.failed.pop_front();
        }
        self.failed.push_back(export);
    }
}

impl<T: Transport + Clone + Send + 'static> StreamMenu<T> {
    /// Call once when a recording stops. The desktop still saves by hand.
    pub(super) fn autosave(&mut self) {
        if cfg!(any(test, target_os = "horizon"))
            && self.home.is_some()
            && self.model.benchmark.can_save()
        {
            self.enqueue_save();
        }
    }

    /// The Save row only writes a result that is not in the folder yet.
    pub(super) fn save_benchmark(&mut self) {
        match self.model.benchmark_save {
            status @ (SaveStatus::Saving | SaveStatus::Saved) => self.save_notice(status),
            _ => self.enqueue_save(),
        }
    }

    fn enqueue_save(&mut self) {
        let status = match (
            &self.home,
            self.model.benchmark.frozen(),
            self.capture.frozen.clone(),
        ) {
            (Some(_), Some(samples), Some((trace, report))) => {
                self.saves.discard(&trace);
                let export = Export {
                    samples,
                    trace,
                    report,
                };
                if self.saves.queue.len() < HELD {
                    self.saves.queue.push_back(export);
                    SaveStatus::Saving
                } else {
                    self.saves.fail(export);
                    SaveStatus::Failed
                }
            }
            _ => SaveStatus::Failed,
        };
        self.model.benchmark_save = status;
        self.save_notice(status);
        self.advance_saves();
    }

    /// The row keeps its status while the menu is closed. The footer only
    /// repeats it on the pages where benchmarks live.
    fn save_notice(&mut self, status: SaveStatus) {
        if self.model.page().dashboard() {
            self.view.notice(match status {
                SaveStatus::Saved => "Benchmark saved",
                SaveStatus::Failed => "Benchmark export failed",
                _ => "Saving benchmark...",
            });
        }
    }

    /// Never waits. Runs from the menu frame and the existing metrics tick.
    pub(super) fn advance_saves(&mut self) {
        if self
            .saves
            .active
            .as_ref()
            .is_some_and(|(_, handle)| handle.is_finished())
        {
            let (export, handle) = self.saves.active.take().unwrap();
            let ok = matches!(handle.join(), Ok(Ok(_)));
            self.settle_save(export, ok);
        }
        while self.saves.active.is_none() {
            let Some(export) = self.saves.queue.pop_front() else {
                return;
            };
            let (work, home) = (export.clone(), self.home.clone());
            match jobs::spawn(move || work.write(&home.ok_or("No benchmark folder")?)) {
                Ok(handle) => self.saves.active = Some((export, handle)),
                Err(_) => self.settle_save(export, false),
            }
        }
    }

    fn settle_save(&mut self, export: Export, ok: bool) {
        let status = if ok {
            SaveStatus::Saved
        } else {
            SaveStatus::Failed
        };
        // A newer run may own the row by now, or Reset may have cleared it.
        let current = self
            .capture
            .frozen
            .as_ref()
            .is_some_and(|(trace, _)| Arc::ptr_eq(trace, &export.trace));
        if current {
            self.model.benchmark_save = status;
        }
        self.save_notice(status);
        if !std::mem::take(&mut self.saves.forget) && !ok {
            self.saves.fail(export);
        }
    }

    /// Finish waiting writes at teardown and give each failure a last attempt.
    pub(super) fn finish_saves(&mut self, pump: &mut impl FnMut()) {
        for last in [false, true] {
            if last {
                self.saves.queue = std::mem::take(&mut self.saves.failed);
            }
            self.advance_saves();
            while let Some((export, handle)) = self.saves.active.take() {
                let ok = jobs::wait(handle, pump).is_ok();
                self.settle_save(export, ok);
                self.advance_saves();
            }
        }
        // Drop runs after shutdown and must not try again.
        self.saves.failed.clear();
    }
}
