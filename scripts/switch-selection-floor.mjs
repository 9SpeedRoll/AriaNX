// node scripts/switch-selection-floor.mjs pacing_1.json [pacing_2.json ...]
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

function summary(ages) {
  const ms = ages.map(us => us / 1000);
  const mean = ms.reduce((a, b) => a + b, 0) / ms.length;
  ms.sort((a, b) => a - b);
  const i = (ms.length - 1) * 0.99, w = i % 1;
  const p99 = ms[Math.floor(i)] * (1 - w) + ms[Math.ceil(i)] * w;
  return `${mean.toFixed(3)}/${p99.toFixed(3)}`;
}

function timings(columns, rows, presented) {
  // Both handoff fields are owner timestamps. Never mix in the transport clock.
  const fields = presented
    ? ['frame', 'assembled_us', 'decoded_us', 'selected_us', 'presented_us', 'menu_open']
    : ['frame', 'submitted_us', 'decoded_us'];
  const indices = fields.map(name => columns.indexOf(name));
  assert(indices.every(i => i >= 0) && new Set(columns).size === columns.length, 'Invalid columns');
  assert(Array.isArray(rows) && rows.length, 'Empty trace');
  let lastId = -1, lastStart = 0, lastDone = 0, lastPresent = 0;
  return rows.map(row => {
    assert(Array.isArray(row) && row.length === columns.length, 'Invalid trace row');
    const values = indices.map(i => row[i]);
    assert(values.every(Number.isSafeInteger), 'Invalid frame or timestamp');
    const [id, start, done, selected, present, menu] = values;
    assert(id > lastId && start >= lastStart && done >= lastDone && done >= start,
      'Missing frame ID, reordered pictures or invalid timing');
    if (presented) {
      assert(selected >= lastPresent && selected >= done && present >= selected,
        'Invalid submission order');
      assert(menu === 0 || menu === 1, 'Invalid menu flag');
      lastPresent = present;
    }
    lastId = id;
    lastStart = start;
    lastDone = done;
    return { id, start, done, selected, present, menu };
  });
}

// Work backwards. Choosing the newest eligible row leaves the largest possible
// prefix for earlier slots. Ordered handoffs then minimize every slot's age.
function floor(decoded, slots, cutoff) {
  let j = decoded.length - 1, changed = 0;
  const ages = [];
  for (let i = slots.length - 1; i >= 0; i--) {
    const slot = slots[i];
    while (j >= 0 && decoded[j].done > slot[cutoff]) j--;
    assert(j >= 0 && decoded[j].id >= slot.id, 'No feasible ordered match');
    const choice = decoded[j--];
    if (choice.id !== slot.id) changed++;
    ages.push(slot.present - choice.start);
  }
  return [summary(ages), changed];
}

function audit(data, run) {
  const kbps = run.report.profile.bitrate_kbps;
  assert(Number.isSafeInteger(kbps) && kbps > 0, 'Invalid bitrate');
  const decoded = timings(data.decoded_columns, run.decoded, false);
  const shown = timings(data.presented_columns, run.presented, true);
  const index = new Map(decoded.map(row => [row.id, row]));
  // In-flight pictures can straddle capture boundaries. Reject interior holes.
  const slots = shown.filter(row => row.id >= decoded[0].id && row.id <= decoded.at(-1).id);
  assert(slots.length, 'No overlapping frame IDs');
  for (const slot of slots) {
    const row = index.get(slot.id);
    assert(row && row.start === slot.start && row.done === slot.done, 'Missing or mismatched decode');
  }
  return [kbps, run.preset, `${slots.length}/${shown.length}`, slots.filter(row => row.menu).length,
    summary(slots.map(row => row.present - row.start)),
    ...floor(decoded, slots, 'selected'), ...floor(decoded, slots, 'present')];
}

const paths = process.argv.slice(2);
if (!paths.length) {
  console.error('Usage: node scripts/switch-selection-floor.mjs pacing_1.json [pacing_2.json ...]');
  process.exit(1);
}
console.log('Mean/p99 ms from handoff to the same recorded submissions. Counts are changed picture IDs.');
console.log('Only matched slots and recorded decoder outputs are considered. Submission cutoff assumes zero render time.');
console.log('These bounds exclude earlier wakeups, changed cadence and panel scanout.\n');
console.log('| Capture | kbps | Preset | Matched/total | Menu | Observed | Selection cutoff | Changed | Submission cutoff | Changed |');
console.log('|---:|---:|---|---:|---:|---:|---:|---:|---:|---:|');
for (const [i, path] of paths.entries()) {
  try {
    const data = JSON.parse(readFileSync(path, 'utf8'));
    const runs = data.runs.filter(run => ['Extreme', 'Low Latency'].includes(run.preset));
    assert(runs.length, 'No Extreme or Low Latency runs');
    const results = runs.map(run => audit(data, run));
    for (const row of results) console.log(`| ${i + 1} | ${row.join(' | ')} |`);
  } catch (error) {
    const reason = error instanceof assert.AssertionError ? error.message : 'Check the file and comparison format.';
    console.error(`Capture ${i + 1} failed. ${reason}`);
    process.exitCode = 1;
  }
}
