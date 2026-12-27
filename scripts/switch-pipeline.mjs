// node scripts/switch-pipeline.mjs pacing_1.json [benchmark_2.json ...]
// Compare durations within each clock domain. Transport and owner epochs differ.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const limit = 25_000;
const pairs = (rows, fn) => rows.slice(1).map((b, i) => fn(rows[i], b));
const count = (rows, test) => rows.filter(test).length;

function summary(us) {
  if (!us.length) return 'NA';
  const ms = us.map(x => x / 1000);
  const mean = ms.reduce((a, b) => a + b, 0) / ms.length;
  ms.sort((a, b) => a - b);
  const i = (ms.length - 1) * 0.99, w = i % 1;
  const p99 = ms[Math.floor(i)] * (1 - w) + ms[Math.ceil(i)] * w;
  return `${mean.toFixed(3)}/${p99.toFixed(3)}`;
}

function trace(columns, rows, fields) {
  assert(Array.isArray(columns) && Array.isArray(rows) && rows.length >= 2,
    'Incomplete pipeline trace. Record at least two frames with all three timing logs.');
  const indices = fields.split(' ').map(name => columns.indexOf(name));
  assert(indices.every(i => i >= 0) && new Set(columns).size === columns.length, 'Invalid columns');
  let last = -1;
  return rows.map(row => {
    assert(Array.isArray(row) && row.length === columns.length, 'Invalid trace row');
    const values = indices.map(i => row[i]);
    assert(values.every(v => Number.isSafeInteger(v) && v >= 0), 'Invalid frame or timestamp');
    assert(values[0] > last, 'Repeated or reordered frame');
    last = values[0];
    return values;
  });
}

function audit(data, run, replay) {
  const manual = data.runs === undefined;
  const { fps, bitrate_kbps: kbps } = (manual ? data : run.report).profile;
  assert(fps === 60 && Number.isSafeInteger(kbps) && kbps > 0, 'Expected a 60 fps profile');
  // Older comparisons have only the network recorder's loss count.
  for (const stage of ['network', 'decoded', 'presented', 'mode']) {
    const dropped = run[`${stage}_dropped_rows`];
    if (stage !== 'network' && !manual && !data.trace_version && dropped === undefined) continue;
    assert(dropped === 0, `Incomplete ${stage} trace. Record a shorter run without recorder drops.`);
  }
  const modes = run.presentation_modes;
  if (manual || data.trace_version || modes !== undefined) {
    assert(Array.isArray(modes) && modes.length, 'Missing presentation modes. Record a new benchmark.');
    assert(modes.length === 1 && modes[0].preset === run.preset,
      'Mixed presentation modes. Keep one preset and display mode throughout the run.');
  }
  assert(['Extreme', 'Low Latency', 'Balanced', 'Smooth'].includes(run.preset),
    'Mixed or unknown preset. Record with one pacing preset.');
  const network = trace(data.network_columns, run.network_frames,
    'frame rtp_timestamp first_packet_us last_packet_us assembled_us repaired_packets')
    .map(([id, rtp, first, last, assembled, repairs]) => ({ id, rtp, first, last, assembled, repairs }));
  const decoded = trace(data.decoded_columns, run.decoded,
    'frame receive_us enqueue_us submitted_us decoded_us')
    .map(([id, first, assembled, start, done]) => ({ id, first, assembled, start, done }));
  // The presented trace calls owner handoff "assembled_us". It is decoded.submitted_us.
  const shown = trace(data.presented_columns, run.presented,
    'frame assembled_us decoded_us selected_us presented_us acquire_us fence_us present_us menu_open')
    .map(([id, start, done, select, end, acquire, fence, present, menu]) =>
      ({ id, start, done, select, end, acquire, fence, present, menu }));
  const packets = new Map(network.map(n => [n.id, n]));
  const outputs = new Map(decoded.map(d => [d.id, d]));
  for (const n of network) {
    assert(n.rtp <= 0xffffffff && n.first > 0 && n.first <= n.last && n.last <= n.assembled,
      'Invalid receiver timing');
  }
  for (const d of decoded) {
    assert(d.first > 0 && d.first <= d.assembled && d.start <= d.done, 'Invalid decoder timing');
    const n = packets.get(d.id);
    if (!n && (d.id < network[0].id || d.id > network.at(-1).id)) continue;
    assert(n && d.first === n.first && d.assembled === n.assembled, 'Missing or mismatched transport');
  }
  for (const p of shown) {
    assert(p.menu <= 1 && p.start <= p.done && p.done <= p.select && p.select <= p.end &&
      p.present <= p.end - p.select, 'Invalid submission timing');
    const d = outputs.get(p.id);
    if (!d && (p.id < decoded[0].id || p.id > decoded.at(-1).id)) continue;
    assert(d && p.start === d.start && p.done === d.done, 'Missing or mismatched decode');
  }
  assert(pairs(network, (a, b) => a.first <= b.first && a.assembled <= b.assembled).every(Boolean) &&
    pairs(decoded, (a, b) => a.start <= b.start && a.done <= b.done && a.assembled <= b.assembled).every(Boolean) &&
    pairs(shown, (a, b) => a.start <= b.start && a.done <= b.done && a.end <= b.select).every(Boolean),
    'Out-of-order timing');

  if (replay) {
    // Only a duration crosses clock domains. Omit unmatched boundary rows.
    const rows = decoded.filter(d => packets.has(d.id));
    replay.push(rows.length);
    for (const d of rows) {
      const first = d.start - (d.assembled - d.first);
      assert(first >= 0, 'Receiver span exceeds owner clock');
      replay.push([first, d.start, d.done, packets.get(d.id).rtp].join(' '));
    }
  }
  const matched = shown.filter(p => outputs.has(p.id));
  assert(matched.some(p => packets.has(p.id)), 'No overlapping traces');
  const span = p => outputs.get(p.id).assembled - outputs.get(p.id).first;
  const tails = shown.filter(p => p.select - p.done > 5000);
  const slow = shown.filter(p => p.end - p.select > 1000);
  const gaps = pairs(shown, (a, b) => ({ a, b, deadline: a.end + limit })).filter(g => g.b.end > g.deadline);
  const late = gaps.filter(({ b, deadline }) => b.start > deadline);

  // Disjoint interval observations, not causes. Avoid inferring a packet gap across skipped IDs.
  let unknown = 0, skipped = 0, short = 0, source = 0, first = 0, train = 0;
  for (const { a, b } of gaps) {
    const prev = packets.get(a.id), next = packets.get(b.id);
    if (!prev || !next) { unknown++; continue; }
    if (next.id !== prev.id + 1) { skipped++; continue; }
    const ticks = (next.rtp - prev.rtp) >>> 0;
    if (!ticks || ticks > 90_000) unknown++;
    else if (next.assembled - prev.assembled <= limit) short++;
    else if (ticks > 2250) source++; // 25 ms at 90 kHz
    else if (next.first - prev.first > limit) first++;
    else train++;
  }
  // Compare the two sides on the very same pictures. Only within-clock
  // differences can be added. Handoff overhead and scanout remain unknown.
  const common = matched.filter(p => packets.has(p.id) && !p.menu);
  const post = p => p.end - p.start;
  const decode = p => p.done - p.start;
  const total = p => span(p) + post(p);
  function parts(rows, label) {
    const sum = fn => rows.reduce((n, p) => n + fn(p), 0);
    const pct = (x, n) => n ? (100 * x / n).toFixed(1) + '%' : 'NA';
    return {
      [label + ' frames']: rows.length,
      [label + ' first packet to assembly']: summary(rows.map(span)),
      [label + ' handoff to decode']: summary(rows.map(decode)),
      [label + ' decode to submission']: summary(rows.map(p => p.end - p.done)),
      [label + ' handoff to submission']: summary(rows.map(post)),
      [label + ' approx. first packet to submission']: summary(rows.map(total)),
      [label + ' receive share of summed time']: pct(sum(span), sum(total)),
      [label + ' frames with receive longer than post-handoff']: pct(count(rows, p => span(p) > post(p)), rows.length),
    };
  }
  const steady = common.filter((p, i) => {
    const prev = common[i - 1];
    if (!prev || p.id !== prev.id + 1 || p.end - prev.end > limit) return false;
    const a = packets.get(prev.id), b = packets.get(p.id);
    const ticks = (b.rtp - a.rtp) >>> 0;
    return ticks >= 1440 && ticks <= 1566 && b.assembled - a.assembled <= limit;
  });
  const gapEnds = new Set(gaps.filter(({ a }) => !a.menu).map(({ b }) => b.id));
  const endings = common.filter(p => gapEnds.has(p.id));
  return {
    'Bitrate (kbps)': kbps,
    'Network / decoded / submitted frames': [network.length, decoded.length, shown.length].join(' / '),
    'Menu frames': count(shown, p => p.menu),
    'Missing IDs within network trace': network.at(-1).id - network[0].id + 1 - network.length,
    'Frames with packet repairs': count(network, n => n.repairs > 0),
    'First to last packet': summary(network.map(n => n.last - n.first)),
    'Last packet to assembly': summary(network.map(n => n.assembled - n.last)),
    'First packet to assembly': summary(network.map(n => n.assembled - n.first)),
    'Assembly interval': summary(pairs(network, (a, b) => b.assembled - a.assembled)),
    'Absolute difference of handoff and assembly intervals': summary(pairs(decoded,
      (a, b) => Math.abs((b.start - a.start) - (b.assembled - a.assembled)))),
    'Handoffs before previous decode completed': count(decoded, (d, i) => i && d.start < decoded[i - 1].done),
    'Handoff to decode (all outputs)': summary(decoded.map(d => d.done - d.start)),
    'Handoff to decode (submitted pictures)': summary(shown.map(p => p.done - p.start)),
    'Decode to selection': summary(shown.map(p => p.select - p.done)),
    'Selection to submission': summary(shown.map(p => p.end - p.select)),
    'Handoff to submission': summary(shown.map(p => p.end - p.start)),
    'Approx. first packet to submission': summary(matched.map(p => span(p) + (p.end - p.start))),
    'Submitted pictures with receiver span': matched.length,
    ...parts(common, 'Matched'),
    ...parts(steady, 'Steady'),
    ...parts(endings, 'After gap'),
    'Matched <=2 ms, receive / decode / post-handoff / approx. total': [span, decode, post, total]
      .map(fn => count(common, p => fn(p) <= 2000)).join(' / '),
    'Matched approx. first packet to decode': summary(common.map(p => span(p) + decode(p))),
    'Acquire': summary(shown.map(p => p.acquire)),
    'Fence wait': summary(shown.map(p => p.fence)),
    'Present call': summary(shown.map(p => p.present)),
    'Acquire longer than decode to submission': count(shown, p => p.acquire > p.end - p.done),
    'Decode to selection >5 ms': tails.length,
    'Of those, acquire >5 ms': count(tails, p => p.acquire > 5000),
    'Of those, fence >5 ms': count(tails, p => p.fence > 5000),
    'Selection to submission >1 ms': slow.length,
    'Interval between those selections': summary(pairs(slow, (a, b) => b.select - a.select)),
    'Present call >1 ms': count(shown, p => p.present > 1000),
    'Submission interval': summary(pairs(shown, (a, b) => b.end - a.end)),
    'Submission gaps >25 ms': gaps.length,
    'Next submitted picture decoded by deadline': count(gaps, ({ b, deadline }) => b.done <= deadline),
    'Handed off but undecoded': count(gaps, ({ b, deadline }) => b.start <= deadline && b.done > deadline),
    'Handoff after deadline': late.length,
    'Of late handoffs, approx. first packet by deadline': count(late,
      ({ b, deadline }) => outputs.has(b.id) && b.start - span(b) <= deadline),
    'Late handoffs lacking receiver span': count(late, ({ b }) => !outputs.has(b.id)),
    'Gaps ending with acquire or fence >5 ms': count(gaps, ({ b }) => b.acquire > 5000 || b.fence > 5000),
    'Gaps by assembly interval, unknown / nonadjacent IDs / <=25 ms': [unknown, skipped, short].join(' / '),
    'Assembly >25 ms, first crossed at RTP / first packet / assembly': [source, first, train].join(' / '),
  };
}

export function report(data, replay = false, ordinal = 1) {
  const runs = data.runs === undefined ? [data] : data.runs;
  assert(Array.isArray(runs) && runs.length, 'Expected a pacing comparison or a single benchmark');
  if (data.runs === undefined && !data.decoded && !data.presented) {
    assert.fail('Network-only benchmark. Record a new benchmark with per-frame timing or use Compare all 4.');
  }
  const rows = replay ? ['PIPELINE'] : null;
  const columns = runs.map(run => audit(data, run, rows));
  if (rows) return rows.join('\n');
  return [
    `| Capture ${ordinal} | ${runs.map(r => r.preset).join(' | ')} |`,
    `|---|${'---:|'.repeat(columns.length)}`,
    ...Object.keys(columns[0]).map(label => `| ${label} | ${columns.map(c => c[label]).join(' | ')} |`),
  ].join('\n');
}

function main(paths) {
  const replay = paths[0] === '--replay';
  if (replay) paths.shift();
  if (!paths.length || (replay && paths.length !== 1)) {
    console.error('Usage: node scripts/switch-pipeline.mjs [--replay] pacing.json [benchmark.json ...]');
    process.exit(1);
  }
  if (!replay) {
    console.log('Mean/p99 ms or counts. Each preset is a separate recording. Submission here means the timestamp after Present returns. Panel scanout is unmeasured.');
    console.log('Approximate first packet time assumes zero assembly-to-handoff delay. Absolute offset is unknown.');
    console.log('Decode includes queueing and worker scheduling. Acquire, fence and present can overlap the listed stages.');
    console.log('Gap deadline = previous submission +25 ms. The next submitted picture may skip other decoded pictures.');
    console.log('Matched = menu closed and all three logs present. Steady = adjacent matched IDs, 16–17.4 ms RTP and both assembly and submission intervals <=25 ms.');
    console.log('After gap = matched picture ending a >25 ms submission interval with menu closed at both ends.');
  }
  for (const [i, path] of paths.entries()) {
    try {
      const data = JSON.parse(readFileSync(path, 'utf8'));
      console.log((replay ? '' : '\n') + report(data, replay, i + 1));
    } catch (error) {
      const reason = error instanceof assert.AssertionError ? error.message : 'Check the file and capture format.';
      console.error(`Capture ${i + 1} failed. ${reason}`);
      process.exitCode = 1;
    }
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main(process.argv.slice(2));
}
