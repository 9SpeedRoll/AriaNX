use super::*;
use std::{thread, time::Duration};

pub(super) enum Job {
    Segment(u8),
    Clipboard(u64, crate::pair::Cancellation),
    Export {
        extreme_run: Option<u8>,
    },
    Comparison {
        drain: bool,
        starts: Option<ComparisonStatus>,
    },
    History(i8, std::sync::mpsc::Receiver<artemis_overlay::ResultPage>),
}

pub(super) fn spawn(
    work: impl FnOnce() -> Result<String> + Send + 'static,
) -> std::io::Result<JoinHandle<Result<String>>> {
    thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(work)
}

impl<T: Transport + Clone + Send + 'static> StreamMenu<T> {
    pub(super) fn clipboard(&mut self, action: Action, request: u64) {
        if self.worker.is_none() && self.comparison.is_none() {
            let host = self.host.clone();
            let token = crate::pair::Cancellation::default();
            let cancel = token.clone();
            let text = self.model.clipboard().to_owned();
            if let Ok(handle) = spawn(move || match action {
                Action::Fetch => host.clipboard_cancellable(&cancel),
                Action::Paste | Action::Upload => host
                    .set_clipboard_cancellable(&text, &cancel)
                    .map(|_| String::new()),
                _ => Err("Unsupported clipboard operation".into()),
            }) {
                self.worker = Some((Job::Clipboard(request, token), handle));
                self.view.notice("Transferring clipboard...");
                return;
            }
        }
        self.model.finish_clipboard(request, Err(()));
        self.view.notice("Clipboard worker busy or unavailable");
    }

    pub(super) fn export(&mut self) {
        if self.worker.is_some() {
            self.view.notice("Another operation is in progress");
            return;
        }
        if self.start_export(None, false) {
            self.view.notice("Saving benchmark...");
        } else {
            self.view.notice("Could not start benchmark export");
        }
    }

    pub(super) fn start_export(&mut self, extreme_run: Option<u8>, segment: bool) -> bool {
        let Some(home) = self.home.clone() else {
            return false;
        };
        if self.worker.is_some() {
            return false;
        }
        let Some(samples) = self.model.benchmark.frozen() else {
            return false;
        };
        let Some((trace, mut report)) = self.capture.frozen.clone() else {
            return false;
        };
        match spawn(move || {
            report.summary = trace.summarize(&samples);
            trace.save(&report, &home)?;
            Ok(String::new())
        }) {
            Ok(handle) => {
                let job = match (extreme_run, segment) {
                    (Some(run), true) => Job::Segment(run),
                    _ => Job::Export { extreme_run },
                };
                self.worker = Some((job, handle));
                true
            }
            Err(_) => false,
        }
    }

    pub(super) fn benchmark_report(
        &self,
        summary: bench::Summary,
        runtime: RuntimeMetadata,
    ) -> bench::Report {
        let p = &self.live().profile;
        let (width, height) = p.dimensions(self.screen.0, self.screen.1);
        let profile = bench::Profile {
            width,
            height,
            fps: p.fps,
            bitrate_kbps: p.bitrate_kbps,
            decoder_threads: p.decoder_threads,
            codec: match p.video_codec {
                artemis_settings::VideoCodec::H264 => "H.264",
                artemis_settings::VideoCodec::H265 => "HEVC",
                artemis_settings::VideoCodec::Av1 => "AV1",
            }
            .into(),
        };
        let mut report = bench::Report::new(profile, runtime, summary);
        report.decoded_video = self.decoded_video;
        report.host = self.host.info().hostname.clone();
        report.app = self.app.clone();
        report
    }

    pub(super) fn poll_worker(&mut self) -> Vec<Effect> {
        if !self
            .worker
            .as_ref()
            .is_some_and(|(_, handle)| handle.is_finished())
        {
            return vec![];
        }
        let (job, handle) = self.worker.take().unwrap();
        let result = handle.join().ok().and_then(|r| r.ok()).ok_or(());
        match job {
            Job::Clipboard(id, _) => {
                if self.model.page() == Page::Clipboard {
                    self.view.notice(if result.is_ok() {
                        "Clipboard updated"
                    } else {
                        "Clipboard transfer failed"
                    });
                }
                self.model.finish_clipboard(id, result)
            }
            Job::History(direction, rx) => {
                if self.model.page() == Page::Performance
                    && (direction == 0 || self.model.results.is_some())
                    && !self
                        .model
                        .active_result()
                        .is_some_and(|p| p.kind == artemis_overlay::ResultKind::Detail)
                {
                    match rx.try_recv() {
                        Ok(page) => self.model.results = Some(page.into()),
                        Err(_) => self.view.notice(if result.is_err() {
                            "Could not read benchmark files"
                        } else if direction == 0 {
                            "No saved runs of this type yet"
                        } else if direction < 0 {
                            "No older runs"
                        } else {
                            "Already at newest run"
                        }),
                    }
                }
                vec![]
            }
            Job::Comparison { drain, starts } => {
                self.model.comparison_status = if result.is_err() {
                    ComparisonStatus::Failed
                } else if let Some(status) = starts {
                    status
                } else if drain {
                    ComparisonStatus::DrainSaved
                } else {
                    ComparisonStatus::Saved
                };
                vec![]
            }
            Job::Segment(run) => {
                if result.is_err()
                    && matches!(self.model.comparison_status, ComparisonStatus::ExtremeRunning { run: current, .. } if current == run)
                {
                    self.capture.active = None;
                    self.model.benchmark.reset();
                    self.model.comparison_status = ComparisonStatus::ExtremeFailed { run };
                }
                vec![]
            }
            Job::Export {
                extreme_run: Some(run),
            } => {
                self.model.comparison_status = if result.is_ok() {
                    ComparisonStatus::ExtremeSaved { run }
                } else {
                    ComparisonStatus::ExtremeFailed { run }
                };
                vec![]
            }
            Job::Export { extreme_run: None } => {
                self.model.report(Effect::SaveBenchmark, result.is_ok());
                self.view.notice(if result.is_ok() {
                    "Benchmark saved"
                } else {
                    "Benchmark export failed"
                });
                vec![]
            }
        }
    }

    pub fn cancel_transfer(&self) {
        if let Some((Job::Clipboard(_, cancel), _)) = &self.worker {
            cancel.cancel();
        }
    }
    /// After Connection::stop. Pump applet services until the workers have
    /// exited. Ignore late clipboard results and never send paste during teardown.
    /// Call once. Drop also joins outstanding transfers on early error paths.
    pub fn shutdown(mut self, mut pump: impl FnMut()) -> Result<()> {
        self.stop_rumble(u64::MAX);
        self.cancel_transfer();
        if let Some((_, handle)) = self.worker.take() {
            let _ = wait(handle, &mut pump);
        }
        Ok(())
    }
}

fn wait(handle: JoinHandle<Result<String>>, pump: &mut impl FnMut()) -> Result<String> {
    while !handle.is_finished() {
        pump();
        thread::sleep(Duration::from_millis(4));
    }
    handle.join().map_err(|_| "Stream menu worker panicked")?
}

impl<T: Transport + Clone + Send + 'static> Drop for StreamMenu<T> {
    fn drop(&mut self) {
        self.stop_rumble(u64::MAX);
        self.cancel_transfer();
        if let Some((_, handle)) = self.worker.take() {
            let _ = handle.join();
        }
    }
}
