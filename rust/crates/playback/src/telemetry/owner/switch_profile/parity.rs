//! Freeze the pre-refactor scheduler (0302fda0), including empty polls and late bursts.
use super::*;

#[test]
fn switch_profile_replay_parity() {
    let mut totals = Vec::new();
    let mut trace = std::env::var_os("ARTEMIS_PARITY_OUT").map(|path| (path, Vec::new()));
    for mode in [
        Pacing::Extreme,
        Pacing::LowLatency,
        Pacing::Balanced,
        Pacing::Adaptive,
    ] {
        let mut signature = 0u64;
        let mut counts = [0u64; 5];
        for (fps, hz) in [
            (24, 60),
            (30, 60),
            (60, 60),
            (60, 120),
            (90, 120),
            (120, 144),
            (144, 60),
            (144, 144),
        ] {
            let (_tx, rx) = crate::switch_channel(3).unwrap();
            let mut owner = Owner::new(&rx);
            owner.pacing = mode;
            owner.period = Duration::from_secs_f64(1. / hz as f64);
            let mut config = Config::new(artemis_decoder::Format::H264, 1280, 720);
            config.fps = fps;
            config.queue_depth = 3;
            owner.begin(1, config);
            let mut q = FrameQueue::new(3, fps, mode).with_adaptive_reserve(true);
            let mut id = 0u64;
            let platform = Platform::Switch;
            for tick in 0..2000u64 {
                let now = us(1000 * tick);
                // Periodic decode stalls, followed by bursts of ready frames.
                while id * 1_000_000 / fps as u64 + (id * 7919) % 6400 <= tick * 1000
                    && tick % 379 >= 44
                {
                    q.push(
                        id,
                        now,
                        Some(FrameTiming {
                            network_complete: now - us(2000),
                            decode_done: now,
                        }),
                    );
                    id += 1;
                }
                let prepare = owner.prepare_due(platform);
                let due = owner.picture_due();
                let regular = !owner.empty_slot;
                let queued = mode != Pacing::Adaptive && q.newest().is_some();
                let draw = owner.draw_due(now, platform, queued);
                let mut selected = u64::MAX;
                if draw {
                    counts[0] += 1;
                    if let Some((frame, t)) = q.draw(now, None) {
                        selected = frame;
                        let bounded = fps == 60
                            && hz == 60
                            && matches!(mode, Pacing::LowLatency | Pacing::Balanced)
                            && q.target_depth() == 1;
                        owner.finish_selection(
                            now,
                            (regular && fps == 60 && mode != Pacing::Adaptive)
                                .then(|| now - t.decode_done),
                            bounded,
                        );
                    }
                }
                let s = q.stats();
                for value in [
                    prepare.as_nanos() as u64,
                    due.as_nanos() as u64,
                    draw as u64,
                    selected,
                    owner.next.as_nanos() as u64,
                    s.skipped,
                    s.overflow,
                    s.scheduled_holds,
                    s.depth as u64,
                ] {
                    signature = signature.wrapping_mul(1_000_003).wrapping_add(value);
                    if let Some((_, bytes)) = &mut trace {
                        bytes.extend_from_slice(&value.to_le_bytes());
                    }
                }
            }
            let s = q.stats();
            counts[1] += s.selected;
            counts[2] += s.skipped;
            counts[3] += s.overflow;
            counts[4] += s.scheduled_holds;
        }
        // Ordered signature over all polls, including holds and exact deadlines.
        let prep = cfg!(feature = "switch-queued-prep");
        let expected = match mode {
            Pacing::Extreme => 0x0d67_c2bf_5d8b_3e2f,
            Pacing::LowLatency if prep => 0x648c_2d72_4dc4_09c9,
            Pacing::LowLatency => 0xbb50_7eae_5b17_c449,
            Pacing::Balanced if prep => 0x9e12_c565_da35_b7a6,
            Pacing::Balanced => 0xf6fd_907b_fb87_09e6,
            Pacing::Adaptive => 0x9960_d35e_ebbc_eccb,
        };
        assert_eq!(
            signature, expected,
            "{mode:?} decisions changed; totals {counts:?}"
        );
        totals.push(counts);
    }
    if let Some((path, trace)) = trace {
        std::fs::write(path, trace).unwrap();
    }
    // Draws, selections, skips, overflows, holds.
    assert_eq!(
        totals,
        [
            [2284, 1205, 139, 0, 0],
            [1853, 1053, 288, 0, 0],
            [1847, 1070, 270, 0, 0],
            [1536, 1105, 183, 30, 379]
        ]
    );
}
