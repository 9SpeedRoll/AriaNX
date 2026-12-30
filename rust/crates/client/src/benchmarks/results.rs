//! Turn a recording into one results page. Used by the stream menu for the
//! current run and by both viewers for saved files. File worker only.
use super::rows::Table;
use artemis_benchmark::{Analysis, FrameRow};
use artemis_overlay::{ResultFacts, ResultKind, ResultPage};
use serde::Deserialize;
use std::{io::BufReader, path::Path};

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct SingleReport {
    pub profile: serde_json::Value,
    pub summary: serde_json::Value,
    pub stats: serde_json::Value,
    pub runtime: serde_json::Value,
}

/// Everything a page takes from the frame tables of one run.
#[derive(Default)]
pub(crate) struct Frames {
    pub shown: Vec<FrameRow>,
    /// Host latency, first packet and assembled, on the transport clock.
    pub network: Vec<[i64; 3]>,
    pub dropped: u64,
    pub menu_frames: u64,
}

impl Frames {
    fn facts(&self) -> ResultFacts {
        let mean = |values: &mut dyn Iterator<Item = i64>| {
            let (mut sum, mut n) = (0., 0u32);
            for us in values {
                sum += us as f64;
                n += 1;
            }
            (n > 0).then(|| sum / f64::from(n) / 1000.)
        };
        ResultFacts {
            // Zero means the host sent no timing for this picture.
            host_ms: mean(&mut self.network.iter().map(|r| r[0]).filter(|us| *us > 0)),
            assembly_ms: mean(
                &mut self
                    .network
                    .iter()
                    .filter(|r| r[1] > 0 && r[2] >= r[1])
                    .map(|r| r[2] - r[1]),
            ),
            uncharted: self.dropped,
            menu_frames: self.menu_frames,
            ..Default::default()
        }
    }
}

const FRAME_COLUMNS: [&str; 5] = [
    "frame",
    "assembled_us",
    "decoded_us",
    "selected_us",
    "presented_us",
];

/// Chart only columns with a known meaning, whatever wrote the file.
fn known(columns: &[String]) -> bool {
    columns.is_empty() || columns.iter().take(5).eq(FRAME_COLUMNS.iter())
}

fn network(columns: &[String], rows: Table<6>) -> Vec<[i64; 3]> {
    let expected = [
        (2, "host_latency_us"),
        (3, "first_packet_us"),
        (5, "assembled_us"),
    ];
    if expected
        .iter()
        .any(|(i, name)| columns.get(*i).is_none_or(|c| c != name))
    {
        return Vec::new();
    }
    rows.0.into_iter().map(|r| [r[2], r[3], r[5]]).collect()
}

/// A manual benchmark. Its tables sit beside the report at the root.
#[derive(Deserialize)]
struct Single {
    profile: serde_json::Value,
    summary: serde_json::Value,
    stats: serde_json::Value,
    #[serde(default)]
    runtime: serde_json::Value,
    route_sample: Option<String>,
    fresh: Option<MenuFrames>,
    #[serde(default)]
    presented_dropped_rows: u64,
    #[serde(default)]
    presented_columns: Vec<String>,
    #[serde(default)]
    network_columns: Vec<String>,
    #[serde(default)]
    presented: Table<5>,
    #[serde(default)]
    network_frames: Table<6>,
}
#[derive(Deserialize)]
struct MenuFrames {
    #[serde(default)]
    menu_frames: u64,
}

impl Single {
    fn page(self, stamp: u64) -> Option<ResultPage> {
        let frames = Frames {
            shown: if known(&self.presented_columns) {
                self.presented.0
            } else {
                Vec::new()
            },
            network: network(&self.network_columns, self.network_frames),
            dropped: self.presented_dropped_rows,
            menu_frames: self.fresh.map_or(0, |f| f.menu_frames),
        };
        let report = SingleReport {
            profile: self.profile,
            summary: self.summary,
            stats: self.stats,
            runtime: self.runtime,
        };
        let mut page = single(&report, &frames, stamp, ResultKind::Benchmark)?;
        page.facts.route = self.route_sample;
        Some(page)
    }
}

#[derive(Deserialize)]
struct Saved {
    version: String,
    route_sample: Option<String>,
    #[serde(default)]
    presented_columns: Vec<String>,
    #[serde(default)]
    network_columns: Vec<String>,
    runs: [Run; 4],
}
#[derive(Deserialize)]
struct Run {
    preset: String,
    fresh: Fresh,
    report: SingleReport,
    #[serde(default)]
    presented_dropped_rows: u64,
    #[serde(default)]
    presented: Table<5>,
    #[serde(default)]
    network_frames: Table<6>,
}
#[derive(Deserialize)]
struct Fresh {
    fps: f64,
    pipeline_ms_mean: f64,
    gap_ms_p99: f64,
    gaps_over_25ms: u64,
    hitches: Option<u64>,
    #[serde(default)]
    menu_frames: u64,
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
    fn page(mut self, stamp: u64) -> Option<ResultPage> {
        let tables: [_; 4] = std::array::from_fn(|i| {
            let run = &mut self.runs[i];
            let rows = std::mem::take(&mut run.presented).0;
            Frames {
                shown: if known(&self.presented_columns) {
                    rows
                } else {
                    Vec::new()
                },
                network: network(
                    &self.network_columns,
                    std::mem::take(&mut run.network_frames),
                ),
                dropped: run.presented_dropped_rows,
                menu_frames: run.fresh.menu_frames,
            }
        });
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
            let mut detail = single(&r.report, &tables[i], stamp, ResultKind::Detail)?;
            detail.facts.route.clone_from(&self.route_sample);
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
            takeaway,
            self.route_sample.map_or("Route not recorded".into(), |s| {
                format!("Route sample   {s}")
            }),
        ];
        Some(ResultPage {
            facts: ResultFacts {
                target_fps: f64::from(p.fps),
                ..Default::default()
            },
            analysis: None,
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

pub(crate) fn single(
    report: &SingleReport,
    frames: &Frames,
    stamp: u64,
    kind: ResultKind,
) -> Option<ResultPage> {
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
            "Sampled rates   Received {}   Decoded {}   Shown {fps:.1} FPS",
            rate("received_fps"),
            rate("decoded_fps")
        ),
        format!("Stability {score:.0}/100   Network loss {lost:.2}%   Skips {skips}"),
        format!("CPU / GPU / memory    {} MHz", clocks.join(" / ")),
    ];
    Some(ResultPage {
        facts: ResultFacts {
            target_fps: target,
            rates: [
                s["received_fps"]["mean"].as_f64(),
                s["decoded_fps"]["mean"].as_f64(),
                Some(fps),
            ],
            received_fps: s["received_frames"]
                .as_u64()
                .filter(|n| *n > 0 && duration > 0.)
                .map(|n| n as f64 / duration),
            pipeline_ms: s["client_pipeline_ms"]["mean"].as_f64(),
            ..frames.facts()
        },
        analysis: Analysis::new(&frames.shown, target as i32),
        details: Vec::new(),
        kind,
        stamp,
        heading,
        context,
        columns,
        notes,
    })
}

/// Read one saved file. Err covers a missing, truncated or foreign file.
pub(crate) fn open(path: &Path, kind: ResultKind, stamp: u64) -> std::io::Result<ResultPage> {
    let file = BufReader::with_capacity(65_536, std::fs::File::open(path)?);
    let page = if kind == ResultKind::Comparison {
        serde_json::from_reader::<_, Saved>(file)?.page(stamp)
    } else {
        serde_json::from_reader::<_, Single>(file)?.page(stamp)
    };
    page.ok_or_else(|| std::io::ErrorKind::InvalidData.into())
}
