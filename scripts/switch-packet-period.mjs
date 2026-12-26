// node scripts/switch-packet-period.mjs pacing_1.json [benchmark_2.json ...]
// Fit receiver timing first. Link consecutive submissions by frame ID only.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const presets = ['Extreme', 'Low Latency', 'Balanced', 'Smooth'];
const long = pair => pair.gap > 25_000;
const ms = us => (us / 1000).toFixed(2);

function samples(data) {
  const fields = ['frame', 'rtp_timestamp', 'first_packet_us', 'last_packet_us', 'assembled_us', 'data_packets'];
  const indices = fields.map(field => data.network_columns.indexOf(field));
  assert(indices.every(i => i >= 0) && new Set(data.network_columns).size === data.network_columns.length,
    'Missing or repeated network columns');
  const manual = data.runs === undefined;
  const traces = manual ? [data] : data.runs;
  assert(manual || traces.length === presets.length, 'Expected four consecutive preset runs');
  const kbps = (manual ? data : traces[0].report).profile.bitrate_kbps;
  assert(Number.isSafeInteger(kbps) && kbps > 0, 'Invalid bitrate');
  let earliest, latest = 0, adjacent = 0, missing = 0;
  const runs = traces.map((run, i) => {
    const profile = (manual ? run : run.report).profile;
    assert(manual || run.preset === presets[i], 'Expected the standard comparison order');
    assert(profile.fps === 60 && profile.bitrate_kbps === kbps, 'Expected 60 fps at one configured rate');
    assert(run.network_dropped_rows === 0 && Array.isArray(run.network_frames), 'Incomplete network trace');
    const pairs = [];
    let prev; // Never form a pair across the warmup between runs.
    for (const row of run.network_frames) {
      assert(Array.isArray(row) && row.length === data.network_columns.length, 'Malformed receiver row');
      const values = indices.map(index => row[index]);
      assert(values.every(v => Number.isSafeInteger(v) && v >= 0), 'Invalid receiver fields');
      const [id, rtp, first, last, end, shards] = values;
      assert(rtp <= 0xffffffff && shards > 0 && first > 0 && first <= last && last <= end &&
        end > latest && (!prev || (id > prev.id && first >= prev.end)), 'Invalid receiver order or time');
      if (prev) {
        const ticks = (rtp - prev.rtp) >>> 0;
        missing += id - prev.id - 1;
        if (id === prev.id + 1) {
          adjacent++;
          // Inclusive 16.0–17.4 ms at the 90 kHz RTP clock.
          if (ticks >= 1440 && ticks <= 1566) {
            pairs.push({ id, start: prev.end, end, gap: end - prev.end, idle: first - prev.end,
              train: last - first, tail: end - last, same20: prev.shards === 20 && shards === 20 });
          }
        }
      }
      earliest ??= end;
      latest = end;
      prev = { id, rtp, end, shards };
    }
    assert(pairs.length, 'No steady adjacent pairs in a preset');
    return pairs;
  });
  return { kbps, runs, adjacent, missing, manual, earliest, latest };
}

// Circular mean and mean resultant length R. R=1 when all phases coincide.
function phase(rows, period, key = 'start') {
  let x = 0, y = 0;
  for (const row of rows) {
    const radians = 2 * Math.PI * (row[key] % period) / period;
    x += Math.cos(radians);
    y += Math.sin(radians);
  }
  const center = Math.atan2(y, x) * period / (2 * Math.PI);
  return { period, center, strength: Math.hypot(x, y) / rows.length };
}

function scan(rows, step, key) {
  let best;
  for (let us = 90_000; us <= 112_000; us += step) {
    const candidate = phase(rows, us, key);
    if (!best || candidate.strength > best.strength) best = candidate;
  }
  return best;
}

function split(rows, { period, center }) {
  // Only the previous assembly time decides the bin. Center a quarter-cycle
  // on the training mean. Apply the same rule at each control period.
  const groups = [[], []];
  for (const row of rows) {
    const offset = (row.start % period - center + period + period / 8) % period;
    groups[offset < period / 4 ? 0 : 1].push(row);
  }
  return groups;
}

function rate(rows) {
  if (!rows.length) return 'NA';
  const n = rows.filter(long).length;
  return `${n}/${rows.length} (${(100 * n / rows.length).toFixed(1)}%)`;
}

function timing(rows, key) {
  if (!rows.length) return 'NA';
  const values = rows.map(row => row[key]).sort((a, b) => a - b);
  const avg = values.reduce((a, b) => a + b, 0) / values.length;
  const i = (values.length - 1) * 0.99, w = i % 1;
  const p99 = values[Math.floor(i)] * (1 - w) + values[Math.ceil(i)] * w;
  return [avg, p99].map(us => (us / 1000).toFixed(3)).join('/');
}

// Restrict to the same adjacent picture pair in both clocks. A skipped
// picture, a menu submission or a boundary cannot stand in for a match.
function submissions(data, runs, fit) {
  if (!data.presented_columns || !data.runs.every(r => Array.isArray(r.presented))) return;
  const keys = ['frame', 'presented_us', 'menu_open'].map(k => data.presented_columns.indexOf(k));
  assert(keys.every(i => i >= 0), 'Invalid submission columns');
  console.log('\n| Same adjacent IDs | Matched/eligible | Submission >25 ms inside | Outside | Gap inside mean/p99 ms | Outside |');
  console.log('|---|---:|---:|---:|---:|---:|');
  for (const [i, pairs] of runs.entries()) {
    const gaps = new Map();
    let prev;
    for (const row of data.runs[i].presented) {
      assert(Array.isArray(row) && row.length === data.presented_columns.length, 'Malformed submission row');
      const [id, t, menu] = keys.map(k => row[k]);
      assert([id, t, menu].every(Number.isSafeInteger) && (menu === 0 || menu === 1) && t >= 0 &&
        (!prev || (t >= prev.t && (prev.id < 0 || id < 0 || id > prev.id))),
        'Invalid submission timing');
      if (prev && id > 0 && prev.id === id - 1 && !menu && !prev.menu) gaps.set(id, t - prev.t);
      prev = { id, t, menu };
    }
    const matched = pairs.filter(p => gaps.has(p.id)).map(p => ({ start: p.start, gap: gaps.get(p.id) }));
    const [inside, outside] = split(matched, fit);
    const label = i ? presets[i] : 'Extreme (training)';
    console.log(`| ${label} | ${matched.length}/${pairs.length} | ${rate(inside)} | ${rate(outside)} | ${timing(inside, 'gap')} | ${timing(outside, 'gap')} |`);
  }
}

function audit(data, ordinal) {
  const { kbps, runs, adjacent, missing, manual, earliest, latest } = samples(data);
  const all = runs.flat(), gaps = all.filter(long);
  // Manual benchmarks are independent validation. Never search for a period,
  // fit again later or score an interval that straddles the time split.
  const splitAt = earliest + 30_000_000;
  assert(!manual || latest - earliest >= 60_000_000, 'Need at least 60 seconds of manual receiver data');
  const training = manual ? gaps.filter(p => p.end < splitAt) : runs[0].filter(long);
  const test = manual ? all.filter(p => p.start >= splitAt) : runs.slice(1).flat();
  assert(training.length >= 2, 'Insufficient long intervals for phase fitting');
  assert(test.length, 'No steady pairs in the test window');
  const fit = manual ? phase(training, 102_400) : scan(training, 100);
  const result = model => `${ms(model.period)} ms (R=${model.strength.toFixed(3)})`;
  console.log(`\nCapture ${ordinal}, configured ${kbps} kbps. Missing IDs within runs: ${missing}.`);
  console.log(`Steady pairs ${all.length}/${adjacent} adjacent. Long intervals ${rate(all)}. Both 20 data shards ${rate(all.filter(p => p.same20))}.`);
  if (manual) {
    console.log(`Manual ${((latest - earliest) / 1e6).toFixed(1)} s. Fixed period, phase from ${training.length} long intervals in the first 30 s: ${result(fit)}.`);
  } else {
    const start = scan(gaps, 20, 'start'), end = scan(gaps, 20, 'end');
    console.log(`Extreme fit from ${training.length} long intervals: ${result(fit)}. All-run scan by start ${result(start)}, end ${result(end)}.`);
  }
  console.log(`All steady interval starts at the fitted period: R=${phase(all, fit.period).strength.toFixed(3)}.`);
  const label = manual ? 'After 30 s' : 'Later runs';
  console.log(`\n| ${label} | Period (ms) | Inside quarter-cycle | Outside |`);
  console.log('|---|---:|---:|---:|');
  function row(label, rows, model = fit) {
    const [inside, outside] = split(rows, model);
    console.log(`| ${label} | ${ms(model.period)} | ${rate(inside)} | ${rate(outside)} |`);
  }
  row(manual ? 'All steady pairs' : 'Pooled', test);
  for (let i = 1; i < runs.length; i++) row(presets[i], runs[i]);
  row('Both 20 data shards', test.filter(p => p.same20));
  for (const period of [100_000, 104_000]) row('Control', test, phase(training, period));
  console.log(`\n| ${label}, mean/p99 ms | Assembly to next first packet | First to last packet | Last to assembly | Assembly interval |`);
  console.log('|---|---:|---:|---:|---:|');
  for (const [i, rows] of split(test, fit).entries()) {
    const cells = ['idle', 'train', 'tail', 'gap'].map(key => timing(rows, key));
    console.log(`| ${i ? 'Outside' : 'Inside'} | ${cells.join(' | ')} |`);
  }
  if (!manual) submissions(data, runs, fit);
}

const paths = process.argv.slice(2);
if (!paths.length) {
  console.error('Usage: node scripts/switch-packet-period.mjs pacing_1.json [benchmark_2.json ...]');
  process.exit(1);
}
console.log('Adjacent IDs, 16.0–17.4 ms RTP steps. Long = assembly interval >25 ms. R measures phase concentration.');
console.log('Exploratory comparisons scan 90–112 ms in 0.10 ms steps on Extreme, 0.02 ms for all-run diagnostics.');
console.log('Manual benchmarks use 102.40 ms without scanning. Fit phase on the first 30 s, test on the remainder.');
console.log('Freeze the fit per file. Bin by previous assembly time within ±1/8 cycle of the training mean.');
console.log('Submission intervals are shown separately for matched IDs. The pattern cannot identify a cause.');
for (const [i, path] of paths.entries()) {
  try {
    audit(JSON.parse(readFileSync(path, 'utf8')), i + 1);
  } catch (error) {
    const reason = error instanceof assert.AssertionError ? error.message : 'Check the file and comparison format.';
    console.error(`Capture ${i + 1} failed. ${reason}`);
    process.exitCode = 1;
  }
}
