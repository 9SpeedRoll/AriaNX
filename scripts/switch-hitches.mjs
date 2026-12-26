// node scripts/switch-hitches.mjs pacing_1.json [pacing_2.json ...]
// Audit 60 fps Switch submissions on the owner's clock, never transport or panel time.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const limit = 25_000;

function summary(micros) {
  if (!micros.length) return ['NA', 'NA'];
  // Match benchmark::Distribution, including conversion before interpolation.
  const samples = micros.map(us => us / 1000);
  const mean = samples.reduce((a, b) => a + b, 0) / samples.length;
  samples.sort((a, b) => a - b);
  const pos = (samples.length - 1) * 0.99;
  const w = pos % 1;
  const p99 = samples[Math.floor(pos)] * (1 - w) + samples[Math.ceil(pos)] * w;
  return [mean.toFixed(3), p99.toFixed(3)];
}

function timings(rows, columns, shown) {
  // The presented array calls submitted_us "assembled_us" in comparison.rs.
  const names = shown
    ? ['frame', 'assembled_us', 'decoded_us', 'selected_us', 'presented_us', 'menu_open']
    : ['frame', 'submitted_us', 'decoded_us'];
  const indices = names.map(name => columns.indexOf(name));
  assert(indices.every(i => i >= 0), 'Missing timing column');
  let lastId = -1, lastStart = 0, lastDone = 0, lastPresent = 0;
  return rows.map(row => {
    const fields = indices.map(i => row[i]);
    assert(fields.every(Number.isSafeInteger), 'Invalid timing row');
    const [id, start, done, selected, present, menu] = fields;
    assert(done >= lastDone, 'Out-of-order decode completion');
    if (id !== -1) {
      assert(id > lastId && lastStart <= start && start <= done, 'Invalid frame order or timing');
      lastId = id;
      lastStart = start;
    }
    if (shown) {
      assert(menu === 0 || menu === 1, 'Invalid menu flag');
      assert(lastPresent <= selected && done <= selected && selected <= present,
        'Invalid selection or presentation time');
      lastPresent = present;
    }
    lastDone = done;
    return { id, start, done, present, menu };
  });
}

function audit(data, run) {
  const profile = run.report.profile;
  assert(profile.fps === 60, 'Expected a 60 fps profile');
  assert(Number.isSafeInteger(profile.bitrate_kbps), 'Invalid bitrate');
  assert(['Extreme', 'Low Latency', 'Balanced', 'Smooth'].includes(run.preset), 'Unknown preset');
  const decoded = timings(run.decoded, data.decoded_columns, false);
  const shown = timings(run.presented, data.presented_columns, true);
  assert(shown.length >= 2, 'Need at least two presentations');
  const index = new Map();
  decoded.forEach((frame, i) => {
    if (frame.id >= 0) index.set(frame.id, i);
  });
  const delay = [], gaps = [];
  let ready = 0, decoding = 0, later = 0, missing = 0, bound = null;
  for (const [i, frame] of shown.entries()) {
    const end = index.get(frame.id);
    if (end !== undefined) {
      const row = decoded[end];
      assert(row.start === frame.start && row.done === frame.done, 'Frame timing mismatch');
    }
    if (frame.id >= 0) delay.push(frame.present - frame.start);
    if (!i) continue;
    const prev = shown[i - 1];
    const gap = frame.present - prev.present;
    gaps.push(gap);
    const begin = index.get(prev.id);
    // Pictures in flight at a measurement boundary may lack a matching row.
    if (begin === undefined || end === undefined) {
      if (gap > limit) missing++;
      continue;
    }
    // Across adjacent observed inputs, even with drops and zero render cost,
    // a fresh submission must bridge from <= start + cap to >= next.done.
    for (let j = begin; j < end; j++) {
      const a = decoded[j], b = decoded[j + 1];
      if (a.id >= 0 && b.id >= 0) bound = Math.max(bound ?? 0, b.done - a.start - limit);
    }
    if (gap <= limit) continue;
    // Check the first successor, including pictures the scheduler later skipped.
    const next = decoded[begin + 1];
    const deadline = prev.present + limit;
    if (next.id < 0) missing++;
    else if (next.done <= deadline) ready++;
    else if (next.start <= deadline) decoding++;
    else later++;
  }
  return [profile.bitrate_kbps, run.preset, shown.length, shown.filter(row => row.menu).length,
    ...summary(delay), ...summary(gaps), ready + decoding + later + missing,
    ready, decoding, later, missing, bound === null ? 'NA' : (bound / 1000).toFixed(3)];
}

const paths = process.argv.slice(2);
if (!paths.length) {
  console.error('Usage: node scripts/switch-hitches.mjs pacing_1.json [pacing_2.json ...]');
  process.exit(1);
}
console.log('capture,kbps,preset,shown,menu_frames,delay_mean_ms,delay_p99_ms,gap_mean_ms,gap_p99_ms,' +
  'over_25ms,decoded,submitted_only,not_submitted,unknown,cap_lower_bound_ms');
for (const [i, path] of paths.entries()) {
  try {
    const data = JSON.parse(readFileSync(path, 'utf8'));
    assert(data.runs?.length, 'Expected a pacing comparison');
    const results = data.runs.map(run => audit(data, run));
    for (const row of results) console.log([i + 1, ...row].join(','));
  } catch (error) {
    const reason = error instanceof assert.AssertionError ? error.message : 'Check the path and JSON format.';
    console.error(`Capture ${i + 1} failed. ${reason}`);
    process.exitCode = 1;
  }
}
