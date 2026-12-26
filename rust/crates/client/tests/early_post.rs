//! Compare 4, one real Switch FrameQueue per profile and wait model.
//! Set ARTEMIS_EARLY_TRACES to a path list of Compare 4 captures for the ignored replay.
#![cfg(not(target_os = "horizon"))]
use artemis_benchmark::Distribution;
use artemis_video::pacing::{Arrival, FrameQueue, FrameTiming, Pacing};
use serde_json::Value;
use std::{collections::HashMap, time::Duration};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Wait {
    Off,
    Partial,
    Full,
}

#[derive(Clone, Copy)]
struct Picture {
    id: u64,
    handoff: u64,
    done: u64,
    rtp: Option<u32>,
}

struct Slot {
    recorded: usize,
    selected: u64,
    returned: u64,
    fence: u64,
    present: u64,
    steady: bool,
    stall: bool,
}

impl Slot {
    fn advance(&self, wait: Wait, previous: u64) -> u64 {
        let budget = self.returned - self.present - self.selected;
        match wait {
            Wait::Off => 0,
            // The interval before selection can include some or all of
            // the total recorded fence. Allow 1 us of timestamp rounding.
            Wait::Partial => self.fence.saturating_sub(self.selected - previous + 1),
            Wait::Full => self.fence,
        }
        .min(budget)
    }
}

struct Trace {
    mode: Pacing,
    pictures: Vec<Picture>,
    slots: Vec<Slot>,
}

fn column(data: &Value, table: &str, name: &str) -> usize {
    data[table]
        .as_array()
        .unwrap()
        .iter()
        .position(|x| x == name)
        .unwrap()
}

fn trace(data: &Value, run: &Value) -> Trace {
    assert_eq!(run["report"]["profile"]["fps"], 60);
    let mode = match run["preset"].as_str().unwrap() {
        "Low Latency" => Pacing::LowLatency,
        "Balanced" => Pacing::Balanced,
        "Smooth" => Pacing::Adaptive,
        other => panic!("unexpected profile {other}"),
    };
    let mut network = HashMap::new();
    if let Some(rows) = run["network_frames"].as_array() {
        let [id, rtp, assembled] = ["frame", "rtp_timestamp", "assembled_us"]
            .map(|key| column(data, "network_columns", key));
        for row in rows {
            network.insert(
                row[id].as_u64().unwrap(),
                (
                    u32::try_from(row[rtp].as_u64().unwrap()).unwrap(),
                    row[assembled].as_u64().unwrap(),
                ),
            );
        }
    }
    let [id, submitted, done] =
        ["frame", "submitted_us", "decoded_us"].map(|key| column(data, "decoded_columns", key));
    let mut pictures = Vec::new();
    let mut indices = HashMap::new();
    for row in run["decoded"].as_array().unwrap() {
        let id = row[id].as_u64().unwrap();
        let handoff = row[submitted].as_u64().unwrap();
        let done = row[done].as_u64().unwrap();
        assert!(handoff > 0 && done >= handoff);
        assert!(indices.insert(id, pictures.len()).is_none());
        pictures.push(Picture {
            id,
            handoff,
            done,
            rtp: network.get(&id).map(|n| n.0),
        });
    }
    assert!(pictures.windows(2).all(|p| p[0].done <= p[1].done));
    let [id, handoff, done, select, end, fence, present, menu] = [
        "frame",
        "assembled_us",
        "decoded_us",
        "selected_us",
        "presented_us",
        "fence_us",
        "present_us",
        "menu_open",
    ]
    .map(|key| column(data, "presented_columns", key));
    let mut slots: Vec<Slot> = Vec::new();
    for row in run["presented"].as_array().unwrap() {
        assert_eq!(row[menu], 0, "menu capture");
        let number = row[id].as_u64().unwrap();
        let Some(&recorded) = indices.get(&number) else {
            // Warmup can have left presented pictures ahead of the decoded log.
            assert!(slots.is_empty() && number < pictures[0].id);
            continue;
        };
        let p = pictures[recorded];
        let selected = row[select].as_u64().unwrap();
        let returned = row[end].as_u64().unwrap();
        assert_eq!(row[handoff], p.handoff);
        assert_eq!(row[done], p.done);
        assert!(selected >= p.done && returned >= selected + row[present].as_u64().unwrap());
        let mut steady = false;
        let mut stall = false;
        if let Some(prev) = slots.last() {
            assert!(recorded > prev.recorded && selected >= prev.returned);
            stall = returned - prev.returned > 25000;
            let a = pictures[prev.recorded];
            steady = !stall
                && recorded == prev.recorded + 1
                && number == a.id + 1
                && network.get(&a.id).zip(network.get(&number)).is_some_and(
                    |(&(t, u), &(next, v))| {
                        (1440..=1566).contains(&next.wrapping_sub(t)) && v >= u && v - u <= 25000
                    },
                );
        }
        slots.push(Slot {
            recorded,
            selected,
            returned,
            fence: row[fence].as_u64().unwrap(),
            present: row[present].as_u64().unwrap(),
            steady,
            stall,
        });
    }
    assert!(slots.len() > 1);
    Trace {
        mode,
        pictures,
        slots,
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Sample {
    held: usize,
    age: u64,
    gap: Option<u64>,
    extra: usize,
}

impl Trace {
    fn replay(&self, wait: Option<Wait>, guard: u64) -> Vec<Sample> {
        // Same configuration as Owner::frame_queue at Switch 60/60. Traced
        // decodes already reached the owner, so do not drop worker batches twice.
        let mut q = FrameQueue::new(3, 60, self.mode)
            .with_adaptive_reserve(true)
            .with_empty_reserve(true)
            .with_steady_low_latency(true);
        let mut cursor = 0;
        let mut held = self.slots[0].recorded;
        let mut last = self.slots[0].returned;
        let mut samples = Vec::new();
        let us = Duration::from_micros;
        for (i, s) in self.slots.iter().enumerate() {
            let mut extra = 0;
            let picked = if let Some(w) = wait {
                let mut drain = |q: &mut FrameQueue<usize>, until| {
                    let start = cursor;
                    while let Some(p) = self.pictures.get(cursor).filter(|p| p.done <= until) {
                        q.push_stamped(
                            cursor,
                            us(p.done),
                            Some(FrameTiming {
                                network_complete: us(p.handoff),
                                decode_done: us(p.done),
                            }),
                            Arrival::Unknown,
                            p.rtp,
                        );
                        cursor += 1;
                    }
                    cursor - start
                };
                drain(&mut q, s.selected);
                let advance = if i > 0 && q.depth() > 0 {
                    s.advance(w, self.slots[i - 1].returned)
                } else {
                    0
                };
                let poll = s.selected + advance;
                extra = drain(&mut q, poll.saturating_sub(guard));
                // Age caps run at the later poll even without a new decode.
                // Draw once. An intentional hold cannot become a fresh picture.
                q.draw(us(poll), None).map(|(id, _)| id)
            } else {
                Some(s.recorded)
            };
            if i == 0 {
                // Do not score a first gap from an unknown preceding return.
                if let Some(id) = picked {
                    held = id;
                }
                continue;
            }
            let gap = picked.filter(|&id| id > held).map(|id| {
                held = id;
                let elapsed = s.returned - last;
                last = s.returned;
                elapsed
            });
            let picture = self.pictures[held];
            assert!(picture.done <= s.returned);
            samples.push(Sample {
                held,
                age: s.returned - picture.handoff,
                gap,
                extra,
            });
        }
        samples
    }
}

fn stats(values: impl Iterator<Item = u64>) -> String {
    let mut values = values.peekable();
    if values.peek().is_none() {
        return "-".to_owned();
    }
    let d = Distribution::summarize(values.map(|x| x as f64 / 1000.));
    format!("{:.3}/{:.3}", d.mean, d.p99)
}

fn slot(recorded: usize, selected: u64, returned: u64, fence: u64) -> Slot {
    Slot {
        recorded,
        selected,
        returned,
        fence,
        present: 200,
        steady: false,
        stall: false,
    }
}

#[test]
fn wait_cannot_spend_time_already_elapsed_or_inside_present() {
    let s = slot(1, 20_000, 23_000, 5_000);
    assert_eq!(s.advance(Wait::Off, 19_000), 0);
    assert_eq!(s.advance(Wait::Partial, 15_000), 0);
    assert_eq!(s.advance(Wait::Partial, 16_000), 999);
    assert_eq!(s.advance(Wait::Full, 19_000), 2_800);
}

#[test]
fn late_decode_respects_policy_and_a_repeat_extends_the_next_gap() {
    let mut t = Trace {
        mode: Pacing::LowLatency,
        pictures: [1_000, 11_000, 24_000, 55_000]
            .into_iter()
            .enumerate()
            .map(|(id, handoff)| Picture {
                id: id as u64,
                handoff,
                done: handoff + 1_000,
                rtp: None,
            })
            .collect(),
        slots: vec![
            slot(0, 5_000, 10_000, 0),
            slot(1, 20_000, 38_000, 16_500),
            slot(2, 39_000, 50_000, 0),
            slot(3, 57_000, 65_000, 0),
        ],
    };
    let off = t.replay(Some(Wait::Off), 250);
    assert_eq!(off, t.replay(None, 250));
    let partial = t.replay(Some(Wait::Partial), 250);
    assert_eq!(partial[0].extra, 1);
    assert_eq!(partial[0].held, 1);
    let full = t.replay(Some(Wait::Full), 250);
    assert_eq!(full[0].held, 2);
    assert_eq!(full[1].held, 2);
    assert_eq!(full[1].gap, None);
    assert_eq!(full[2].gap, Some(27_000));
    assert_eq!(t.replay(Some(Wait::Full), 12_000), off);
    t.mode = Pacing::Balanced;
    let balanced = t.replay(Some(Wait::Full), 250);
    assert_eq!(balanced[0].extra, 1);
    assert_eq!(balanced[0].held, 1);
}

#[test]
#[ignore = "set ARTEMIS_EARLY_TRACES to a path list of Compare 4 captures"]
fn compare_early_post() {
    let paths = std::env::var_os("ARTEMIS_EARLY_TRACES").unwrap();
    let guard = std::env::var("ARTEMIS_PUBLISH_US").map_or(250, |s| s.parse().unwrap());
    println!("CAP,file,profile,window,wait,slots,fresh,extra_polls,changed,age,held_age,gap,hitches,added,removed");
    for path in std::env::split_paths(&paths) {
        let data: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let name = path.file_stem().unwrap().to_str().unwrap();
        for run in data["runs"].as_array().unwrap() {
            let preset = run["preset"].as_str().unwrap();
            if preset == "Extreme" {
                continue;
            }
            let t = trace(&data, run);
            let control = t.replay(Some(Wait::Off), guard);
            for (label, w) in [
                ("recorded", None),
                ("off", Some(Wait::Off)),
                ("partial", Some(Wait::Partial)),
                ("full", Some(Wait::Full)),
            ] {
                let replay = t.replay(w, guard);
                for group in ["all", "steady", "stalls"] {
                    let rows: Vec<_> = replay
                        .iter()
                        .zip(&control)
                        .zip(&t.slots[1..])
                        .filter(|(_, slot)| match group {
                            "steady" => slot.steady,
                            "stalls" => slot.stall,
                            _ => true,
                        })
                        .map(|(pair, _)| pair)
                        .collect();
                    if rows.is_empty() {
                        continue;
                    }
                    let hitch = |p: &Sample| p.gap.is_some_and(|g| g > 25000);
                    println!(
                        "CAP,{name},{preset},{group},{label},{},{},{},{},{},{},{},{},{},{}",
                        rows.len(),
                        rows.iter().filter(|(p, _)| p.gap.is_some()).count(),
                        rows.iter().filter(|(p, _)| p.extra > 0).count(),
                        rows.iter().filter(|(p, b)| p.held != b.held).count(),
                        stats(
                            rows.iter()
                                .filter(|(p, _)| p.gap.is_some())
                                .map(|(p, _)| p.age)
                        ),
                        stats(rows.iter().map(|(p, _)| p.age)),
                        stats(rows.iter().filter_map(|(p, _)| p.gap)),
                        rows.iter().filter(|(p, _)| hitch(p)).count(),
                        rows.iter().filter(|(p, b)| hitch(p) && !hitch(b)).count(),
                        rows.iter().filter(|(p, b)| !hitch(p) && hitch(b)).count()
                    );
                }
            }
        }
    }
}
