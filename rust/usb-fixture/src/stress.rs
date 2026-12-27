use super::*;
use std::io::BufWriter;

pub(super) fn run() -> Outcome<()> {
    let args: Vec<_> = env::args().skip(2).collect();
    let size =
        match args.first().map(String::as_str) {
            Some("32") => 32,
            Some("16384") => 16384,
            Some("32768") => 32768,
            Some("65536") => 65536,
            Some("131072") => 131072,
            _ => return Err(
                "stress <32|16384|32768|65536|131072> <seconds per step> <Mbps...> (0 = unlimited)"
                    .into(),
            ),
        };
    let seconds: u32 = args.get(1).ok_or("missing seconds")?.parse()?;
    if !(1..=600).contains(&seconds) || args.len() < 3 {
        return Err("Expected 1..600 seconds and rates".into());
    }
    let rates = args[2..]
        .iter()
        .map(|s| s.parse::<f64>())
        .collect::<Result<Vec<_>, _>>()?;
    if rates
        .iter()
        .any(|v| !(0.0..=1000.).contains(v) || (*v != 0. && *v < 0.001))
    {
        return Err("Invalid rate".into());
    }
    let mut exchange = open_bulk()?;
    let session = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    if size > 32 {
        exchange(session, size as u32, 0)
            .map_err(|e| format!("{size}-byte negotiation failed: {e}"))?;
    }
    fs::create_dir_all("results")?;
    let path = format!("results/stress-{size}-{session}");
    let mut csv = BufWriter::new(File::create_new(format!("{path}.csv"))?);
    let mut log = File::create_new(format!("{path}.txt"))?;
    writeln!(
        csv,
        "step,target_mbps,seq,start_ns,rtt_ns,out_ns,ack_wait_ns,prepare_ns"
    )?;
    println!("{path}");
    let mut seq = 0u32;
    for (step, rate) in rates.into_iter().enumerate() {
        let period = if rate == 0. {
            Duration::ZERO
        } else {
            Duration::from_secs_f64(size as f64 * 8. / 1e6 / rate)
        };
        let mut samples = Vec::with_capacity(seconds as usize * 5000);
        let mut skipped = 0;
        let mut error = None;
        let first = seq + 1;
        let start = Instant::now();
        let end = start + Duration::from_secs(seconds.into());
        let mut due = start;
        while due < end {
            while Instant::now() < due {
                std::hint::spin_loop();
            }
            let now = Instant::now();
            if now >= end {
                break;
            }
            seq += 1;
            match exchange(session, seq, size) {
                Ok(t) => samples.push(timing_row(start, now, t)),
                Err(e) => {
                    error = Some(e);
                    break;
                }
            }
            if !period.is_zero() {
                due += period;
                let done = Instant::now();
                while due < done && due < end {
                    skipped += 1;
                    due += period;
                }
            }
        }
        if error.is_none() {
            while Instant::now() < end {
                std::hint::spin_loop();
            }
        }
        let elapsed = start.elapsed().as_secs_f64();
        for (i, (t, r, out, ack, prep)) in samples.iter().enumerate() {
            writeln!(
                csv,
                "{step},{rate},{},{t},{r},{out},{ack},{prep}",
                first as usize + i
            )?;
        }
        csv.flush()?;
        if let Some(e) = error {
            writeln!(
                log,
                "STOP {rate} Mbps seq {seq} after {} replies: {e}",
                samples.len()
            )?;
            return Err(e);
        }
        let n = samples.len();
        let first_ms = samples.first().ok_or("no samples")?.1 as f64 / 1e6;
        samples.sort_unstable_by_key(|v| v.1);
        let p = |permille: usize| samples[(n * permille).div_ceil(1000) - 1].1 as f64 / 1e6;
        let over = |ms| samples.iter().filter(|v| v.1 > ms * 1_000_000u64).count();
        let avg = samples.iter().map(|v| v.1).sum::<u64>() as f64 / n as f64 / 1e6;
        let good = n as f64 * size as f64 * 8. / elapsed / 1e6;
        let row = format!(
            "{rate} -> {good:.5} Mbps {elapsed:.3}s n={n} skipped={skipped} first/mean/p99/p999/max ms {first_ms:.4}/{avg:.4}/{:.4}/{:.4}/{:.4} >1/2/5ms {}/{}/{}",
            p(990),
            p(999),
            p(1000),
            over(1u64),
            over(2u64),
            over(5u64)
        );
        println!("{row}");
        writeln!(log, "{row}")?;
    }
    if size > 16384 {
        // Leave the Switch on the receive size Aria Link expects.
        exchange(session, 16384, 0)?;
    }
    Ok(())
}

fn timing_row(start: Instant, before_prepare: Instant, t: BulkTiming) -> (u64, u64, u64, u64, u64) {
    let ns = |d: Duration| d.as_nanos() as u64;
    (
        ns(t.submitted - start),
        ns(t.rtt),
        ns(t.out),
        ns(t.rtt - t.out),
        ns(t.submitted - before_prepare),
    )
}

#[test]
fn preparation_and_ack_are_separate_from_out() {
    let start = Instant::now();
    let before = start + Duration::from_millis(2);
    let t = BulkTiming {
        submitted: before + Duration::from_micros(7),
        out: Duration::from_micros(210),
        rtt: Duration::from_micros(500),
    };
    assert_eq!(
        timing_row(start, before, t),
        (2_007_000, 500_000, 210_000, 290_000, 7_000)
    );
}
