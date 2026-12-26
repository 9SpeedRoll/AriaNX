// node scripts/switch-decode-phase.mjs pacing_1.json [pacing_2.json ...]
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const period = 20, radius = 4;
const uint = x => Number.isSafeInteger(x) && x >= 0;
const presets = ['Extreme', 'Low Latency', 'Balanced', 'Smooth'];
const detail = ['worker_start_us', 'nvdec_mode', 'nvdec_wait_us', 'nvdec_dfs_us', 'nvdec_cycles',
  'nvdec_before_hz', 'nvdec_after_hz', 'codec_send_us', 'codec_output_us'];
const ordered = values => [...values].sort((a, b) => a - b);
const count = (rows, test) => rows.filter(test).length;

function median(values) {
  const s = ordered(values);
  return (s[Math.floor((s.length - 1) / 2)] + s[Math.floor(s.length / 2)]) / 2;
}

function stats(values) {
  if (!values.length) return 'NA';
  const s = ordered(values);
  const i = (s.length - 1) * 0.99, w = i % 1;
  const p99 = s[Math.floor(i)] * (1 - w) + s[Math.ceil(i)] * w;
  const mean = values.reduce((a, b) => a + b, 0) / values.length;
  return [mean, p99].map(us => (us / 1000).toFixed(3)).join('/');
}

function stages(samples, target, others) {
  const available = samples.filter(s => s.mode);
  const clocks = available.map(s => s.before).filter(Boolean);
  const known = available.filter(s => s.before && s.after);
  const groups = [target, others].map(group => group.map(s => samples[s.i]).filter(s => s.mode));
  const timing = (rows, key) => stats(rows.map(s => s[key]));
  const compare = key => groups.map(group => timing(group, key)).join(' vs ');
  return {
    'Handoff to worker start, ms': timing(samples, 'queue'),
    'Worker start to decoded, ms': timing(samples, 'worker'),
    'NVDEC samples available / unavailable': `${available.length}/${samples.length - available.length}`,
    'NVDEC auto / startup held / fallback': [1, 2, 3].map(m => count(samples, s => s.mode === m)).join('/'),
    'Cached clock changes / known readings': `${count(known, s => s.before !== s.after)}/${known.length}`,
    'Median cached Hz before update': clocks.length ? median(clocks) : 'NA',
    'Codec send, ms': timing(available, 'send'),
    'After send to output, ms': timing(available, 'post'),
    'Before send to output, ms': timing(available, 'codec'),
    'NVDEC wait, ms': timing(available, 'wait'),
    'NVDEC DFS, ms': timing(available, 'dfs'),
    'Held-out NVDEC samples, phase / others': groups.map(g => g.length).join('/'),
    'Held-out nonzero DFS, phase / others': groups.map(g => count(g, s => s.dfs > 0)).join('/'),
    'Held-out DFS, phase vs others, ms': compare('dfs'),
    'Held-out wait, phase vs others, ms': compare('wait'),
    'Held-out send, phase vs others, ms': compare('send'),
    'Held-out after send, phase vs others, ms': compare('post'),
  };
}

export function audit(columns, rows) {
  assert(Array.isArray(columns) && new Set(columns).size === columns.length, 'Invalid decode columns');
  const keys = ['frame', 'submitted_us', 'decoded_us'].map(name => columns.indexOf(name));
  assert(keys.every(i => i >= 0), 'Missing decode field');
  const indices = detail.map(name => columns.indexOf(name));
  const extended = indices.some(i => i >= 0);
  assert(!extended || indices.every(i => i >= 0), 'Incomplete decoder timing columns');
  const samples = [];
  assert(Array.isArray(rows) && rows.length >= 2 * (period + 2 * radius),
    'Need a full cycle of centered samples in each half');
  let prev = -1, start = 0, done = 0, holes = 0;
  const times = rows.map((row, i) => {
    assert(Array.isArray(row) && row.length === columns.length && row.every(uint), 'Invalid decode row');
    const [id, handoff, output] = keys.map(k => row[k]);
    assert(id > prev && start <= handoff && handoff <= output && done <= output,
      'Reordered frame or invalid timing');
    if (extended) {
      const fields = indices.map(k => row[k]);
      const [worker, mode, wait, dfs, , before, after, send, codec] = fields;
      // Independent microsecond rounding can move a boundary by one tick.
      assert(worker >= handoff - 1 && worker <= output + 1, 'Invalid worker start');
      assert(mode <= 3 && (mode || fields.slice(1).every(x => x === 0)), 'Invalid NVDEC mode or missing sample');
      assert(codec <= output - worker + 1 && Math.max(send, wait + dfs) <= codec + 1, 'Invalid codec interval');
      samples.push({ queue: Math.max(0, worker - handoff), worker: Math.max(0, output - worker),
        mode, wait, dfs, before, after, send, codec, post: Math.max(0, codec - send) });
    }
    if (i) holes += id - prev - 1;
    prev = id;
    start = handoff;
    done = output;
    return output - handoff;
  });
  // Keep the original ordinal across both halves, even if frame IDs jump.
  // The four boundary samples on each side have no complete local baseline.
  function centered(begin, end) {
    const samples = [];
    for (let i = begin + radius; i < end - radius; i++) {
      const local = median(times.slice(i - radius, i + radius + 1));
      samples.push({ i, excess: times[i] - local });
    }
    return samples;
  }
  const split = Math.floor(times.length / 2);
  const train = centered(0, split), test = centered(split, times.length);
  const excess = samples => median(samples.map(s => s.excess));
  const scores = Array.from({ length: period }, (_, phase) =>
    excess(train.filter(s => s.i % period === phase)));
  const phase = scores.indexOf(Math.max(...scores)); // smallest ordinal wins ties
  const target = test.filter(s => s.i % period === phase);
  const others = test.filter(s => s.i % period !== phase);
  const held = times.slice(split), adjusted = [...held];
  for (const s of target) adjusted[s.i - split] -= Math.max(0, s.excess);
  return {
    'Outputs': times.length,
    'Missing frame IDs': holes,
    'All outputs, ms': stats(times),
    'At most 1750 us': count(times, t => t <= 1750),
    'Over 3000 us': count(times, t => t > 3000),
    'Training outputs': split,
    'Chosen ordinal mod 20': phase,
    'Corresponding frame ID mod 20': holes ? 'NA' : rows[phase][keys[0]] % period,
    'Training median excess, us': scores[phase],
    'Held-out centered outputs, phase / others': `${target.length}/${others.length}`,
    'Held-out phase, ms': stats(target.map(s => times[s.i])),
    'Held-out others, ms': stats(others.map(s => times[s.i])),
    'Held-out median excess, phase / others, us': `${excess(target)}/${excess(others)}`,
    'Held-out phase with positive excess': count(target, s => s.excess > 0),
    'Held-out over 3000 us, phase / others':
      [target, others].map(group => count(group, s => times[s.i] > 3000)).join('/'),
    'All held-out outputs, ms': stats(held),
    'All held-out, positive phase excess removed, ms': stats(adjusted),
    'Lower bound if only the fitted phase can improve, ms':
      stats(held.map((t, i) => (i + split) % period === phase ? 0 : t)),
    ...(extended ? stages(samples, target, others) : {}),
  };
}

export function report(data) {
  assert(Array.isArray(data.runs) && data.runs.length, 'Expected a pacing comparison');
  const names = data.runs.map((run, i) => presets.includes(run.preset) ? run.preset : `Run ${i + 1}`);
  const results = data.runs.map(run => audit(data.decoded_columns, run.decoded));
  return [
    'Mean/p99 from Rust handoff through decoder output, including queueing and worker scheduling.',
    'Fit the largest median excess over a centered nine-output median on the first half only.',
    'Ordinal starts at 0 and continues across the split. Frame ID phase requires consecutive IDs.',
    'The what-if lowers only positive excess at the fitted phase. Half-window edges stay unchanged.',
    'The bound sets every fitted slot in the second half to zero, including its edges. Other outputs stay fixed.',
    'This retrospective comparison cannot identify a cause or predict a measured speedup.',
    ...(data.decoded_columns.includes('nvdec_mode') ? [
      'Worker timing covers all outputs. Codec and NVDEC rows omit unavailable samples (mode 0).',
      'Codec total includes send. After send is the difference. Wait and frequency scaling (DFS) can overlap codec time.',
    ] : ['Worker, codec and NVDEC timing are unavailable in this legacy recording.']),
    '', `| Metric | ${names.join(' | ')} |`, `|---|${'---:|'.repeat(names.length)}`,
    ...Object.keys(results[0]).map(key => `| ${key} | ${results.map(r => r[key]).join(' | ')} |`),
  ].join('\n');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const paths = process.argv.slice(2);
  if (!paths.length) {
    console.error('Usage: node scripts/switch-decode-phase.mjs pacing_1.json [pacing_2.json ...]');
    process.exitCode = 1;
  }
  for (const [i, path] of paths.entries()) {
    try {
      console.log(`Capture ${i + 1}\n${report(JSON.parse(readFileSync(path, 'utf8')))}\n`);
    } catch (error) {
      const reason = error instanceof assert.AssertionError ? error.message : 'Check the comparison file and format.';
      console.error(`Capture ${i + 1} failed. ${reason}`);
      process.exitCode = 1;
    }
  }
}
