//! Read saved summaries off the render thread. Skip the raw frame tables.
use super::*;
use artemis_overlay::{ResultKind, ResultPage};
use serde::Deserialize;
use std::io::BufReader;

#[derive(Deserialize)]
struct SingleReport {
    profile: serde_json::Value,
    summary: serde_json::Value,
    stats: serde_json::Value,
    #[serde(default)]
    runtime: serde_json::Value,
}

#[derive(Deserialize)]
struct Saved {
    version: String,
    route_sample: Option<String>,
    runs: [Run; 4],
}
#[derive(Deserialize)]
struct Run {
    preset: String,
    fresh: Fresh,
    report: SingleReport,
}
#[derive(Deserialize)]
struct Fresh {
    fps: f64,
    pipeline_ms_mean: f64,
    gap_ms_p99: f64,
    gaps_over_25ms: u64,
    hitches: Option<u64>,
}
#[derive(Deserialize)]
struct Profile {
    width: i32,
    height: i32,
    fps: i32,
    bitrate_kbps: i32,
}
#[derive(Deserialize)]
struct Stats {
    captured_at: String,
    app: String,
}

impl Saved {
    fn page(self, stamp: u64) -> Option<ResultPage> {
        let first = &self.runs[0].report;
        let mut details = Vec::with_capacity(4);
        let p = Profile::deserialize(&first.profile).ok()?;
        let fps = p.fps.clamp(1, 60);
        let cutoff = 1500. / fps as f64;
        let mut columns = std::array::from_fn(|_| Default::default());
        let mut best = None;
        let mut smooth = None;
        for (i, r) in self.runs.iter().enumerate() {
            if r.preset != artemis_settings::PacingPreset::ALL[i].label() {
                return None;
            }
            let f = &r.fresh;
            let lost = r.report.summary["network_drop_percent"].as_f64()?;
            let mut detail = single(&r.report, stamp, ResultKind::Detail)?;
            detail.heading = format!(
                "{}   ·   {}",
                r.preset,
                r.report.stats["captured_at"].as_str()?.replace('T', " ")
            );
            detail.notes[1] = format!(
                "{}   ·   {:.1} fresh FPS   ·   {:.1} ms p99 frame time",
                r.preset, f.fps, f.gap_ms_p99
            );
            details.push(detail.into());
            let hits = f
                .hitches
                .or_else(|| (fps == 60).then_some(f.gaps_over_25ms));
            columns[i] = [
                r.preset.clone(),
                format!("{:.1}", f.fps),
                format!("{:.1}", f.pipeline_ms_mean),
                format!("{:.1}", f.gap_ms_p99),
                hits.map_or_else(|| "-".into(), |v| v.to_string()),
                format!("{lost:.2}%"),
            ];
            if f.fps > 0. && f.pipeline_ms_mean > 0. && f.gap_ms_p99 > 0. {
                if best.is_none_or(|(ms, _)| f.pipeline_ms_mean < ms) {
                    best = Some((f.pipeline_ms_mean, &r.preset))
                }
                if let Some(count) = hits {
                    let key = (count, f.gap_ms_p99);
                    if smooth.is_none_or(|(k, _)| key < k) {
                        smooth = Some((key, &r.preset))
                    }
                }
            }
        }
        let stats = Stats::deserialize(&first.stats).ok()?;
        let heading = format!(
            "{}   ·   {}",
            stats.captured_at.replace('T', " "),
            self.version
        );
        let context = format!(
            "{}×{}   {} FPS   {:.1} Mbps   ·   {}",
            p.width,
            p.height,
            p.fps,
            p.bitrate_kbps as f64 / 1000.,
            stats.app
        );
        let takeaway = match (best, smooth) {
            (Some((_, fast)), Some((_, steady))) if fast == steady => {
                format!("{fast} had both the lowest delay and fewest hitches.")
            }
            (Some((ms, _)), Some((_, steady))) => {
                let delay = self
                    .runs
                    .iter()
                    .find(|r| &r.preset == steady)
                    .unwrap()
                    .fresh
                    .pipeline_ms_mean;
                format!(
                    "{steady} costs {:.1} ms more than the fastest mode.",
                    delay - ms
                )
            }
            _ => "Repeat in a similar scene for a fuller comparison.".into(),
        };
        let notes = [
            best.map_or("No valid delay samples".into(), |(ms, name)| {
                format!("Lowest delay   {name}  ({ms:.1} ms)")
            }),
            smooth.map_or("Hitch count unavailable".into(), |((n, _), name)| {
                format!("Fewest hitches   {name}  ({n} intervals over {cutoff:.1} ms)")
            }),
            if self.version.ends_with(".test.13") {
                "Test 13 varied GPU prep during the comparison.".into()
            } else {
                takeaway
            },
            self.route_sample.map_or("Route not recorded".into(), |s| {
                format!("Route sample   {s}")
            }),
        ];
        Some(ResultPage {
            details,
            kind: ResultKind::Comparison,
            stamp,
            heading,
            context,
            columns,
            notes,
        })
    }
}

fn single(report: &SingleReport, stamp: u64, kind: ResultKind) -> Option<ResultPage> {
    let SingleReport {
        stats: s,
        summary,
        profile,
        runtime,
    } = report;
    let fps = summary["rendered_fps_mean"].as_f64()?;
    let duration = summary["duration_seconds"].as_f64()?;
    let lost = summary["network_drop_percent"].as_f64()?;
    let score = summary["stability_score"].as_f64()?;
    let target = profile["fps"].as_f64()?;
    let samples = s["sample_count"].as_u64()?;
    let when = if kind == ResultKind::Current {
        "Current run".into()
    } else {
        s["captured_at"].as_str()?.replace('T', " ")
    };
    let heading = format!("{when}  ·  {duration:.1} s  ·  {samples} samples");
    let pacing = s["cadence"]["pacing"].as_str().unwrap_or("Mode unknown");
    let context = format!(
        "{}×{}  ·  {target:.0} FPS  ·  {pacing}  ·  {}",
        profile["width"].as_i64()?,
        profile["height"].as_i64()?,
        s["app"].as_str().unwrap_or("")
    );
    let columns = [
        ("Decode", "decode_ms"),
        ("Queue wait", "queue_wait_ms"),
        ("Render", "render_ms"),
        ("Pipeline", "client_pipeline_ms"),
    ]
    .map(|(name, key)| {
        let [avg, median, p95, p99, max] = ["mean", "median", "p95", "p99", "max"].map(|field| {
            s[key][field]
                .as_f64()
                .map_or_else(|| "-".into(), |x| format!("{x:.1}"))
        });
        [name.to_owned(), avg, median, p95, p99, max]
    });
    let skips = s["queue_skipped_frames"]
        .as_u64()
        .map_or_else(|| "-".into(), |n| n.to_string());
    let clocks = ["cpu_clock_hz", "gpu_clock_hz", "memory_clock_hz"].map(|key| {
        runtime[key]
            .as_u64()
            .filter(|v| *v != 0)
            .map_or_else(|| "-".into(), |v| (v / 1_000_000).to_string())
    });
    let rate = |key: &str| {
        s[key]["mean"]
            .as_f64()
            .map_or_else(|| "-".into(), |v| format!("{v:.1}"))
    };
    let conclusion = if samples < 8 || duration < 2. {
        "Short sample. Record longer for a useful comparison."
    } else if fps <= 0. {
        "No fresh output measured."
    } else if lost >= 0.5 {
        "Network drops recorded. Repeat on a stable connection."
    } else if s["queue_wait_ms"]["mean"]
        .as_f64()
        .is_some_and(|q| q > 1000. / target.clamp(1., 60.))
    {
        "Over one frame in the queue. Try a faster preset."
    } else if fps < target.min(60.) * 0.97 {
        "Below target. Compare received and decoded FPS."
    } else {
        "Near target on average. Compare modes to check hitches."
    };
    let notes = [
        conclusion.to_owned(),
        format!(
            "Received {}   Decoded {}   Rendered {fps:.1} FPS",
            rate("received_fps"),
            rate("decoded_fps")
        ),
        format!("Stability {score:.0}/100   Network loss {lost:.2}%   Skips {skips}"),
        format!("CPU / GPU / memory    {} MHz", clocks.join(" / ")),
    ];
    Some(ResultPage {
        details: Vec::new(),
        kind,
        stamp,
        heading,
        context,
        columns,
        notes,
    })
}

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
        let Ok(file) = std::fs::File::open(path) else {
            continue;
        };
        if kind == ResultKind::Benchmark {
            if let Ok(report) = serde_json::from_reader(BufReader::with_capacity(65536, file)) {
                if let Some(page) = single(&report, stamp, kind) {
                    return Ok(Some(page));
                }
            }
            continue;
        }
        let Ok(saved) = serde_json::from_reader::<_, Saved>(BufReader::with_capacity(65536, file))
        else {
            continue;
        };
        if let Some(page) = saved.page(stamp) {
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
                single(&serde_json::from_str(&report.to_json())?, 0, kind)
            } else {
                read(&home.join("benchmarks"), kind, current, direction)?
            };
            if let Some(page) = page {
                let _ = tx.send(page);
            }
            Ok(String::new())
        }) {
            Ok(handle) => self.worker = Some((Job::History(direction, rx), handle)),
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
