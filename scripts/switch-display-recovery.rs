// Paired with switch-display-recovery.mjs. Reuse the production state machine verbatim.
// Compile this file as a standalone binary, no Cargo dependencies required.
#[path = "../rust/crates/client/src/display_recovery.rs"]
mod display_recovery;

use display_recovery::{Candidate, DisplayRecovery, Present};
use std::io::{self, Read};

fn main() {
    assert!(DisplayRecovery::matched_rate(60, 6000));
    let mut input = String::new();
    io::stdin().read_to_string(&mut input).unwrap();
    let mut fields = input.split_ascii_whitespace();
    while let Some(n) = fields.next() {
        let mut controller = DisplayRecovery::default();
        let mut skipped = Vec::new();
        let mut next = || fields.next().unwrap().parse::<i64>().unwrap();
        for i in 0..n.parse::<usize>().unwrap() {
            let frame = i32::try_from(next()).unwrap();
            let rtp = next();
            let decoded_us = next() as u64;
            let selected_us = next() as u64;
            let presented_us = next() as u64;
            let acquire_us = next() as u64;
            let reply = next();
            if rtp < 0 || reply < 0 {
                controller.interrupt();
                continue;
            }
            let candidate = Candidate {
                generation: 1,
                frame,
                rtp: u32::try_from(rtp).unwrap(),
                decoded_us,
                selected_us,
            };
            // No delivery, acquire or queue reply from this picture is used
            // until the decision is final. Omitted frames have no observation.
            if controller.armed() && controller.should_skip(candidate) {
                skipped.push(i);
                continue;
            }
            controller.observe(Present {
                candidate,
                presented_us,
                acquire_us,
                behind: match reply {
                    0 => false,
                    1 => true,
                    2 => skipped.is_empty(), // one injected episode, clears on correction
                    _ => panic!("invalid queue response"),
                },
            });
        }
        let s = controller.stats();
        assert_eq!(s.skipped as usize, skipped.len());
        print!(
            "{} {} {} {}",
            s.observations, s.behind, s.episodes, s.skipped
        );
        for i in skipped {
            print!(" {i}");
        }
        println!();
    }
}
