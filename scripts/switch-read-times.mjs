// node scripts/switch-read-times.mjs pacing_1.json [benchmark_2.json ...]
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const timing = ['frame', 'first_packet_us', 'last_packet_us', 'assembled_us'];
const counters = ['rx_call_us_at_first', 'rx_call_us_at_last', 'rx_calls', 'rx_timeouts',
  'rx_peak_us', 'packet_size', 'rx_inbox'];
const uint = x => Number.isSafeInteger(x) && x >= 0;
const long = pair => pair.interval > 25_000;

function sample(run, columns, measured) {
  const { network_frames: frames, network_dropped_rows: dropped } = run;
  assert(Array.isArray(frames) && uint(dropped), 'Missing network trace or dropped row count');
  const indices = (measured ? timing.concat(counters) : timing).map(key => columns.indexOf(key));
  const pairs = [], sources = new Set();
  let prev, missing = 0, skipped = 0, rounded = 0;

  // The wall and cumulative clocks round independently to whole microseconds.
  function readTime(delta, elapsed) {
    assert(delta >= 0 && delta <= elapsed + 1, 'Read counter decreased or exceeded wall time');
    if (delta > elapsed) {
      rounded++;
      return elapsed;
    }
    return delta;
  }

  for (const row of frames) {
    assert(Array.isArray(row) && row.length === columns.length, 'Invalid network row width');
    const values = indices.map(i => row[i]);
    assert(values.every(uint), 'Invalid network sample');
    const [id, first, last, end, startRead, endRead, calls, timeouts, peak, size, inbox] = values;
    assert(first <= last && last <= end && (!prev || (id > prev.id && prev.end <= first)),
      'Reordered frame or packet timestamps');
    const span = last - first, tail = end - last;
    let spanRead, beforeRead;
    if (measured) {
      assert(size > 0 && size <= 65535 && inbox <= 1, 'Invalid packet size or reader');
      sources.add(`${size} / ${inbox ? 'Tailscale inbox' : 'common-c (socket or NetBird ring)'}`);
      const delta = endRead - startRead;
      spanRead = readTime(delta, span);
      assert(timeouts <= calls && peak <= delta && delta <= calls * (peak + 1),
        'Inconsistent read count, timeouts or peak');
      // No reads between the final packet and assembly on the receive thread.
      if (prev) beforeRead = readTime(startRead - prev.endRead, first - prev.end);
    }
    if (prev && id === prev.id + 1) {
      const interval = end - prev.end, before = first - prev.end;
      const pair = { interval, before, span, tail };
      if (measured) {
        const totalRead = beforeRead + spanRead;
        Object.assign(pair, { beforeRead, beforeOther: before - beforeRead,
          spanRead, spanOther: span - spanRead, totalRead, outside: interval - totalRead,
          calls, timeouts, peak });
      }
      pairs.push(pair);
    } else if (prev) {
      skipped++;
      missing += id - prev.id - 1;
    }
    prev = { id, end, endRead };
  }
  const counts = {
    'Completed rows': frames.length,
    'Dropped rows reported by recorder': dropped,
    'Missing frame IDs within runs': missing,
    'Nonadjacent pairs omitted': skipped,
    'Adjacent intervals': pairs.length,
  };
  if (measured) counts['Read deltas rounded down by 1 µs'] = rounded;
  return { pairs, counts, sources };
}

function summary(rows, measured) {
  const stats = { Intervals: rows.length };
  function metric(label, key, scale = 1000) {
    if (!rows.length) return stats[label] = 'NA';
    const values = rows.map(r => r[key] / scale).sort((a, b) => a - b);
    const mean = values.reduce((a, b) => a + b, 0) / rows.length;
    const i = (rows.length - 1) * 0.99, w = i % 1;
    const p99 = values[Math.floor(i)] * (1 - w) + values[Math.ceil(i)] * w;
    stats[label] = `${mean.toFixed(3)}/${p99.toFixed(3)}`;
  }
  metric('Assembly interval', 'interval');
  metric('Previous assembly to first packet', 'before');
  if (measured) {
    metric('Before first, in reads', 'beforeRead');
    metric('Before first, outside reads', 'beforeOther');
  }
  metric('First to last packet', 'span');
  if (measured) {
    metric('Within span, in reads', 'spanRead');
    metric('Within span, outside reads', 'spanOther');
  }
  metric('Last packet to assembly', 'tail');
  if (measured) {
    metric('Whole interval in reads', 'totalRead');
    metric('Whole interval outside reads', 'outside');
    metric('Peak read within span', 'peak');
    metric('Calls within span (count)', 'calls', 1);
    stats['Zero returns within span (total)'] = rows.reduce((sum, r) => sum + r.timeouts, 0);
  }
  return stats;
}

export function report(data) {
  const columns = data.network_columns;
  assert(Array.isArray(columns) && new Set(columns).size === columns.length &&
    timing.every(key => columns.includes(key)), 'Missing or duplicate network columns');
  const measured = counters.some(key => columns.includes(key));
  assert(!measured || counters.every(key => columns.includes(key)), 'Incomplete read columns');
  const runs = data.runs === undefined ? [data] : data.runs;
  assert(Array.isArray(runs) && runs.length, 'Missing runs');
  const names = runs.map(({ preset }, i) => ['Extreme', 'Low Latency', 'Balanced', 'Smooth'].includes(preset)
    ? preset : data.runs ? `Run ${i + 1}` : 'Manual');
  const results = runs.map(run => sample(run, columns, measured));
  if (results.length > 1) {
    const counts = {};
    for (const key of Object.keys(results[0].counts)) {
      counts[key] = results.reduce((n, r) => n + r.counts[key], 0);
    }
    names.push('Pooled');
    results.push({ counts, pairs: results.flatMap(r => r.pairs),
      sources: new Set(results.flatMap(r => [...r.sources])) });
  }
  const lines = [
    'Adjacent completed frames only. Each run starts without a preceding interval. Missing IDs and recorder drops can overlap.',
    'Mean/p99 in ms unless marked. The 25 ms threshold applies to assembly, before presentation.',
  ];
  if (measured) {
    lines.push('Read time includes zero returns (timeouts or interruptions) and scheduling. Outside time can include preemption.',
      'Within-span counts and peaks exclude the first read. Last packet to assembly is outside reads.');
    for (const { counts, sources } of results) {
      counts['Configured packet bytes / reader'] = sources.size > 1 ? 'Mixed' : [...sources][0] ?? 'NA';
    }
  } else {
    lines.push('Read counters unavailable. Showing receiver timestamps only.');
  }
  function table(title, rows) {
    lines.push('', `| ${title} | ${names.join(' | ')} |`, `|---|${'---:|'.repeat(rows.length)}`);
    for (const key of Object.keys(rows[0])) {
      lines.push(`| ${key} | ${rows.map(r => r[key]).join(' | ')} |`);
    }
  }
  table('Coverage', results.map(r => r.counts));
  table('Assembly ≤25 ms', results.map(r => summary(r.pairs.filter(p => !long(p)), measured)));
  table('Assembly >25 ms', results.map(r => summary(r.pairs.filter(long), measured)));
  return lines.join('\n');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const paths = process.argv.slice(2);
  if (!paths.length) {
    console.error('Usage: node scripts/switch-read-times.mjs pacing.json [benchmark.json ...]');
    process.exitCode = 1;
  }
  for (const [i, path] of paths.entries()) {
    try {
      console.log(`Capture ${i + 1}\n${report(JSON.parse(readFileSync(path, 'utf8')))}\n`);
    } catch (error) {
      const reason = error instanceof assert.AssertionError ? error.message : 'Check the capture file and format.';
      console.error(`Capture ${i + 1} failed. ${reason}`);
      process.exitCode = 1;
    }
  }
}
