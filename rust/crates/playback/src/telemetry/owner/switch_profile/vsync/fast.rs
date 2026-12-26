//! Extreme above the panel rate. The owner can poll again after submitting,
//! while the queued image still blocks acquisition of the next image.
//! This models the two-image FIFO, not measured Switch GPU or wake costs.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Pick {
    Before,
    After,
    Guarded,
}

fn replay(input: &[Pic], screen: &Screen, pick: Pick) -> Shown {
    let (mut owner_free, mut image_free) = (0, 0);
    let mut cursor = 0;
    let mut shown = Shown::new();
    while cursor < input.len() {
        let wake = owner_free.max(input[cursor].decoded);
        let acquired = wake.max(image_free);
        // Extreme always takes the newest decoded picture. Discarding older
        // worker batches cannot change that ID at either snapshot.
        while cursor < input.len() && input[cursor].decoded <= wake {
            cursor += 1;
        }
        let before = cursor - 1;
        if pick != Pick::Before {
            let mut end = cursor;
            while end < input.len() && input[end].decoded <= acquired {
                end += 1;
            }
            // A burst can decode across the wait. If the newest picture
            // arrived within 1 ms of the first choice, leave it for the
            // next poll. This uses no knowledge of the next arrival.
            if pick == Pick::After || input[end - 1].received - input[before].received >= 1000 {
                cursor = end;
            }
        }
        owner_free = acquired + RENDER;
        let k = screen.after(owner_free + LATCH);
        image_free = screen.at(k);
        shown.push((cursor - 1, k));
    }
    shown
}

#[derive(Default)]
struct Samples {
    delay: Vec<f64>,
    gap: Vec<f64>,
    seconds: f64,
}

impl Samples {
    fn print(self, fps: u32, net: &str, pick: Pick, window: &str) {
        let long = self.gap.iter().filter(|&&g| g > 25.).count();
        let delay = Distribution::summarize(self.delay);
        let gap = Distribution::summarize(self.gap);
        println!(
            "FAST,{fps},{net},{pick:?},{window},{:.2},{:.2},{:.2},{:.2},{:.2},{:.2}",
            delay.mean,
            delay.p99,
            gap.mean,
            gap.p99,
            gap.max,
            long as f64 * 60. / self.seconds
        );
    }
}

fn compare(fps: u32, net: &str, pick: Pick) {
    let stalls = net == "stalls";
    let part = |t: u64| usize::from(stalls && t >= 4_000_000 && t % 4_000_000 < 1_000_000);
    let mut samples = [Samples::default(), Samples::default()];
    for seed in SEEDS {
        let input = combos::made(f64::from(fps), net, seed);
        let start = input[0].received + 2_000_000;
        let end = input.last().unwrap().received;
        for hz in RATES {
            let period = 1e6 / hz;
            for phase in 0..8 {
                let screen = Screen {
                    period,
                    phase: f64::from(phase) * period / 8.,
                };
                let shown = replay(&input, &screen, pick);
                if pick == Pick::After && seed == SEEDS[0] {
                    // The general replay gates the first drain on acquisition.
                    // Its real Extreme queue should select the same pictures.
                    let reference = combos::Schedule::Configured {
                        platform: Platform::Switch,
                        hz: 60,
                        previous: false,
                    };
                    assert_eq!(shown, reference.run(&input, &screen, Pacing::Extreme, fps));
                }
                for t in screen.window(&input) {
                    samples[part(t)].seconds += 1. / hz;
                }
                for pair in shown.windows(2) {
                    let (prev, at) = pair[0];
                    let (id, k) = pair[1];
                    let t = screen.at(k);
                    assert!(id > prev && k > at && t >= input[id].decoded + RENDER + LATCH);
                    if (start..=end).contains(&t) {
                        let s = &mut samples[part(t)];
                        s.delay.push((t - input[id].received) as f64 / 1000.);
                        s.gap.push((t - screen.at(at)) as f64 / 1000.);
                    }
                }
            }
        }
    }
    let [steady, recovery] = samples;
    steady.print(fps, net, pick, if stalls { "between" } else { "all" });
    if stalls {
        recovery.print(fps, net, pick, "recovery");
    }
}

#[test]
#[ignore = "Extreme selection before and after FIFO acquisition, delay and gap in ms"]
fn switch_hitch_fast_extreme() {
    println!("FAST,fps,input,pick,window,delay_mean,delay_p99,gap_mean,gap_p99,gap_max,long_min");
    for fps in [90, 120, 144] {
        for net in ["clean", "mild", "moderate", "burst", "stalls"] {
            for pick in [Pick::Before, Pick::After, Pick::Guarded] {
                compare(fps, net, pick);
            }
        }
    }
}
