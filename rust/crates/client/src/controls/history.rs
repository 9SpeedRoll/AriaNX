//! Read one saved comparison off the render thread. Serde skips both raw traces.
use super::*;
use artemis_overlay::ComparisonPage;
use serde::Deserialize;
use std::io::BufReader;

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
    report: Report,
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
struct Report {
    profile: Profile,
    stats: Stats,
    summary: Summary,
}
#[derive(Deserialize)]
struct Summary {
    network_drop_percent: f64,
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
    fn page(self, stamp: u64) -> Option<ComparisonPage> {
        let first = &self.runs[0].report;
        let p = &first.profile;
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
            let lost = r.report.summary.network_drop_percent;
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
        let stats = &first.stats;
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
        let notes = [
            best.map_or("No valid delay samples".into(), |(ms, name)| {
                format!("Lowest delay   {name}  ({ms:.1} ms)")
            }),
            smooth.map_or("Hitch count unavailable".into(), |((n, _), name)| {
                format!("Fewest hitches   {name}  ({n} gaps over {cutoff:.1} ms)")
            }),
            if self.version.ends_with(".test.13") {
                "Test 13 varied GPU prep during the comparison.".into()
            } else {
                format!("A hitch is a gap over {cutoff:.1} ms. Each mode ran separately.")
            },
            self.route_sample.map_or("Route not recorded".into(), |s| {
                format!("Route sample   {s}")
            }),
        ];
        Some(ComparisonPage {
            stamp,
            heading,
            context,
            columns,
            notes,
        })
    }
}

fn read(
    dir: &Path,
    current: Option<u64>,
    direction: i8,
) -> std::io::Result<Option<ComparisonPage>> {
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        other => other?,
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(stamp) = name
            .to_str()
            .and_then(|s| s.strip_prefix("pacing_"))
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
    pub(super) fn load_history(&mut self, direction: i8) {
        let Some(home) = self.home.clone() else {
            return;
        };
        if self.worker.is_some() || self.comparison.is_some() {
            self.view.notice("Another operation is in progress");
            return;
        }
        let current = self.model.results.as_ref().map(|p| p.stamp);
        let (tx, rx) = std::sync::mpsc::channel();
        match jobs::spawn(move || {
            if let Some(page) = read(&home.join("benchmarks"), current, direction)? {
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
    while let Some(page) = read(&dir, current, -1).unwrap() {
        assert!(current.is_none_or(|stamp| page.stamp < stamp));
        println!("{} | {} | {}", page.heading, page.notes[0], page.notes[1]);
        current = Some(page.stamp);
    }
    assert!(current.is_some());
}
