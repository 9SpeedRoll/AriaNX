use super::*;
use artemis_diagnostics::{Request, Response, UploadDecision};
use artemis_host_ui::keys::{A, B, DOWN, R, X};
use artemis_ui::Field;
use std::{collections::VecDeque, fs, sync::atomic::AtomicUsize};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static IDX: AtomicUsize = AtomicUsize::new(0);
        let home = std::env::temp_dir().join(format!(
            "artemis-client-logs-{}-{}",
            std::process::id(),
            IDX.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&home).unwrap();
        Self(home)
    }

    fn open(&self) -> Library {
        let mut library = Library::open(&self.0).unwrap();
        library.settings.global.show_developer_options = true;
        library
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn hidden_developer_options_suspend_recording_without_forgetting_the_choice() {
    let f = Fixture::new();
    let mut library = f.open();
    library.settings.global.record_diag_logs = true;
    library.settings.global.show_developer_options = false;
    let mut logs = Logging::open(&library).unwrap();
    assert!(!logs.enabled());
    library.settings.global.show_developer_options = true;
    logs.sync(&library);
    assert!(logs.enabled());
    library.settings.global.show_developer_options = false;
    logs.sync(&library);
    assert!(!logs.enabled());
    assert!(library.settings.global.record_diag_logs);
    logs.shutdown(|| {});
}

#[test]
fn persist_only_after_successful_settings_save_and_flush_on_shutdown() {
    let f = Fixture::new();
    let mut library = f.open();
    let mut logs = Logging::open(&library).unwrap();
    assert!(!logs.enabled());
    logs.stream(Severity::Info, "not recorded");
    assert_eq!(
        logs.review("1").unwrap().text(LogFile::Stream).unwrap(),
        "(file not found)"
    );
    let settings = f.0.join("settings.json");
    fs::create_dir(&settings).unwrap();
    assert!(logs.set_recording(&mut library, true).is_err());
    assert!(!logs.enabled());
    assert!(!library.settings.global.record_diag_logs);
    fs::remove_dir(settings).unwrap();
    logs.set_recording(&mut library, true).unwrap();
    logs.stream(Severity::Info, "connected");
    logs.shutdown(|| {});
    let mut restored = f.open();
    let mut logs = Logging::open(&restored).unwrap();
    assert!(logs.enabled());
    restored.settings.global.record_diag_logs = false;
    restored.settings.save(restored.home()).unwrap();
    logs.sync(&restored);
    logs.stream(Severity::Info, "disabled");
    let review = logs.review("1").unwrap();
    let stream = review.text(LogFile::Stream).unwrap();
    assert!(stream.contains("[INFO] [Stream] connected"));
    assert!(!stream.contains("disabled"));
    assert!(!stream.contains("not recorded"));
}

#[test]
fn netbird_watchdog_only_records_opted_in_counters_to_vpn_log() {
    use artemis_remote::adapters::NetBirdPumpReport;

    let f = Fixture::new();
    let mut library = f.open();
    let mut logs = Logging::open(&library).unwrap();
    let healthy = NetBirdPumpReport {
        polls: 17,
        max_gap_ms: 100,
        sample: Some((true, 2)),
    };
    logs.netbird_report(healthy);
    logs.set_recording(&mut library, true).unwrap();
    logs.netbird_pump(&library);
    assert_eq!(
        logs.review("1").unwrap().text(LogFile::Vpn).unwrap(),
        "(file not found)"
    );
    logs.netbird_report(healthy);
    // The nonblocking producer may skip a record if the drain holds the
    // queue lock. Finish the first write before checking the second severity.
    let first = logs.review("1").unwrap();
    assert!(first
        .text(LogFile::Vpn)
        .unwrap()
        .contains("[INFO] [NetBird]"));
    logs.netbird_report(NetBirdPumpReport {
        max_gap_ms: 5000,
        sample: None,
        ..healthy
    });
    let review = logs.review("1").unwrap();
    let vpn = review.text(LogFile::Vpn).unwrap();
    assert!(vpn.contains(
        "[INFO] [NetBird] background pump alive: polls=17 max_gap=100ms ready=yes peers=2"
    ));
    assert!(vpn.contains("[WARN] [NetBird] background pump stalled: polls=17 max_gap=5000ms"));
    assert_eq!(review.text(LogFile::Stream).unwrap(), "(file not found)");
}

#[test]
fn selection_redaction_and_no_implicit_publisher() {
    let f = Fixture::new();
    let mut library = f.open();
    let mut logs = Logging::open(&library).unwrap();
    logs.set_recording(&mut library, true).unwrap();
    logs.stream(Severity::Info, "stream-only");
    let snapshot = logs.review("1").unwrap();
    assert_eq!(
        snapshot
            .upload(UploadDecision::ConfirmUpload, None)
            .unwrap_err()
            .kind(),
        io::ErrorKind::Unsupported
    );
    logs.record(
        Provider::NetBird,
        Severity::Warning,
        "vpn-only\nSetupKey = never-send-this",
    );
    let review = logs.review("1").unwrap();
    assert!(review
        .text(LogFile::Stream)
        .unwrap()
        .contains("stream-only"));
    assert!(!review.text(LogFile::Stream).unwrap().contains("vpn-only"));
    assert!(review.text(LogFile::Vpn).unwrap().contains("vpn-only"));
    assert!(!review.text(LogFile::Vpn).unwrap().contains("stream-only"));
    assert!(!review.body().contains("never-send-this"));
    let mut never = |_: Request| -> io::Result<Response> { panic!("cancelled") };
    assert!(review
        .upload(UploadDecision::Cancel, Some(&mut never))
        .unwrap()
        .is_none());

    let snapshot = logs.review("1").unwrap();
    fs::write(f.0.join("vpn.log"), "changed").unwrap();
    let mut fake = |request: Request| {
        assert!(request
            .headers
            .iter()
            .all(|(name, _)| !name.eq_ignore_ascii_case("Authorization")));
        assert_eq!(
            request.url,
            "https://api.github.com/repos/9SpeedRoll/AriaNX/issues"
        );
        assert!(request.json.contains("vpn-only"));
        assert!(!request.json.contains("never-send-this"));
        assert!(!request.json.contains("changed"));
        Ok(Response {
            status: 201,
            body: br#"{"number":7,"html_url":"https://github.com/9SpeedRoll/AriaNX/issues/7"}"#
                .to_vec(),
        })
    };
    let issue = snapshot
        .upload(UploadDecision::ConfirmUpload, Some(&mut fake))
        .unwrap()
        .unwrap();
    assert_eq!(issue.number, 7);
}

#[test]
fn graphical_jobs_finish_in_order_before_shutdown_returns() {
    let f = Fixture::new();
    let mut library = f.open();
    library.settings.global.record_diag_logs = true;
    let logs = Logging::open(&library).unwrap();
    logs.stream(Severity::Info, "queued record");
    let before = logs.review_job("1").unwrap();
    let cleared = logs.clear_confirmed_job().unwrap();
    let after = logs.review_job("1").unwrap();
    logs.shutdown(|| {});

    let review = before.try_recv().unwrap().unwrap();
    assert!(review.body().contains("queued record"));
    cleared.try_recv().unwrap().unwrap();
    assert_eq!(
        after
            .try_recv()
            .unwrap()
            .unwrap()
            .text(LogFile::Stream)
            .unwrap(),
        "(file not found)"
    );
    let mut never = |_: Request| -> io::Result<Response> { panic!("revoked preview") };
    assert!(review
        .upload(UploadDecision::ConfirmUpload, Some(&mut never))
        .is_err());
}

#[test]
fn dismissed_screens_do_not_block_worker_or_cancel_confirmed_clear() {
    let f = Fixture::new();
    let path = f.0.join("vpn.log");
    fs::write(&path, "synthetic").unwrap();
    let logs = Logging::open(&f.open()).unwrap();
    drop(logs.review_job("1").unwrap());
    drop(logs.clear_confirmed_job().unwrap());
    let reply = logs.review_job("1").unwrap();
    drop(logs);
    assert!(!path.exists());
    assert_eq!(
        reply
            .try_recv()
            .unwrap()
            .unwrap()
            .text(LogFile::Vpn)
            .unwrap(),
        "(file not found)"
    );
}

fn run(logs: &mut Logging, field: Field, keys: &[u64]) -> (bool, Vec<String>) {
    let mut pages = Vec::new();
    let mut keys = VecDeque::from(keys.to_owned());
    // Do not consume a simulated press until its prompt has been rendered.
    let ready = std::cell::Cell::new(false);
    let active = logs
        .action(
            field,
            "1",
            || {
                if !ready.get() {
                    return 0;
                }
                keys.pop_front().expect("unexpected poll")
            },
            |page| {
                ready.set(!page.contains("..."));
                pages.push(page.to_owned());
            },
        )
        .unwrap();
    (active, pages)
}

#[test]
fn local_review_pages_and_clear_require_separate_actions() {
    let f = Fixture::new();
    let mut logs = Logging::open(&f.open()).unwrap();
    let stream = f.0.join("stream_diag.log");
    fs::write(&stream, format!("{}more rows\n", "entry\n".repeat(19))).unwrap();
    fs::write(f.0.join("vpn.log"), "vpn \u{202e}marked\n\x1b[31m").unwrap();
    fs::write(f.0.join("vpn.log.1"), "backup-only").unwrap();
    let (active, pages) = run(&mut logs, Field::UploadLogs, &[DOWN, R, B]);
    assert!(active);
    assert!(pages[1].contains("Upload unavailable"));
    assert!(!pages[1].contains("more rows"));
    assert!(pages[2].contains("more rows"));
    assert!(pages[3].contains("vpn.log"));
    assert!(!pages[3].contains('\u{202e}'));
    assert!(!pages[3].contains("\x1b[31m"));
    assert!(!pages[3].contains("backup-only"));
    assert!(run(&mut logs, Field::ClearLogs, &[A, X | B]).0);
    assert!(!run(&mut logs, Field::ClearLogs, &[u64::MAX]).0);
    assert!(stream.is_file());
    let stale = logs.review("1").unwrap();
    assert!(run(&mut logs, Field::ClearLogs, &[X, B]).0);
    assert!(!stream.exists());
    assert!(!f.0.join("vpn.log.1").exists());
    let mut never = |_: Request| -> io::Result<Response> { panic!("stale preview") };
    assert!(stale
        .upload(UploadDecision::ConfirmUpload, Some(&mut never))
        .is_err());
}

#[test]
fn write_failure_recovery_and_wrong_library_refusal() {
    let f = Fixture::new();
    let other = Fixture::new();
    let mut library = f.open();
    let mut logs = Logging::open(&library).unwrap();
    logs.set_recording(&mut library, true).unwrap();
    fs::create_dir(f.0.join("stream_diag.log")).unwrap();
    logs.stream(Severity::Error, "stage failed");
    assert!(logs.review("1").is_err());
    assert!(logs.take_write_error());
    assert!(!logs.take_write_error());
    fs::remove_dir(f.0.join("stream_diag.log")).unwrap();
    logs.stream(Severity::Warning, "recovered");
    assert!(logs.review("1").unwrap().body().contains("recovered"));
    assert!(logs.set_recording(&mut other.open(), true).is_err());
    logs.sync(&other.open());
    assert!(!logs.enabled());
}

#[test]
fn packet_and_percentile_log_survives_both_redaction_passes() {
    let f = Fixture::new();
    let mut library = f.open();
    let mut logs = Logging::open(&library).unwrap();
    logs.set_recording(&mut library, true).unwrap();
    let mut probe = crate::stream_probe::Probe {
        frames: [1080, 19513, 1, 28, 17, 0],
        ..Default::default()
    };
    probe.timings.jitter.push(1430);
    probe.timings.decode.push(8100);
    probe.fence.push(16300);
    let rows = probe.lines(1000, [1950, 1740, 2009, 0, 293], Some(4010), Some(30));
    assert!(rows[3].contains("#19513 1080 pkts (no parity)"));
    let mut hud = crate::hud::Hud::default();
    hud.loss
        .observe(1000, [1950, 1740, 2009, 0, 293, 2100, 150]);
    let line = format!(
        "probe t=365.388s Tailscale-nx (name match)  Direct  | RTT 8 ms | {} | {}",
        hud.loss.log(),
        rows.join(" | ")
    );
    logs.stream(Severity::Info, &line);
    let preview = logs.review("1").unwrap();
    assert!(preview.body().contains(&line));
}

#[cfg(feature = "switch-media")]
#[test]
fn playback_metrics_survive_both_redaction_passes() {
    use artemis_playback::telemetry::{FrameStamp, Log, Metrics, Transport};
    let f = Fixture::new();
    let mut library = f.open();
    let mut logs = Logging::open(&library).unwrap();
    logs.set_recording(&mut library, true).unwrap();
    let mut sample = Log {
        elapsed: std::time::Duration::from_secs(1),
        metrics: Metrics {
            host_latency_ms: Some(2.5),
            last_received: Some(Transport {
                number: 34,
                submitted: std::time::Duration::from_millis(940),
                ..Default::default()
            }),
            last_decoded: Some(FrameStamp {
                number: None,
                elapsed: std::time::Duration::from_millis(920),
            }),
            last_selected: Some(FrameStamp {
                number: Some(32),
                elapsed: std::time::Duration::from_millis(830),
            }),
            last_presented: Some(FrameStamp {
                number: Some(32),
                elapsed: std::time::Duration::from_millis(850),
            }),
            max_present_gap: std::time::Duration::from_millis(410),
            ..Metrics::default()
        },
        cadence: Default::default(),
    };
    let mut waits = StreamWaits::default();
    let ms = std::time::Duration::from_millis;
    waits.hid(None);
    waits.hid(Some(ms(100)));
    waits.hid(Some(ms(126)));
    waits.hid(Some(ms(130)));
    waits.hid(None);
    waits.hid(Some(ms(900)));
    waits.observe(2100, 17, 0);
    waits.observe(75, 16715, 35);
    waits.draw(true, ms(3));
    waits.draw(false, ms(40));
    waits.conversion(ms(27));
    waits.network(ms(50));
    waits.network(ms(1));
    logs.telemetry_with_waits(&sample, Some(7200), waits.take(sample.elapsed));
    waits.hid(Some(ms(904)));
    sample.elapsed = ms(3000);
    logs.telemetry_with_waits(&sample, None, waits.take(sample.elapsed));
    assert_eq!(waits.take(sample.elapsed).hid_gap_us, None);
    let preview = logs.review("1").unwrap();
    assert!(preview.body().contains("hostLatency=2.50ms logSkipped=0"));
    assert!(preview.body().contains("freshGapMax=410000us freshAge=150000us rxFrame=34~940000us decFrame=?~920000us selFrame=32~830000us shownFrame=32~850000us"));
    assert!(preview.body().contains("freshAge=2150000us"));
    assert!(preview
        .body()
        .contains("gen=0 needIDR=false direct=1 fallback=1 convertMax=27000us drawMax=40000us"));
    assert!(preview
        .body()
        .contains("window=1000000us polls=4 hidHz=4.0 networkMax=50000us"));
    assert!(preview
        .body()
        .contains("window=2000000us polls=1 hidHz=0.5 networkMax=n/a"));
    assert!(preview.body().contains(
        "hidGapMax=26000us inputQueueMax=7200us fenceMax=2100us acquireMax=16715us presentMax=35us"
    ));
    assert!(preview
        .body()
        .contains("hidGapMax=4000us inputQueueMax=n/a fenceMax=n/a acquireMax=n/a presentMax=n/a"));
}

#[test]
fn independent_watch_records_while_presentation_is_blocked() {
    use super::heartbeat::{Heartbeat, Step};
    let f = Fixture::new();
    let mut library = f.open();
    let mut logs = Logging::open(&library).unwrap();
    logs.set_recording(&mut library, true).unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    let mut count = 0;
    let watch = Heartbeat::start(&logs, std::time::Duration::from_millis(10), move || {
        count += 1;
        send.send(count).unwrap();
        format!("udpTotal={count} assembledTotal=0 decoded=0 shown=0")
    })
    .unwrap();
    for step in [
        Step::Input,
        Step::Network,
        Step::Controls,
        Step::Metrics,
        Step::Decode,
        Step::Prepare,
        Step::Overlay,
        Step::Wait,
        Step::Present,
    ] {
        watch.mark(step);
    }
    // No presentation loop ticks, telemetry drains or frame arrivals here.
    for n in 1..=4 {
        assert_eq!(
            recv.recv_timeout(std::time::Duration::from_secs(2))
                .unwrap(),
            n
        );
    }
    drop(watch);
    let review = logs.review("1").unwrap();
    let stream = review.text(LogFile::Stream).unwrap();
    assert!(stream.matches("step=present").count() >= 3, "{stream}");
    assert!(stream.contains("udpTotal=4"), "{stream}");
}

/// Synthetic wall-clock replay. Compare the observer cost at the same cadence
/// and report deliberately delayed submissions separately from normal frames.
#[test]
#[ignore = "run alone on an idle machine with --ignored --nocapture"]
fn watch_timing_replay() {
    use super::heartbeat::{Heartbeat, Step::*};
    use std::time::{Duration, Instant};
    let f = Fixture::new();
    let mut library = f.open();
    let mut logs = Logging::open(&library).unwrap();
    logs.set_recording(&mut library, true).unwrap();
    let (_tx, rx) = artemis_playback::channel(4).unwrap();
    let ms = Duration::from_millis;
    for enabled in [false, true] {
        let read = rx.progress_reader();
        let watch = if enabled {
            Heartbeat::start(&logs, ms(500), move || {
                format!("shown={:?}", read().map(|m| m.presented))
            })
            .unwrap()
        } else {
            Heartbeat::default()
        };
        let mut samples = [Vec::new(), Vec::new()];
        let mut previous = Instant::now();
        for i in 0..240 {
            let stalled = i % 20 == 19;
            let start = Instant::now();
            for stage in [
                Input, Network, Controls, Metrics, Decode, Prepare, Overlay, Present,
            ] {
                watch.mark(stage);
            }
            std::thread::sleep(if stalled { ms(75) } else { ms(2) });
            let now = Instant::now();
            samples[stalled as usize]
                .push(((now - start).as_micros(), (now - previous).as_micros()));
            previous = now;
            watch.mark(Wait);
            std::thread::sleep(ms(14));
        }
        for (kind, pairs) in ["steady", "induced"].into_iter().zip(samples) {
            let stats = |mut values: Vec<u128>| {
                values.sort_unstable();
                let count = values.len();
                (
                    values.iter().sum::<u128>() / count as u128,
                    values[(count * 99).div_ceil(100) - 1],
                )
            };
            let (work, intervals) = pairs.into_iter().unzip();
            println!(
                "watch={enabled} {kind} avg/p99 us simulated input-to-submit {:?} interval {:?}",
                stats(work),
                stats(intervals)
            );
        }
    }
}

#[test]
fn routine_records_wait_for_a_batch_and_problems_do_not() {
    let f = Fixture::new();
    let mut library = f.open();
    let mut logs = Logging::open(&library).unwrap();
    logs.set_recording(&mut library, true).unwrap();
    let path = f.0.join("stream_diag.log");
    let wait = |text: &str| {
        let end = Instant::now() + Duration::from_secs(5);
        while !fs::read_to_string(&path).is_ok_and(|log| log.contains(text)) {
            assert!(Instant::now() < end, "{text} was not written");
            thread::sleep(Duration::from_millis(5));
        }
    };
    logs.stream(Severity::Info, "routine");
    thread::sleep(Duration::from_millis(300));
    assert!(!path.exists());
    logs.stream(Severity::Warning, "problem");
    wait("problem");
    let log = fs::read_to_string(&path).unwrap();
    assert!(log.find("routine").unwrap() < log.find("problem").unwrap());
    logs.stream(Severity::Info, "last routine");
    logs.flush();
    wait("last routine");
    for i in 0..128 {
        logs.stream(Severity::Info, &format!("burst {i} end"));
    }
    wait("burst 127 end");
}
