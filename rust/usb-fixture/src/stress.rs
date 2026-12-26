use super::*;
use std::io::BufWriter;

pub(super) fn run() -> Outcome<()> {
    let args: Vec<_> = env::args().skip(2).collect();
    let size = match args.first().map(String::as_str) {
        Some("32") => 32,
        Some("16384") => 16384,
        _ => return Err("stress <32|16384> <seconds per step> <Mbps...> (0 = unlimited)".into()),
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
        exchange(session, 0, 0).map_err(|e| format!("16 KiB negotiation failed: {e}"))?;
    }
    fs::create_dir_all("results")?;
    let path = format!("results/stress-{size}-{session}");
    let mut csv = BufWriter::new(File::create_new(format!("{path}.csv"))?);
    let mut log = File::create_new(format!("{path}.txt"))?;
    writeln!(csv, "step,target_mbps,seq,start_ns,rtt_ns")?;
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
                Ok(rtt) => samples.push(((now - start).as_nanos() as u64, rtt.as_nanos() as u64)),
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
        for (i, (t, r)) in samples.iter().enumerate() {
            writeln!(csv, "{step},{rate},{},{t},{r}", first as usize + i)?;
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
    Ok(())
}
