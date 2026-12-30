//! Turn a recording into one results page. Used by the stream menu for the
//! current run and by both viewers for saved files. File worker only.
use super::rows::{self, Names, Table, Text};
use artemis_benchmark::{Analysis, Arrived, Delivery, FrameRow, LinkSample, LINK_COLUMNS};
use artemis_overlay::{ResultFacts, ResultKind, ResultPage};
use serde::Deserialize;
use std::{
    io::{BufReader, ErrorKind, Read},
    path::Path,
};

/// Several times the largest recording this app writes.
pub(super) const FILE_BYTES: u64 = 32 << 20;

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct SingleReport {
    #[serde(deserialize_with = "rows::section")]
    pub profile: serde_json::Value,
    #[serde(deserialize_with = "rows::section")]
    pub summary: serde_json::Value,
    #[serde(deserialize_with = "rows::section")]
    pub stats: serde_json::Value,
    #[serde(deserialize_with = "rows::section")]
    pub runtime: serde_json::Value,
}

/// Everything a page takes from the frame tables of one run.
#[derive(Default)]
pub(crate) struct Frames {
    pub shown: Vec<FrameRow>,
    /// First packet, on the transport clock, with the whole picture.
    pub network: Vec<(i64, Arrived)>,
    /// Packet counts and ping. Empty in files without link samples.
    pub link: Vec<LinkSample>,
    pub dropped: u64,
    pub menu_frames: u64,
    /// Every shown picture over the whole run, and its length. Older files
    /// have only the frame table.
    pub shown_fps: Option<f64>,
    pub elapsed_ms: Option<u64>,
    pub spacing: Option<Spacing>,
}

/// Frame interval smoothing, as recorded with the run.
#[derive(Clone, Copy, Deserialize)]
pub(crate) struct Spacing {
    #[serde(rename = "motion_spacing_at_start")]
    pub start: Option<bool>,
    #[serde(rename = "motion_spacing_changed")]
    pub changed: Option<bool>,
}

impl Spacing {
    fn label(self) -> Option<&'static str> {
        Some(match (self.start?, self.changed?) {
            (_, true) => "Changed during the run",
            (true, false) => "On",
            (false, false) => "Off",
        })
    }
}

/// A finite number small enough to print and draw.
pub(super) fn number(value: &serde_json::Value) -> Option<f64> {
    value.as_f64().filter(|v| v.abs() <= 1e9)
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
            host_ms: mean(
                &mut self
                    .network
                    .iter()
                    .map(|r| r.1.host_us)
                    .filter(|us| *us > 0),
            ),
            assembly_ms: mean(
                &mut self
                    .network
                    .iter()
                    .filter(|r| r.0 > 0 && r.1.ready_us >= r.0)
                    .map(|r| r.1.ready_us - r.0),
            ),
            uncharted: self.dropped,
            menu_frames: self.menu_frames,
            shown_fps: self.shown_fps.filter(|v| (0. ..=1e6).contains(v)),
            elapsed: self.elapsed_ms.map(|ms| ms as f64 / 1000.),
            spacing: self.spacing.and_then(Spacing::label),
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

const NETWORK_COLUMNS: usize = 8;

/// The leading columns of one `network_frames` row.
pub(crate) fn received<T: Copy + TryInto<i64>>(row: [T; NETWORK_COLUMNS]) -> (i64, Arrived) {
    let [number, rtp, host_us, first, _, ready_us, _, repaired] =
        row.map(|v| v.try_into().unwrap_or(-1));
    let arrived = Arrived {
        number,
        ready_us,
        rtp: rtp as u32,
        host_us,
        repaired: repaired > 0,
    };
    (first, arrived)
}

fn network(columns: &[String], rows: Table<NETWORK_COLUMNS, 6>) -> Vec<(i64, Arrived)> {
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
    // The timing columns came first. Only read the others under their own name.
    let named = |i: usize, name| columns.get(i).is_some_and(|c| c == name);
    let sequence = named(0, "frame") && named(1, "rtp_timestamp");
    let repairs = named(7, "repaired_packets");
    rows.0
        .into_iter()
        .map(|mut r| {
            if !sequence {
                (r[0], r[1]) = (-1, 0);
            }
            if !repairs {
                r[7] = 0;
            }
            received(r)
        })
        .collect()
}

fn link(columns: &[String], rows: Table<{ LINK_COLUMNS.len() }>) -> Vec<LinkSample> {
    if !columns
        .iter()
        .take(LINK_COLUMNS.len())
        .eq(LINK_COLUMNS.iter())
    {
        return Vec::new();
    }
    rows.0.into_iter().map(Into::into).collect()
}

/// A manual benchmark. Its tables sit beside the report at the root.
#[derive(Deserialize)]
struct Single {
    #[serde(deserialize_with = "rows::section")]
    profile: serde_json::Value,
    #[serde(deserialize_with = "rows::section")]
    summary: serde_json::Value,
    #[serde(deserialize_with = "rows::section")]
    stats: serde_json::Value,
    #[serde(default, deserialize_with = "rows::section")]
    runtime: serde_json::Value,
    route_sample: Option<Text>,
    fresh: Option<Counted>,
    elapsed_ms: Option<u64>,
    queue_settings: Option<Spacing>,
    #[serde(default)]
    presented_dropped_rows: u64,
    #[serde(default)]
    presented_columns: Names,
    #[serde(default)]
    network_columns: Names,
    #[serde(default)]
    link_columns: Names,
    #[serde(default)]
    presented: Table<5>,
    #[serde(default)]
    network_frames: Table<NETWORK_COLUMNS, 6>,
    #[serde(default)]
    link_samples: Table<{ LINK_COLUMNS.len() }>,
}
#[derive(Deserialize)]
struct Counted {
    fps: Option<f64>,
    #[serde(default)]
    menu_frames: u64,
}

impl Single {
    fn page(self, stamp: u64) -> Option<ResultPage> {
        let frames = Frames {
            shown: if known(&self.presented_columns.0) {
                self.presented.0
            } else {
                Vec::new()
            },
            network: network(&self.network_columns.0, self.network_frames),
            link: link(&self.link_columns.0, self.link_samples),
            dropped: self.presented_dropped_rows,
            menu_frames: self.fresh.as_ref().map_or(0, |f| f.menu_frames),
            shown_fps: self.fresh.and_then(|f| f.fps),
            elapsed_ms: self.elapsed_ms,
            spacing: self.queue_settings,
        };
        let report = SingleReport {
            profile: self.profile,
            summary: self.summary,
            stats: self.stats,
            runtime: self.runtime,
        };
        let mut page = single(&report, &frames, stamp, ResultKind::Benchmark)?;
        page.facts.route = self.route_sample.map(|t| t.0);
        Some(page)
    }
}

#[derive(Deserialize)]
struct Saved {
    version: Text,
    route_sample: Option<Text>,
    queue_settings: Option<Spacing>,
    #[serde(default)]
    presented_columns: Names,
    #[serde(default)]
    network_columns: Names,
    #[serde(default)]
    link_columns: Names,
    runs: [Run; 4],
}
#[derive(Deserialize)]
struct Run {
    preset: Text,
    elapsed_ms: Option<u64>,
    fresh: Fresh,
    report: SingleReport,
    #[serde(default)]
    presented_dropped_rows: u64,
    #[serde(default)]
    presented: Table<5>,
    #[serde(default)]
    network_frames: Table<NETWORK_COLUMNS, 6>,
    #[serde(default)]
    link_samples: Table<{ LINK_COLUMNS.len() }>,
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
        let route = self.route_sample.take().map(|t| t.0);
        let version = self.version.0;
        let tables: [_; 4] = std::array::from_fn(|i| {
            let run = &mut self.runs[i];
            let rows = std::mem::take(&mut run.presented).0;
            Frames {
                shown: if known(&self.presented_columns.0) {
                    rows
                } else {
                    Vec::new()
                },
                network: network(
                    &self.network_columns.0,
                    std::mem::take(&mut run.network_frames),
                ),
                link: link(&self.link_columns.0, std::mem::take(&mut run.link_samples)),
                dropped: run.presented_dropped_rows,
                menu_frames: run.fresh.menu_frames,
                shown_fps: Some(run.fresh.fps),
                elapsed_ms: run.elapsed_ms,
                spacing: self.queue_settings,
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
            if r.preset.0 != artemis_settings::PacingPreset::ALL[i].label() {
                return None;
            }
            let f = &r.fresh;
            if [f.fps, f.pipeline_ms_mean, f.gap_ms_p99]
                .iter()
                .any(|v| v.abs() > 1e9)
            {
                return None;
            }
            let lost = number(&r.report.summary["network_drop_percent"])?;
            let mut detail = single(&r.report, &tables[i], stamp, ResultKind::Detail)?;
            detail.facts.route.clone_from(&route);
            let shown = counted_fps(&detail.facts, detail.analysis.as_ref())
                .or(detail.facts.rates[2])
                .unwrap_or(f.fps);
            detail.heading = format!(
                "{}   ·   {}",
                r.preset.0,
                r.report.stats["captured_at"].as_str()?.replace('T', " ")
            );
            detail.notes[1] = format!(
                "{}   ·   {:.1} fresh FPS   ·   {:.1} ms p99 frame time",
                r.preset.0, shown, f.gap_ms_p99
            );
            details.push(detail.into());
            let hits = f
                .hitches
                .or_else(|| (fps == 60).then_some(f.gaps_over_25ms));
            columns[i] = [
                r.preset.0.clone(),
                format!("{shown:.1}"),
                format!("{:.1}", f.pipeline_ms_mean),
                format!("{:.1}", f.gap_ms_p99),
                hits.map_or_else(|| "-".into(), |v| v.to_string()),
                format!("{lost:.2}%"),
            ];
            if shown > 0. && f.pipeline_ms_mean > 0. && f.gap_ms_p99 > 0. {
                if best.is_none_or(|(ms, _)| f.pipeline_ms_mean < ms) {
                    best = Some((f.pipeline_ms_mean, &r.preset.0))
                }
                if let Some(count) = hits {
                    let key = (count, f.gap_ms_p99);
                    if smooth.is_none_or(|(k, _)| key < k) {
                        smooth = Some((key, &r.preset.0))
                    }
                }
            }
        }
        let stats = Stats::deserialize(&first.stats).ok()?;
        let heading = format!("{}   ·   {}", stats.captured_at.replace('T', " "), version);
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
                    .find(|r| &r.preset.0 == steady)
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
            route.map_or("Route not recorded".into(), |s| {
                format!("Route sample   {s}")
            }),
        ];
        Some(ResultPage {
            facts: ResultFacts {
                target_fps: f64::from(p.fps),
                spacing: self.queue_settings.and_then(Spacing::label),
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

/// The rate behind both the bar and the conclusion. None leaves only samples.
pub(super) fn counted_fps(facts: &ResultFacts, analysis: Option<&Analysis>) -> Option<f64> {
    facts.shown_fps.or(analysis.map(|a| a.fps))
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
    let sampled = number(&summary["rendered_fps_mean"])?;
    let duration = number(&summary["duration_seconds"])?;
    let lost = number(&summary["network_drop_percent"])?;
    let score = number(&summary["stability_score"])?;
    let target = number(&profile["fps"])?;
    // A sampled rate can miss a freeze, so prefer the count.
    let mut facts = frames.facts();
    // Only the Switch records pictures. Zero from another client is a missing
    // count, but on a Switch it is a stopped stream, whatever the samples say.
    if runtime["platform"] != "Nintendo Switch" && frames.shown.is_empty() {
        facts.shown_fps = facts.shown_fps.filter(|v| *v > 0.);
    }
    let delivery = Delivery {
        arrivals: frames.network.iter().map(|r| r.1).collect(),
        samples: frames.link.clone(),
    };
    let analysis = Analysis::explained(&frames.shown, target as i32, &delivery);
    let fps = counted_fps(&facts, analysis.as_ref()).unwrap_or(sampled);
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
        let [avg, median, p95, p99, max] = ["mean", "median", "p95", "p99", "max"]
            .map(|field| number(&s[key][field]).map_or_else(|| "-".into(), |x| format!("{x:.1}")));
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
    let rate =
        |key: &str| number(&s[key]["mean"]).map_or_else(|| "-".into(), |v| format!("{v:.1}"));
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
            "Sampled rates   Received {}   Decoded {}   Shown {sampled:.1} FPS",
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
                number(&s["received_fps"]["mean"]),
                number(&s["decoded_fps"]["mean"]),
                Some(sampled),
            ],
            received_fps: s["received_frames"]
                .as_u64()
                .filter(|n| *n > 0 && duration > 0.)
                .map(|n| n as f64 / duration)
                .filter(|v| *v <= 1e6),
            pipeline_ms: number(&s["client_pipeline_ms"]["mean"]),
            ..facts
        },
        analysis,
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
    let file = std::fs::File::open(path)?;
    if file.metadata()?.len() > FILE_BYTES {
        return Err(ErrorKind::FileTooLarge.into());
    }
    let file = BufReader::with_capacity(65_536, file.take(FILE_BYTES));
    let page = if kind == ResultKind::Comparison {
        serde_json::from_reader::<_, Saved>(file)?.page(stamp)
    } else {
        serde_json::from_reader::<_, Single>(file)?.page(stamp)
    };
    page.ok_or_else(|| ErrorKind::InvalidData.into())
}
