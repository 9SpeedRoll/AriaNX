//! Windows event replay. No decoder, driver or optical timing is emulated.
#![allow(dead_code)]
extern crate self as artemis_video;
extern crate self as controls;
#[path = "../dist/usb-phase-3-4/steering.rs"]
mod steering;
extern crate self as butterpollo_config;
extern crate self as rubylight_protocol;
pub mod pacing {
    pub enum Pacing {
        Extreme,
        LowLatency,
    }
}
#[path = "switch-gpu-arrival.rs"]
mod arrival;
#[path = "switch-gpu-feedback.rs"]
mod feedback;
#[path = "../rust/crates/client/src/phase.rs"]
mod phase;
#[path = "../dist/phase-wire/nightjar/protocol/core/src/phase_lock.rs"]
mod phase_lock;
#[path = "../dist/phase-wire/rubylight/rust/core/media-policy/src/phase_sync.rs"]
mod phase_sync;
pub use arrival::config;
use feedback::Observer;
use phase_sync::PhaseSync;
use std::{
    collections::VecDeque,
    io::{self, Write},
    time::{Duration, Instant},
};
const T: i64 = 16_666_667;
const MS: i64 = 1_000_000;
const START: i64 = 2000 * MS;
const N: usize = 1800;
const HITCH: i64 = 25 * MS;
const CONTROL: i64 = 100 * MS;
fn ms(x: i64) -> f64 {
    x as f64 / MS as f64
}
fn nanos(x: i64) -> Duration {
    Duration::from_nanos(x as u64)
}
fn quant(x: &[i64], p: f64) -> i64 {
    let t = (x.len() - 1) as f64 * p;
    let j = t as usize;
    x[j] + ((x[(j + 1).min(x.len() - 1)] - x[j]) as f64 * t.fract()).round() as i64
}
fn middle(mut xs: Vec<i64>) -> i64 {
    xs.sort_unstable();
    quant(&xs, 0.5)
}
#[derive(Clone, Copy)]
struct Raw {
    h: i64,
    w: i64,
    cost: i64,
    r: i64,
}
struct Config {
    rate: u32,
    phase: i64,
    queued: i64,
    scenario: String,
}
#[derive(Clone, Copy)]
struct Frame {
    id: usize,
    h: i64,
    w: i64,
    d: i64,
    r: i64,
    source: i64,
    full: i32,
    stable: i32,
}
#[derive(Clone, Copy, PartialEq, Debug)]
struct Out {
    id: usize,
    h: i64,
    d: i64,
    r: i64,
    src: i64,
    p: i64,
    g: i64,
    slot: i64,
    gap: i64,
}
struct Trial {
    out: Vec<Out>,
    sent: usize,
    released: usize,
    start: usize,
    shift: i64,
    aside: usize,
    max_delay: i64,
    slips: i64,
    first_slot: i64,
}
fn keep(old: Frame, new: Frame, s: i64) -> bool {
    let age = s - old.h;
    let wait = s - new.d;
    let stale = age > 18 * MS;
    !(age > 24 * MS
        || (stale && new.stable >= 120)
        || (new.full >= 4
            && new.h - old.h >= 4 * MS
            && (wait >= 5 * MS || (stale && new.full >= 12 && wait >= 4 * MS))))
}
fn run(raw: &[Raw], cfg: &Config, mode: u8) -> Trial {
    let mut host = PhaseSync::default();
    let mut observer = Observer::new(mode);
    let mut device = steering::Steering::new();
    let mut shown = Vec::with_capacity(N);
    let mut arrival = arrival::Arrival::new(cfg.rate);
    let scenario = cfg.scenario.as_str();
    let discrete = scenario != "grid120" && scenario != "grid";
    observer.set_rate(if !discrete && cfg.rate > 60 {
        144
    } else {
        cfg.rate
    });
    let pacer = scenario == "arrival" || scenario == "arrival_strict";
    let start_clock = Instant::now();
    let fast = nanos(T);
    let src = Some(Duration::from_secs_f64(1. / cfg.rate as f64));
    let mut mail: VecDeque<(i64, [u8; 16])> = VecDeque::new();
    let mut ready = Vec::<Frame>::with_capacity(N);
    let mut first = 0;
    let shift_r = middle(raw[..60].iter().map(|z| z.h - z.r).collect());
    // This offset only puts the capture event before the measured handoff.
    // Absolute source-to-GPU time is unknown. Use paired differences.
    let origin = START + shift_r - 12 * MS;
    let time_h = |i: usize| {
        if pacer {
            raw[i].h - raw[i].r + i as i64 * T
        } else {
            raw[i].h
        }
    };
    let base = START
        + middle(
            (0..60)
                .map(|i| time_h(i) + raw[i].w + raw[i].cost - i as i64 * T)
                .collect(),
        );
    let mut slot = base + cfg.phase + cfg.queued * T;
    let mut finished = slot - T + 3_500_000;
    let mut tick = 0;
    let mut next_sample = 0;
    let mut shift = 0;
    let mut prev_h = 0;
    let mut prev_d = 0;
    let mut last = 0;
    let mut cap = origin;
    let mut lo = 0;
    let mut hi = 0;
    let mut error = 0;
    let mut full = 0;
    let mut stable = 0;
    let mut last_r = 0;
    let mut trial = Trial {
        out: Vec::with_capacity(N),
        sent: 0,
        released: 0,
        start: N,
        shift: 0,
        aside: 0,
        max_delay: 0,
        slips: 0,
        first_slot: slot,
    };
    let lag = if scenario == "slow" { 500_000 } else { 100_000 };
    let late = match scenario {
        "strict" | "arrival_strict" => 0,
        "four" => 4 * MS,
        _ => T - 1,
    };
    while first < N {
        let i = ready.len();
        let due = finished.max(tick);
        let selection = if first < i {
            due.max(ready[first].d + lag)
        } else {
            i64::MAX
        };
        // The host can alter only pictures captured after a delivered report.
        if i < N && cap <= selection {
            let now = start_clock + nanos(cap);
            while mail.front().is_some_and(|x| x.0 <= cap) {
                let (when, bytes) = mail.pop_front().unwrap();
                host.on_payload(start_clock + nanos(when), &bytes);
            }
            if discrete {
                host.set_source(src, src, fast)
            } else {
                host.set_grid_source(src, src, fast)
            }
            let change = host.interval(now, fast);
            trial.aside += usize::from(host.standing_aside());
            let period = change.unwrap_or(fast).as_nanos() as i64;
            let r = cap - origin;
            let source = if pacer {
                cap - arrival.source_age_ns()
            } else {
                cap
            };
            let extra = match scenario {
                "drift" => i as i64 * 500,
                "reverse" => -(i as i64) * 500,
                "stall" if (720..725).contains(&i) => (80 * MS - (i as i64 - 720) * T).max(0),
                _ => 0,
            };
            let h = (START + time_h(i) + shift + extra).max(prev_h + 1);
            assert!(h > cap, "negative delivery");
            let w = (h + raw[i].w).max(prev_d);
            let d = w + raw[i].cost;
            let delta = r - last_r;
            full = if i > 0 && (T - 500_000..=T + 500_000).contains(&delta) {
                full + 1
            } else {
                0
            };
            if i > 0 && (T - 333_333..=T + 333_333).contains(&delta) {
                error += h - prev_h - delta;
                lo = lo.min(error);
                hi = hi.max(error);
                stable = if hi - lo <= 3 * MS { stable + 1 } else { 0 };
            } else {
                stable = 0
            }
            if stable == 0 {
                lo = 0;
                hi = 0;
                error = 0;
            }
            ready.push(Frame {
                id: i,
                h,
                w,
                d,
                r,
                source,
                full,
                stable,
            });
            prev_d = d;
            prev_h = h;
            last_r = r;
            if i + 1 < N {
                let advance = if pacer {
                    arrival.set_locked(change.is_some());
                    arrival.next(period)
                } else {
                    period
                };
                if advance != T && (advance - T).abs() > 100 && change.is_some() {
                    trial.start = trial.start.min(i + 1);
                }
                shift += advance - T;
                cap = if pacer {
                    cap + advance
                } else {
                    (origin + raw[i + 1].r + shift).max(cap + 1)
                };
            }
            continue;
        }
        assert!(selection != i64::MAX);
        let s = selection;
        let a = ready[first];
        let mut end = first + 1;
        while end < i && ready[end].d + lag <= s {
            end += 1;
        }
        let chosen = if end - first == 2 && keep(a, ready[first + 1], s) {
            first
        } else {
            end - 1
        };
        let z = ready[chosen];
        first = chosen + 1;
        // Low scheduler approximation from switch-recovery-frontier.mjs.
        let prep = s.min(tick.max(z.w));
        tick = if a.d + lag > due || tick == 0 || s - tick >= T {
            s + T
        } else {
            tick + T
        };
        tick = (tick - (prep - z.d - 5 * MS).clamp(0, 4 * MS)).max(s + 3 * T / 4);
        let submit = s + 100_000;
        while submit > slot + late {
            slot += T;
            trial.slips += 1;
        }
        let g = slot.max(submit);
        let p = s + 320_000;
        finished = g + 3_500_000;
        let gap = if last == 0 { 0 } else { p - last };
        trial.out.push(Out {
            id: z.id,
            h: z.h,
            d: z.d,
            r: z.r,
            src: z.source,
            p,
            g,
            slot,
            gap,
        });
        last = p;
        slot += T;
        let stamp = if s >= next_sample {
            next_sample = s + 100 * MS;
            g
        } else {
            0
        };
        let acquire = (s - z.d - 600_000).max(0) / 1000;
        let rtp = ((z.r * 9 + 50000) / 100000) as u32;
        let command = if mode == 4 {
            // Samples are consumed only after retirement. Use the lower end
            // of a synthetic ±25 us calibration bracket every second.
            let id = z.id as i64 + 1;
            shown.push([
                id,
                z.h / 1000,
                z.d / 1000,
                s / 1000,
                p / 1000,
                acquire,
                0,
                0,
                0,
            ]);
            let mut row = [0; 20];
            row[0] = shown.len() as i64;
            row[1] = id;
            row[2] = 1;
            row[8] = submit * 192 / 10_000;
            row[13] = finished * 192 / 10_000;
            if stamp > 0 {
                row[14] = g * 6144 / 10_000;
                row[15] = row[14] + 2_060_000;
            }
            if shown.len() % 60 == 1 {
                row[16] = row[13] - 480;
                row[17] = row[13] * 32;
                row[18] = row[13] + 480;
            }
            device.observe(&shown, &row).map(|m| match m {
                phase::Message::Release => phase_lock::Report::RELEASE.encode(),
                phase::Message::Report {
                    samples,
                    lead_ns,
                    spread_ns,
                } => phase_lock::Report {
                    frames: samples,
                    period_ns: T as u32,
                    lead_ns,
                    spread_ns,
                }
                .encode(),
            })
        } else {
            observer.frame(z.d, s, rtp, acquire as u64, stamp, z.id as i64)
        };
        if let Some(bytes) = command {
            let release = bytes == phase_lock::Report::RELEASE.encode();
            if release {
                trial.released += 1;
            } else {
                trial.sent += 1;
            }
            let retired = if mode == 1 { p } else { finished };
            let when = (retired / CONTROL + 1) * CONTROL
                + if scenario == "slow" { 100 * MS } else { 5 * MS };
            trial.max_delay = trial.max_delay.max(when - retired);
            // Latest-only periodic mailbox, one outstanding slot per control tick.
            if mail.back().is_some_and(|m| m.0 == when) {
                mail.pop_back();
            }
            if scenario != "mute" && !(scenario == "expire" && z.id >= 600) {
                mail.push_back((when, bytes));
            }
        }
    }
    trial.shift = shift;
    trial
}

fn stats(mut v: Vec<i64>) -> String {
    v.sort_unstable();
    format!(
        "{:.5},{:.5},{:.5},{:.5}",
        ms(v.iter().sum::<i64>() / v.len() as i64),
        ms(quant(&v, 0.5)),
        ms(quant(&v, 0.99)),
        ms(*v.last().unwrap())
    )
}
fn previous<'a>(trial: &'a Trial, i: &mut usize, t: i64) -> &'a Out {
    while *i + 1 < trial.out.len() && trial.out[*i + 1].slot <= t {
        *i += 1
    }
    &trial.out[*i]
}
fn score(base: &Trial, test: &Trial, rate: u32, use_pacer: bool) -> String {
    let a = &base.out;
    let b = &test.out;
    let mut old = vec![0; N];
    let mut new = vec![0; N];
    let mut old_slot = vec![0; N];
    for z in a {
        old[z.id] = z.gap;
        old_slot[z.id] = z.slot;
    }
    for z in b {
        new[z.id] = z.gap;
    }
    let mut oi = 0;
    let mut ni = 0;
    let mut benefit = Vec::new();
    let mut last5 = 0;
    let mut before = 0;
    let mut worse = 0;
    let mut earlier = 0;
    let mut quantized = [0_i64; 8];
    let mut start = N;
    let mut run = 0;
    let mut longest = 0;
    let mut slip = 0;
    let period = 1_000_000_000 / rate as i64;
    // Sample the same nominal GPU slots even if a picture was omitted or repeated.
    // Source picture age differences cancel the unknown absolute capture epoch.
    for k in 0..N {
        let t = base.first_slot + T * k as i64;
        let x = previous(base, &mut oi, t);
        let y = previous(test, &mut ni, t);
        let gain = y.src - x.src;
        if gain != 0 || x.id != y.id {
            start = start.min(x.id.min(y.id));
        }
        benefit.push(gain);
        if k >= N - 300 {
            last5 += gain;
        }
        if gain < -500_000 {
            worse += 1;
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
        if y.id < x.id {
            before += 1;
        } else if y.id > x.id {
            earlier += 1;
        }
        if y.slot < t && x.slot == t {
            slip += 1;
        }
        for (j, c) in quantized.iter_mut().enumerate() {
            let offset = period * j as i64 / 8;
            *c += if use_pacer {
                gain
            } else {
                ((y.src + offset).div_euclid(period) - (x.src + offset).div_euclid(period)) * period
            };
        }
    }
    let good = benefit.iter().filter(|&&x| x > 500_000).count();
    let extra = |i: usize| new[i] > HITCH && old[i] <= HITCH;
    let soon = (0..N)
        .filter(|&i| extra(i) && i >= start && i < start + 60)
        .count();
    let extra_n = (0..N).filter(|&i| extra(i)).count();
    let removed = (0..N)
        .filter(|&i| old[i] > HITCH && new[i] <= HITCH)
        .count();
    let avg = benefit.iter().sum::<i64>() / N as i64;
    let hitches = b.iter().filter(|x| x.gap > HITCH).count();
    let skipped = N - b.len();
    let later = b
        .iter()
        .filter(|z| old_slot[z.id] > 0 && z.slot > old_slot[z.id])
        .count();
    let onetime = b
        .iter()
        .filter(|z| z.id >= start && z.id < start + 60)
        .map(|z| z.gap)
        .max()
        .unwrap_or(0);
    let slot_gap = b.windows(2).filter(|z| z[1].g - z[0].g > HITCH).count();
    let src_gain = ms(avg);
    let qmin = ms(*quantized.iter().min().unwrap() / N as i64);
    let qmax = ms(*quantized.iter().max().unwrap() / N as i64);
    let gain_end = ms(last5 / 300);
    let means = |f: fn(&Out) -> i64| stats(b.iter().map(f).collect());
    let mut text = vec![
        means(|z| z.p - z.h),
        means(|z| z.g - z.h),
        stats(b[1..].iter().map(|z| z.gap).collect()),
        stats(b.windows(2).map(|w| w[1].g - w[0].g).collect()),
    ];
    let counts = [
        hitches,
        skipped,
        soon,
        extra_n - soon,
        removed,
        slot_gap,
        slip,
        before,
        earlier,
        later,
        good,
        worse,
        longest,
        test.sent,
        test.released,
        test.aside,
        test.slips as usize,
        start,
    ];
    text.extend(counts.iter().map(|n| n.to_string()));
    text.push(format!(
        "{src_gain:.5},{qmin:.5},{qmax:.5},{gain_end:.5},{:.5},{:.5},{:.5}",
        ms(test.shift - base.shift),
        ms(onetime),
        ms(test.max_delay)
    ));
    text.join(",")
}
fn main() {
    assert_eq!(phase_sync::REPORT_MESSAGE_TYPE, 0x5530);
    let args: Vec<_> = std::env::args().collect();
    let scenario = args.get(1).map_or("ideal", String::as_str);
    let mut traces = Vec::<(i64, Vec<Raw>)>::new();
    for line in io::stdin().lines() {
        let row: Vec<i64> = line
            .unwrap()
            .split_ascii_whitespace()
            .map(|z| z.parse().unwrap())
            .collect();
        if row.is_empty() {
            continue;
        }
        if traces.last().is_none_or(|z| z.0 != row[0]) {
            traces.push((row[0], Vec::new()));
        }
        traces.last_mut().unwrap().1.push(Raw {
            h: row[2] * 1000,
            w: row[3] * 1000,
            cost: row[4] * 1000,
            r: row[5] * 1_000_000 / 90,
        });
    }
    assert_eq!(traces.len(), 8);
    let mut writer = io::BufWriter::new(io::stdout().lock());
    let headers = ["age", "gpuAge", "gap", "gpuGap"]
        .map(|a| {
            ["Mean", "Med", "P99", "Max"]
                .map(|b| format!("{a}{b}"))
                .join(",")
        })
        .join(",");
    writeln!(writer,"case,trace,fps,queued,phase,mode,{headers},hitches,skips,activationNew,laterNew,removed,gpuHitches,newEmpty,olderID,newerID,laterSlot,better,worse,longestWorse,reports,releases,aside,slips,start,gain,qmin,qmax,last5,move,maxActivation,maxDelay").unwrap();
    let mut phases = (0..=33).map(|k| k * MS / 2).collect::<Vec<i64>>();
    phases.push(T - 1);
    for (key, raw) in &traces {
        assert_eq!(raw.len(), N);
        for rate in [60, 120, 144] {
            if scenario == "grid120" && rate != 120 {
                continue;
            }
            for queued in 0..=1 {
                for &phase in &phases {
                    let cfg = Config {
                        rate,
                        phase,
                        queued,
                        scenario: scenario.into(),
                    };
                    let off = run(raw, &cfg, 0);
                    for mode in 0..=4 {
                        if !matches!(scenario, "ideal" | "arrival") && (1..=3).contains(&mode) {
                            continue;
                        }
                        let trial = if mode == 0 {
                            None
                        } else {
                            Some(run(raw, &cfg, mode))
                        };
                        let result = trial.as_ref().unwrap_or(&off);
                        if rate == 60 || scenario == "mute" || result.sent == 0 {
                            assert!(off.out == result.out, "null control failed");
                        }
                        writeln!(
                            writer,
                            "{scenario},{key},{rate},{queued},{:.6},{mode},{}",
                            ms(phase),
                            score(&off, result, rate, scenario.starts_with("arrival"))
                        )
                        .unwrap();
                    }
                }
            }
        }
    }
}
