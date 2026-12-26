// node scripts/switch-timing-proof.mjs pacing_1.json [pacing_2.json ...]
// Independent audit of recorded frame timings. No mixed-clock subtraction.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const uint = n => Number.isSafeInteger(n) && n >= 0;
const sum = rows => rows.reduce((a, b) => a + b, 0);
const ms = us => (us / 1000).toFixed(3);
const share = (r, c) => (100 * r / (r + c)).toFixed(2) + '%';
const gaps = times => times.slice(1).map((x, i) => x - times[i]);
const limit = 25000;

function stats(values) {
  const sorted = [...values].sort((a, b) => a - b);
  const i = (sorted.length - 1) * 0.99, w = i % 1;
  const q = sorted[Math.floor(i)] * (1 - w) + sorted[Math.ceil(i)] * w;
  return ms(sum(values) / values.length) + '/' + ms(q);
}

// Grant arbitrary frame choice, even foreknowledge, but no repeated IDs.
// The jth smallest chosen duration cannot beat the jth smallest available.
export function fastest(spans, k) {
  assert(spans.every(uint) && uint(k) && k && k <= spans.length, 'Invalid retention count or span');
  const ordered = [...spans].sort((a, b) => a - b);
  let kept = 0, total = 0;
  // Allow a full microsecond of rounding in the target test.
  for (const span of ordered) {
    if (total + span > 2001 * (kept + 1)) break;
    total += span;
    kept++;
  }
  return { best: stats(ordered.slice(0, k)), kept, duration: sum(ordered.slice(0, k)) };
}

// Earliest endpoints L and original endpoints U are strictly increasing.
// With a delay budget b, a replacement must be in [L_i, U_i + b].
// Each break witnesses a disjoint block of transitions which must contain
// a gap, even if a different transition within that block is chosen.
export function schedules(ready, recorded, budget = 0, threshold = limit) {
  assert(ready.length && ready.length === recorded.length && uint(budget) && uint(threshold) && threshold,
    'Invalid schedule dimensions or budget');
  const latest = [], blocks = [];
  let anchor = 0;
  for (let i = 0; i < ready.length; ++i) {
    const end = recorded[i] + budget;
    assert(uint(ready[i]) && uint(recorded[i]) && uint(end) && ready[i] <= recorded[i] &&
      (!i || (ready[i] > ready[i - 1] && end > recorded[i - 1] + budget)), 'Invalid time bounds');
    if (!i || end <= latest[i - 1] + threshold) {
      anchor = i;
      latest.push(end);
    } else if (ready[i] <= latest[i - 1] + threshold) {
      latest.push(latest[i - 1] + threshold);
    } else {
      const excess = ready[i] - (recorded[anchor] + budget) - threshold * (i - anchor);
      assert(excess > 0 && (!blocks.length || anchor >= blocks.at(-1).end));
      blocks.push({ start: anchor, end: i, excess });
      anchor = i;
      latest.push(end);
    }
  }
  assert(gaps(latest).filter(g => g > threshold).length === blocks.length);
  // Without an upper bound, the unique componentwise earliest schedule
  // with zero long gaps follows by backwards induction. It also minimizes
  // the largest delay added to any recorded endpoint.
  const earliest = [...ready];
  let delay = 0;
  for (let i = ready.length - 1; i >= 0; --i) {
    if (i + 1 < ready.length) earliest[i] = Math.max(ready[i], earliest[i + 1] - threshold);
    delay = Math.max(delay, earliest[i] - recorded[i]);
  }
  assert(gaps(earliest).every(g => g > 0 && g <= threshold));
  assert((delay <= budget) === (blocks.length === 0));
  return { blocks, latest, earliest, delay };
}

function read(columns, rows, names) {
  assert(Array.isArray(columns) && new Set(columns).size === columns.length &&
    Array.isArray(rows) && rows.length, 'Missing or repeated columns or missing rows');
  const indices = names.split(' ').map(k => columns.indexOf(k));
  assert(indices.every(i => i >= 0), 'Missing field');
  let prev = -1;
  return rows.map(row => {
    assert(Array.isArray(row) && row.length === columns.length, 'Row width');
    const values = indices.map(i => row[i]);
    assert(values.every(uint) && values[0] > prev, 'Invalid timing or repeated frame');
    prev = values[0];
    return values;
  });
}

function audit(d, run) {
  const shown = read(d.presented_columns, run.presented,
    'frame assembled_us decoded_us selected_us presented_us present_us menu_open');
  assert(shown.every(([,h,w,s,p,t,m]) => h <= w && w <= s && s <= p && t <= p - s && m === 0),
    'Require ordered, menu-closed presentations throughout');
  const decoded = read(d.decoded_columns, run.decoded, 'frame receive_us enqueue_us submitted_us decoded_us');
  const byId = new Map(decoded.map(([id,f,a,h,w]) => {
    assert(f > 0 && f <= a && h <= w, 'Invalid decode');
    return [id, { f, a, h, w }];
  }));
  let pool, trains, source;
  if (d.network_columns || run.network_frames) {
    assert(run.network_dropped_rows === 0, 'Recorder overflow or missing count');
    const raw = read(d.network_columns, run.network_frames, 'frame first_packet_us assembled_us last_packet_us rtp_timestamp data_packets repaired_packets');
    source = new Map();
    trains = raw.map(([,f,,last]) => last - f);
    pool = new Map(raw.map(([id,f,a,last,rtp,packets,repairs]) => {
      assert(rtp <= 0xffffffff && packets && repairs <= packets, 'Invalid RTP or packet count');
      source.set(id, { rtp, packets, repairs, train: last - f, tail: a - last });
      const row = byId.get(id);
      assert(f > 0 && f <= last && last <= a && (!row || (f === row.f && a === row.a)), 'Receiver mismatch');
      return [id, a - f];
    }));
    for (const [id] of decoded) {
      assert(pool.has(id) || id < raw[0][0] || id > raw.at(-1)[0], 'Interior receiver hole');
    }
  }
  const matched = [];
  for (const [id,h,w,s,p,t] of shown) {
    const row = byId.get(id);
    assert(row || id < decoded[0][0] || id > decoded.at(-1)[0], 'Interior decoder hole');
    if (!row) continue;
    assert(row.h === h && row.w === w, 'Handoff or decode mismatch');
    if (pool && !pool.has(id)) continue;
    matched.push({ r: row.a - row.f, c: p - h, p, s: s - h, t, ...source?.get(id) });
  }
  assert(matched.length >= 2, 'No matching frames');
  const k = matched.length;
  const r = sum(matched.map(x => x.r)), c = sum(matched.map(x => x.c));
  const bins = Array.from({ length: 6 }, () => [0, 0]);
  for (const x of matched) {
    const j = Math.min(5, Math.floor(6 * (x.p - matched[0].p) / (matched.at(-1).p - matched[0].p || 1)));
    bins[j][0] += x.r;
    bins[j][1] += x.c;
  }
  const leave = bins.map(([a,b]) => (r - a) / (r + c - a - b)).sort((x,y) => x - y);
  // GPU issue is between selection and the start of the present call.
  // Allow one microsecond in either direction for clock quantization.
  const earliestCommand = sum(matched.map(x => Math.max(0, x.s - 1)));
  const latestCommand = sum(matched.map(x => x.c - x.t + 1));
  const n = fn => matched.filter(fn).length;
  const H = shown.map(x => x[1]), D = shown.map(x => x[2]), P = shown.map(x => x[4]);
  const fit = schedules(D, P);
  // Only the RTP step determines this subset. Never filter by assembly or
  // presentation latency when testing whether a gap could be eliminated.
  const regular = source && shown.slice(1).flatMap(([id,h,w,,p],i) => {
    const prev = shown[i][0];
    if (prev + 1 !== id || !source.has(prev) || !source.has(id)) return [];
    const ticks = (source.get(id).rtp - source.get(prev).rtp) >>> 0;
    return ticks >= 1440 && ticks <= 1566 ? [[p-P[i], w-P[i], h-P[i]]] : [];
  });
  const later = P.findIndex(t => t - P[0] >= 5_000_000);
  const suffix = later < 0 ? null : schedules(D.slice(later), P.slice(later));
  const long = times => gaps(times).filter(g => g > limit).length;
  const best = pool && fastest([...pool.values()], k);
  const train = trains && fastest(trains, k);
  const fixed = matched.filter(x => x.packets === 20 && !x.repairs).map(x => x.train);
  return {
    'Matched / recorded completions': k + '/' + P.length,
    'Receive / post-handoff sums (us)': r + '/' + c,
    'Receive share': share(r, c),
    'Matched first to last mean/p99 (ms)': pool ? stats(matched.map(x => x.train)) : 'NA',
    'Matched last to assembly mean/p99 (ms)': pool ? stats(matched.map(x => x.tail)) : 'NA',
    'Total data shards / repaired frames': pool ? sum(matched.map(x => x.packets)) + '/' + n(x => x.repairs > 0) : 'NA',
    '20 data shards without repairs, frames / mean/p99 (ms)': fixed.length ? fixed.length + ' / ' + stats(fixed) : 'NA',
    '20 data shards without repairs, min/max (ms)': fixed.length
      ? ms(Math.min(...fixed)) + '/' + ms(Math.max(...fixed)) : 'NA',
    'Receive share ending at GPU issue, excluding bridge':
      share(Math.max(0, r-k), latestCommand) + ' to ' + share(r+k, earliestCommand),
    'Leave one of six blocks out, share range': [leave[0], leave[5]].map(x => (100 * x).toFixed(2)).join('–') + '%',
    'Receive minus post-handoff mean (ms)': ms((r-c)/k),
    'Available receiver frames': pool?.size ?? 'NA',
    'Fastest k first to last mean/p99 (ms)': train?.best ?? 'NA',
    'Fastest k first to last sum (us)': train?.duration ?? 'NA',
    'Most frames with mean first to last <=2 ms (+1 us tolerance)': train?.kept ?? 'NA',
    'Fastest k receive mean/p99 (ms)': best?.best ?? 'NA',
    'Most frames with mean receive <=2 ms (+1 us tolerance)': best?.kept ?? 'NA',
    'First packet to command issue lower bound mean/p99 (ms)': stats(matched.map(x => x.r + x.s)),
    'Handoff to commands <=2 ms, certain / possible': n(x => x.c - x.t < 2000) + '/' + n(x => x.s <= 2000),
    'Handoff to post-present stamp <=2 ms': n(x => x.c <= 2000),
    'Gaps >25 ms, recorded / immediate at decode': long(P) + '/' + long(D),
    'Forced single transitions': D.filter((t,i) => i && t - P[i - 1] > limit).length,
    'Regular RTP pairs / gaps / forced / forced with free decode': regular
      ? [regular.length, ...[0,1,2].map(j => regular.filter(row => row[j] > limit).length)].join(' / ') : 'NA',
    'Omit first 5 s, gaps / minimum / required delay for zero (ms)': suffix === null ? 'NA' : [
      long(P.slice(later)), suffix.blocks.length, ms(suffix.delay),
    ].join(' / '),
    'Minimum gaps for 0 / 2 / 5 / 16.667 ms delay allowance': [0,2000,5000,16667].map(b => schedules(D,P,b).blocks.length).join(' / '),
    'Minimum gaps, no delay, free decode too': schedules(H,P).blocks.length,
    'Minimum worst added delay to remove all gaps (ms)': ms(fit.delay),
    'Earliest no-gap handoff age mean/p99 (ms)': stats(fit.earliest.map((t,i) => t-H[i])),
    'Recorded handoff age mean/p99 (ms)': stats(P.map((t,i) => t-H[i])),
    'Recorded interval mean/p99 (ms)': stats(gaps(P)),
    'Immediate at decode interval mean/p99 (ms)': stats(gaps(D)),
  };
}

export function report(data, ordinal = 1) {
  const modes = ['Extreme', 'Low Latency', 'Balanced', 'Smooth'];
  assert(data.runs?.length === modes.length && data.runs.every((r,i) => r.preset === modes[i]),
    'Expected the four standard modes');
  const runs = data.runs.map(run => audit(data, run));
  return [
    `| Recording ${ordinal} | ${modes.join(' | ')} |`,
    '|---|---:|---:|---:|---:|',
    ...Object.keys(runs[0]).map(key => `| ${key} | ${runs.map(r => r[key]).join(' | ')} |`),
  ].join('\n');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const paths = process.argv.slice(2);
  if (!paths.length) {
    console.error('Usage: node scripts/switch-timing-proof.mjs pacing_1.json [pacing_2.json ...]');
    process.exitCode = 1;
  }
  console.log('Fixed arrivals for receive bounds. Fixed picture order for gap bounds. Times end after Present returns, before any verified scanout.');
  for (const [i,path] of paths.entries()) {
    try {
      console.log('\n' + report(JSON.parse(readFileSync(path, 'utf8')), i + 1));
    } catch (error) {
      console.error(`Recording ${i + 1} failed. ${error instanceof assert.AssertionError ? error.message : 'Check input file and format.'}`);
      process.exitCode = 1;
    }
  }
}
