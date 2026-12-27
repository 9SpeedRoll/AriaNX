//! Uncapped load with several transfers queued on the PC. The Switch still
//! handles one at a time, so this isolates host-side turnaround.
use super::*;
use std::collections::VecDeque;

const SIZE: usize = 16384;

pub(super) fn run() -> Outcome<()> {
    let args: Vec<_> = env::args().skip(2).collect();
    let seconds: u64 = args.first().ok_or("queue <seconds> <depth...>")?.parse()?;
    let depths = args[1..]
        .iter()
        .map(|s| s.parse::<usize>())
        .collect::<Result<Vec<_>, _>>()?;
    if !(1..=600).contains(&seconds)
        || depths.is_empty()
        || depths.iter().any(|d| !(1..=16).contains(d))
    {
        return Err("Expected 1..600 seconds and depths 1..16".into());
    }
    let session = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    // Negotiates 16 KiB support, then releases the interface.
    open_bulk()?(session, 0, 0)?;
    let (mut out, mut input) = open_pipes(false)?;
    fs::create_dir_all("results")?;
    let path = format!("results/queue-{SIZE}-{session}");
    let mut csv = std::io::BufWriter::new(File::create_new(format!("{path}.csv"))?);
    let mut log = File::create_new(format!("{path}.txt"))?;
    writeln!(csv, "step,depth,seq,done_ns,latency_ns")?;
    println!("{path}");
    let mut seq = 0u32;
    for (step, depth) in depths.into_iter().enumerate() {
        let mut free: Vec<_> = (0..depth)
            .map(|_| (vec![0xa5; SIZE].into(), input.allocate(1024)))
            .collect();
        let mut waiting = VecDeque::with_capacity(depth);
        let mut samples = Vec::with_capacity(seconds as usize * 20_000);
        let start = Instant::now();
        let end = start + Duration::from_secs(seconds);
        loop {
            while Instant::now() < end {
                let Some((tx, rx)) = free.pop() else { break };
                let mut tx: nusb::transfer::Buffer = tx;
                seq += 1;
                let request = ping(session, seq);
                tx[..32].copy_from_slice(&request);
                input.submit(rx);
                waiting.push_back((request, seq, Instant::now()));
                out.submit(tx);
            }
            let Some((request, id, sent)) = waiting.pop_front() else {
                break;
            };
            let tx = out.wait_next_complete(TIMEOUT).ok_or("OUT timeout")?;
            tx.status.map_err(|e| format!("OUT failed: {e}"))?;
            let rx = input.wait_next_complete(TIMEOUT).ok_or("IN timeout")?;
            let done = Instant::now();
            rx.status.map_err(|e| format!("IN failed: {e}"))?;
            if tx.actual_len != SIZE || !matches_reply(request, &rx.buffer) {
                return Err(format!("Short OUT or stale PONG at {id}").into());
            }
            samples.push((id, done - start, done - sent));
            let mut reply = rx.buffer;
            reply.clear();
            reply.set_requested_len(1024);
            free.push((tx.buffer, reply));
        }
        let elapsed = start.elapsed().as_secs_f64();
        for (id, done, latency) in &samples {
            writeln!(
                csv,
                "{step},{depth},{id},{},{}",
                done.as_nanos(),
                latency.as_nanos()
            )?;
        }
        let n = samples.len();
        let mut ms: Vec<_> = samples.iter().map(|s| s.2.as_secs_f64() * 1e3).collect();
        ms.sort_unstable_by(f64::total_cmp);
        let p = |permille: usize| ms[(n * permille).div_ceil(1000) - 1];
        let row = format!(
            "depth {depth} -> {:.2} Mbps n={n} latency mean/p99/p999/max ms {:.4}/{:.4}/{:.4}/{:.4}",
            (n * SIZE * 8) as f64 / elapsed / 1e6,
            ms.iter().sum::<f64>() / n as f64,
            p(990),
            p(999),
            p(1000)
        );
        println!("{row}");
        writeln!(log, "{row}")?;
    }
    csv.flush()?;
    Ok(())
}
