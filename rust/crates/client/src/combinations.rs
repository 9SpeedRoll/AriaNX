//! A fresh connection per case. Only the test launch copy is modified.
use artemis_host::App;
use artemis_settings::{PacingPreset, Profile};
use artemis_video::pacing::FrameTuning;
use std::path::Path;
use std::{
    io::{self, Write},
    time::Duration,
};
#[cfg(all(
    target_os = "horizon",
    feature = "switch-media",
    feature = "switch-private-tests"
))]
pub(crate) mod live;
#[cfg(any(test, feature = "switch-private-tests"))]
mod pages;

fn saved_default(path: &Path, apps: &[App]) -> Option<usize> {
    let mut f = artemis_settings::open_saved(path).ok()??;
    let (id, name, uuid): (i32, String, String) = serde_json::from_reader(&mut f).ok()?;
    let app = App::unique(apps, id)?;
    apps.iter()
        .position(|a| a.id == app.id && a.name == name && a.uuid == uuid)
}

const WARMUP: Duration = Duration::from_secs(5);
const MEASURE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub(crate) struct Case(u8);
impl Case {
    fn count(nx: bool) -> u8 {
        if nx {
            32
        } else {
            16
        }
    }
    fn at(i: u8, nx: bool) -> Self {
        // Gray code keeps successive runs one switch apart.
        let g = i ^ (i >> 1);
        // Alternate socket modes throughout the test to reduce drift bias.
        Self(if nx { ((g & 1) << 4) | (g >> 1) } else { g })
    }
    pub(crate) fn tuning(self) -> FrameTuning {
        FrameTuning {
            jitter_buffer: self.0 & 1 != 0,
            spike_buffer: self.0 & 2 != 0,
            gradual_release: self.0 & 4 != 0,
            preallocate_frames: self.0 & 8 != 0,
        }
    }
    fn socket(self) -> bool {
        self.0 & 16 != 0
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Distinct,
    Exhaustive,
    Only(PacingPreset),
}
impl Scope {
    fn label(self) -> &'static str {
        match self {
            Self::Distinct => "All presets (distinct)",
            Self::Exhaustive => "All presets (exhaustive)",
            Self::Only(p) => p.label(),
        }
    }
    fn cases(self, nx: bool) -> Vec<(PacingPreset, Case)> {
        let mut out = Vec::new();
        // Compare the same switches across presets before advancing the mask.
        for i in 0..Case::count(nx) {
            let case = Case::at(i, nx);
            for preset in PacingPreset::ALL {
                if matches!(self,Self::Only(p) if p!=preset) {
                    continue;
                }
                let active = case.active(preset);
                if self == Self::Exhaustive || case.0 == active.0 {
                    out.push((preset, case));
                }
            }
        }
        out
    }
}
impl Case {
    // All test profiles use a three-frame queue at 30 or 60 FPS.
    fn active(self, preset: PacingPreset) -> Self {
        if !artemis_overlay::pacing_mode(preset).policy().uses_credit() {
            Self(self.0 & !7)
        } else if !self.tuning().tracks_arrivals() {
            Self(self.0 & !4)
        } else {
            self
        }
    }
}

pub(crate) struct Run {
    pub case: Case,
    preset: PacingPreset,
    pub attempt: u32,
    pub phase: &'static str,
    pub failure: String,
    pub nx: bool,
    pub matched: Option<bool>,
    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    started: std::time::Instant,
    first: Option<Duration>,
    previous: Option<Duration>,
    pipeline: Vec<u64>,
    queue: Vec<u64>,
    intervals: Vec<u64>,
    frames: u32,
    loss: Option<(u64, u64)>,
    profile: (i32, i32, i32),
}
impl Run {
    fn new(case: Case, nx: bool, p: &Profile) -> Self {
        Self {
            case,
            preset: p.pacing_preset(),
            attempt: 1,
            phase: "host_check",
            failure: String::new(),
            nx,
            matched: None,
            #[cfg(all(target_os = "horizon", feature = "switch-media"))]
            started: std::time::Instant::now(),
            first: None,
            previous: None,
            pipeline: Vec::with_capacity(2000),
            queue: Vec::with_capacity(2000),
            intervals: Vec::with_capacity(2000),
            frames: 0,
            loss: None,
            profile: (p.fps, p.resolution_height, p.bitrate_kbps),
        }
    }
    // Never copy arbitrary server messages, addresses or session URLs into CSV.
    pub fn record_error(&mut self, error: &(dyn std::error::Error + 'static)) {
        if !self.failure.is_empty() {
            return;
        }
        self.failure = if let Some(e) = error.downcast_ref::<artemis_stream::Error>() {
            match e {
                artemis_stream::Error::Invalid(_) => "Invalid stream options".into(),
                _ => e.to_string(),
            }
        } else if let Some(artemis_host::Error::Host { code, .. }) =
            error.downcast_ref::<artemis_host::Error>()
        {
            format!("Host rejected request ({code})")
        } else if let Some(e) = error.downcast_ref::<io::Error>() {
            format!("IO {:?}", e.kind())
        } else {
            match error.to_string().as_str() {
                "Host session changed. Refresh and try again." => "Host session changed",
                "Video stopped arriving" => "Video stopped arriving",
                "Audio device failed" => "Audio device failed",
                "Video decoder failed. Start a new session." => "Video decoder failed",
                "NX peer availability changed" => "NX peer availability changed",
                "Combination test timed out" => "Startup timeout",
                _ => "Unclassified failure",
            }
            .to_string()
        };
    }

    fn sample_start(&self) -> Duration {
        self.first.unwrap_or(WARMUP + MEASURE).max(WARMUP)
    }
    #[cfg(all(target_os = "horizon", feature = "switch-media"))]
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
    pub fn observe_loss(&mut self, now: Duration, missing: u64) {
        if now >= self.sample_start() && !self.finished(now) {
            self.loss.get_or_insert((missing, missing)).1 = missing;
        }
    }
    pub fn finished(&self, now: Duration) -> bool {
        now >= WARMUP + MEASURE
    }
    pub fn has_samples(&self) -> bool {
        self.frames != 0
    }
    pub fn presented(
        &mut self,
        now: Duration,
        pipeline: Option<Duration>,
        queue: Option<Duration>,
    ) {
        self.first.get_or_insert(now);
        if now < WARMUP || self.finished(now) {
            return;
        }
        self.frames += 1;
        if let Some(last) = self.previous.replace(now) {
            self.intervals
                .push(now.saturating_sub(last).as_micros() as u64);
        }
        if let Some(p) = pipeline {
            self.pipeline.push(p.as_micros() as u64);
        }
        if let Some(q) = queue {
            self.queue.push(q.as_micros() as u64);
        }
    }
    fn write(&mut self, out: &mut impl Write, index: u8, status: &str) -> io::Result<()> {
        let t = self.case.tuning();
        let gaps = self.intervals.iter().filter(|&&i| i > 50_000).count();
        let start = self.sample_start().min(WARMUP + MEASURE);
        let sample = (WARMUP + MEASURE) - start;
        let fps = if status == "complete" && !sample.is_zero() {
            format!("{:.2}", self.frames as f64 / sample.as_secs_f64())
        } else {
            String::new()
        };
        write!(
            out,
            "{index},{status},{},{},{},{},{},{},{},{},{fps},{},{}",
            t.jitter_buffer,
            t.spike_buffer,
            t.gradual_release,
            t.preallocate_frames,
            self.case.socket(),
            self.nx,
            self.matched.map(|v| v.to_string()).unwrap_or_default(),
            self.frames,
            self.pipeline.len(),
            gaps
        )?;
        for v in [&mut self.pipeline, &mut self.queue, &mut self.intervals] {
            if v.is_empty() {
                write!(out, ",,")?;
                continue;
            }
            v.sort_unstable();
            let mean = v.iter().sum::<u64>() as f64 / v.len() as f64 / 1000.;
            let p99 = v[(99 * v.len() - 1) / 100] as f64 / 1000.;
            write!(out, ",{mean:.3},{p99:.3}")?;
        }
        let missing = self
            .loss
            .map(|(a, b)| b.saturating_sub(a).to_string())
            .unwrap_or_default();
        let active = self.case.active(self.preset).tuning();
        writeln!(
            out,
            ",{},{},{},{},{},{},{},{},{},{},{},{},{}",
            missing,
            self.profile.0,
            self.profile.1,
            self.profile.2,
            self.attempt,
            self.phase,
            self.failure,
            self.preset.label(),
            active.jitter_buffer,
            active.spike_buffer,
            active.gradual_release,
            start.as_secs_f64(),
            sample.as_secs_f64()
        )
    }
}

const HEADER:&str="run,status,jitter_smoothing,spike_protection,gradual_release,preallocate_frames,adaptive_socket,nx_expected,nx_matched,frames,rendered_fps,pipeline_samples,gaps_over_50ms,pipeline_mean_ms,pipeline_p99_ms,queue_mean_ms,queue_p99_ms,interval_mean_ms,interval_p99_ms,missing_frames,target_fps,profile_height,bitrate_kbps,attempt,phase,error,pacing_preset,jitter_active,spike_active,gradual_active,setup_and_warmup_s,measure_s";

#[test]
fn matrix_covers_each_allowed_combination_once() {
    for nx in [false, true] {
        let mut masks: Vec<_> = (0..Case::count(nx)).map(|i| Case::at(i, nx).0).collect();
        assert!(masks.windows(2).all(|w| (w[0] ^ w[1]).count_ones() == 1));
        masks.sort_unstable();
        assert_eq!(masks, (0..Case::count(nx)).collect::<Vec<_>>());
    }
}
#[test]
fn measurement_uses_fresh_frames_only_and_keeps_partial_results() {
    let mut r = Run::new(Case(31), true, &Profile::default());
    r.matched = Some(true);
    for ms in [0, 4999, 5000, 5020, 10000] {
        r.presented(
            Duration::from_millis(ms),
            Some(Duration::from_millis(40)),
            None,
        );
    }
    r.observe_loss(Duration::from_secs(5), 30);
    r.observe_loss(Duration::from_secs(9), 32);
    assert!(!r.finished(Duration::from_millis(9999)));
    assert!(r.finished(Duration::from_secs(10)));
    let mut buf = Vec::new();
    r.write(&mut buf, 1, "complete").unwrap();
    r.write(&mut buf, 2, "cancelled").unwrap();
    let csv = String::from_utf8(buf).unwrap();
    for row in csv.lines() {
        assert_eq!(row.split(',').count(), HEADER.split(',').count());
    }
    assert!(csv.contains(",2,0.40,2,0,40.000,40.000,,,20.000,20.000"));
    assert!(csv.contains(",2,,2,0,"));
}

#[test]
fn stale_default_cannot_launch_a_different_application() {
    let dir = std::env::temp_dir().join(format!("aria-test-default-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("default.json");
    let mut apps = vec![App {
        id: 1,
        name: "Game".into(),
        uuid: "abc".into(),
        server_order: 0,
    }];
    assert_eq!(saved_default(&path, &apps), None);
    artemis_settings::replace_file(&path, br#"[1,"Game","abc"]"#).unwrap();
    assert_eq!(saved_default(&path, &apps), Some(0));
    apps[0].uuid = "different".into();
    assert_eq!(saved_default(&path, &apps), None);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn errors_keep_codes_but_drop_server_text() {
    let mut r = Run::new(Case(0), false, &Profile::default());
    r.record_error(&artemis_host::Error::Host {
        code: 503,
        message: "sensitive,token".into(),
    });
    assert_eq!(r.failure, "Host rejected request (503)");
    r.failure.clear();
    r.record_error(&artemis_stream::Error::Start(-42));
    assert!(r.failure.contains("-42"));
}

#[test]
fn late_start_does_not_extend_the_case() {
    let mut r = Run::new(Case(0), false, &Profile::default());
    assert!(r.finished(Duration::from_secs(10)));
    assert!(!r.has_samples());
    for s in [8, 9, 10] {
        r.presented(Duration::from_secs(s), None, None);
    }
    let mut buf = Vec::new();
    r.write(&mut buf, 1, "complete").unwrap();
    let csv = String::from_utf8(buf).unwrap();
    assert!(csv.contains(",2,1.00,"));
    assert!(csv.trim().ends_with(",8,2"));
}

#[test]
fn pacing_matrix_covers_every_effective_case_once() {
    for nx in [false, true] {
        let factor = if nx { 2 } else { 1 };
        let full = Scope::Exhaustive.cases(nx);
        let distinct = Scope::Distinct.cases(nx);
        assert_eq!(full.len(), 64 * factor);
        assert_eq!(distinct.len(), 20 * factor);
        for (preset, case) in full {
            let active = case.active(preset);
            assert_eq!(
                distinct
                    .iter()
                    .filter(|(p, c)| *p == preset && c.0 == active.0)
                    .count(),
                1
            );
        }
        for preset in PacingPreset::ALL {
            let rows = Scope::Only(preset).cases(nx);
            assert_eq!(
                rows.len(),
                factor
                    * if preset == PacingPreset::Smooth {
                        14
                    } else {
                        2
                    }
            );
            assert!(rows
                .iter()
                .all(|(p, c)| *p == preset && (nx || !c.socket())));
        }
    }
}
#[test]
fn csv_distinguishes_requested_and_effective_timing() {
    let mut p = Profile::default();
    p.set_pacing_preset(PacingPreset::Balanced);
    let mut r = Run::new(Case(31), true, &p);
    let mut out = Vec::new();
    r.write(&mut out, 128, "cancelled").unwrap();
    let line = String::from_utf8(out).unwrap();
    assert!(line.starts_with("128,cancelled,true,true,true,true,true,"));
    assert!(line.contains(",Balanced,false,false,false,"));
}
