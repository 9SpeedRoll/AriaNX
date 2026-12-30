//! A synthetic 60 FPS stream with one hitch of each cause. The live HUD and
//! the saved recordings are tested and drawn from the same pictures.
use artemis_benchmark::{Arrived, Cause, LinkSample, LINK_COLUMNS};

pub(crate) const FIRST: i64 = 5000;
const PERIOD: i64 = 16_667;
/// The network receiver counts from another moment than playback does.
const TRANSPORT: i64 = 70_000_000;

#[derive(Default)]
pub(crate) struct Scene {
    /// Picture number, assembled, decoded, selected and presented.
    pub shown: Vec<[i64; 5]>,
    /// Every received picture with its first packet.
    pub received: Vec<(i64, Arrived)>,
    pub links: Vec<LinkSample>,
}

/// Each hitch follows the picture due at that many milliseconds. A wait is a
/// loading screen that sends nothing for a second.
pub(crate) fn scene(seconds: i64, hitches: &[(i64, Cause)]) -> Scene {
    let mut s = Scene::default();
    let (mut number, mut resume, mut ready, mut at) = (FIRST, 0, 0, 0);
    let mut ping = Vec::new();
    let (mut repaired, mut missing) = (Vec::new(), Vec::new());
    for slot in 60..seconds * 60 {
        let due = slot * PERIOD;
        let event = hitches
            .iter()
            .find(|h| (0..PERIOD).contains(&(due - h.0 * 1000)))
            .map(|h| h.1);
        if due < resume {
            continue;
        }
        let noise = slot * 7919 % 1400;
        let (mut host, mut transit, mut local) = (3200, 2000, 7600 + noise);
        match event {
            Some(Cause::Processing) => local += 26_000,
            Some(Cause::Waiting) => {
                resume = due + 1_000_000;
                continue;
            }
            Some(Cause::Network) => {
                transit += 58_000;
                ping.push(due);
                repaired.push(due + 60_000);
            }
            Some(Cause::Host) => host += 47_000,
            // Both skip six pictures. Only one has the lost packets to match.
            Some(Cause::Loss | Cause::Unknown) => {
                if event == Some(Cause::Loss) {
                    missing.push(due);
                }
                resume = due + 6 * PERIOD;
                number += 6;
                continue;
            }
            None => (),
        }
        ready = (due + host + transit).max(ready + 900);
        at = (ready + local).max(at + 6000);
        s.received.push((
            ready + TRANSPORT - 700,
            Arrived {
                number,
                ready_us: ready + TRANSPORT,
                rtp: ((due - 1000) * 9 / 100) as u32,
                host_us: host,
                repaired: event == Some(Cause::Network),
            },
        ));
        s.shown.push([number, ready, ready + 3300, at - 450, at]);
        number += 1;
    }
    for tick in 4..seconds * 4 {
        let at_us = tick * 250_000;
        let during = |events: &[i64]| {
            let hits = events
                .iter()
                .filter(|t| (0..250_000).contains(&(at_us - **t)));
            hits.count() as i64
        };
        let raised = ping.iter().any(|t| (0..700_000).contains(&(at_us - t)));
        s.links.push(LinkSample {
            at_us,
            span_us: 250_000,
            repaired: 3 * during(&repaired),
            missing: 9 * during(&missing),
            lost: 3 * during(&repaired) + 9 * during(&missing),
            ping_ms: if raised { 38 } else { 4 },
            ping_variance_ms: if raised { 17 } else { 1 },
        });
    }
    s
}

impl Scene {
    /// The tables of a recording. `current` is false for a file from before
    /// packet counts and ping were kept.
    pub fn tables(&self, current: bool) -> serde_json::Map<String, serde_json::Value> {
        let presented: Vec<_> = self
            .shown
            .iter()
            .map(|[n, a, d, s, p]| [*n, *a, *d, *s, *p, 0, 0, 0, 0])
            .collect();
        let network: Vec<_> = self
            .received
            .iter()
            .map(|(first, a)| {
                let row = [a.number, i64::from(a.rtp), a.host_us, *first, a.ready_us];
                let repaired = i64::from(a.repaired) * 3;
                [
                    row[0], row[1], row[2], row[3], row[4], a.ready_us, 18, repaired, 0,
                ]
            })
            .collect();
        let serde_json::Value::Object(mut tables) = serde_json::json!({
            "route_sample": "Direct USB",
            "presented_columns": ["frame", "assembled_us", "decoded_us", "selected_us", "presented_us"],
            "network_columns": ["frame", "rtp_timestamp", "host_latency_us", "first_packet_us",
                "last_packet_us", "assembled_us", "data_packets", "repaired_packets", "fec_recovery_us"],
            "presented_dropped_rows": 0,
            "presented": presented,
            "network_frames": network,
        }) else {
            unreachable!()
        };
        if current {
            let rows: Vec<_> = self.links.iter().map(|l| l.row()).collect();
            tables.insert("link_columns".into(), LINK_COLUMNS.to_vec().into());
            tables.insert("link_samples".into(), serde_json::json!(rows));
        }
        tables
    }
}
