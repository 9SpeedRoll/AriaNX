// Read-only offline analysis. From the repository root run
// node scripts/switch-wifi-alpha21.mjs
// Add --phases to include the 2,000 individual 60 Hz scenarios in the JSON.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { createHash } from 'node:crypto';

const ids = ['1798345036968', '1798345647270'];
const mean = xs => xs.reduce((a, b) => a + b, 0) / xs.length;
const count = (xs, f) => xs.filter(f).length;
const diff = xs => xs.slice(1).map((v, i) => v - xs[i]);
const round = x => Math.round(x * 1000) / 1000;
const ms = us => round(us / 1000);
const index = xs => new Map(xs.map(x => [x[0], x]));
const over = x => x > 25000;

function summary(xs, scale = ms) {
  assert(xs.length && xs.every(Number.isFinite));
  const sorted = [...xs].sort((a, b) => a - b);
  function quantile(p) {
    const u = (xs.length - 1) * p, i = Math.floor(u);
    return sorted[i] + (u - i) * (sorted[Math.ceil(u)] - sorted[i]);
  }
  return {
    mean: scale(mean(xs)), median: scale(quantile(.5)), p99: scale(quantile(.99)),
    min: scale(sorted[0]), max: scale(sorted.at(-1))
  };
}

function intervals(times) {
  const gaps = diff(times);
  assert(gaps.every(x => x > 0));
  return { ...summary(gaps), over25: count(gaps, over), under8: count(gaps, x => x < 8000) };
}

// Use presented rows for fresh timing and IDs. Network and decode windows
// need not cover both edges of the presentation window.
function measure(run) {
  const { presented: p, decoded: d, network_frames: n, report: { stats, profile } } = run;
  assert.deepEqual([profile.width, profile.height, profile.fps, profile.codec, profile.bitrate_kbps],
    [1280, 720, 60, 'HEVC', 11000]);
  assert.equal(run.report.runtime.operation_mode, 'handheld');
  assert.equal(run.network_dropped_rows, 0);
  assert.equal(run.graphics.length, p.length);
  assert(run.graphics.every(g => g[0] === 1 && !g[12]));
  assert(p.every((v, i) => (!i || v[0] > p[i - 1][0]) && !v[8]
    && v[1] <= v[2] && v[2] <= v[3] && v[3] <= v[4]));
  const gaps = diff(p.map(v => v[4]));
  const skipped = p.at(-1)[0] - p[0][0] + 1 - p.length;
  const pipeline = summary(p.map(v => v[4] - v[1]));
  const fresh = intervals(p.map(v => v[4]));
  assert.equal(skipped, stats.queue_skipped_frames);
  assert.equal(fresh.over25, run.fresh.gaps_over_25ms);
  assert(Math.abs(pipeline.mean - run.fresh.pipeline_ms_mean) <= .00051);
  assert(Math.abs(pipeline.p99 - run.fresh.pipeline_ms_p99) <= .00051);
  const net = index(n);
  const hitches = [];
  for (const [i, gap] of gaps.entries()) {
    if (!over(gap)) continue;
    const a = p[i], b = p[i + 1], first = net.get(a[0]), last = net.get(b[0]);
    assert(first && last);
    hitches.push({
      frame: b[0], seconds: round((b[4] - p[0][4]) / 1e6), idStep: b[0] - a[0],
      packets: last[6], rtp: round((last[1] - first[1]) / 90),
      firstPacket: ms(last[3] - first[3]), assembly: ms(last[5] - first[5]),
      decode: ms(b[2] - a[2]), wait: ms(b[3] - b[2]), gap: ms(gap),
      next: i + 1 < gaps.length ? ms(gaps[i + 1]) : null
    });
  }
  const residual = p.map(v => v[3] - v[1] - v[5]);
  return {
    preset: run.preset, frames: p.length, seconds: round((p.at(-1)[4] - p[0][4]) / 1e6),
    pipeline, fresh, skipped,
    wait: summary(p.map(v => v[3] - v[2])), acquire: summary(p.map(v => v[5])),
    fence: summary(p.map(v => v[6])), gpuSnapshotMean: stats.gpu_render_ms.mean,
    acquireOver5: count(p, v => v[5] > 5000), handoffToSelectMinusAcquire: summary(residual),
    within300us: count(residual, x => Math.abs(x) <= 300),
    decodeIntervals: intervals(d.map(v => v[4])),
    assemblyIntervals: intervals(n.map(v => v[5])),
    rtpOver25: count(diff(n.map(v => v[1])), ticks => ticks > 2250),
    networkLoss: stats.network_dropped_frames, repairedRows: count(n, v => v[7] > 0),
    lightFrames: count(n, v => v[6] < 4), hitches
  };
}

function bursts(run, hitches) {
  const rows = run.network_frames;
  function group(predicate) {
    const frames = rows.filter(x => predicate(x[6]));
    return {
      frames: frames.length, hitches: count(hitches, v => predicate(v.packets)),
      span: summary(frames.map(v => v[5] - v[3])),
      inReceive: summary(frames.map(v => v[10] - v[9])),
      afterLast: summary(frames.map(v => v[5] - v[4]))
    };
  }
  assert(hitches.every(h => h.idStep === 1));
  return {
    atLeast30: group(x => x >= 30), tenToNineteen: group(x => x >= 10 && x <= 19),
    longDecode: count(hitches, v => v.decode > 25), longAssembly: count(hitches, v => v.assembly > 25),
    longFirstPacket: count(hitches, v => v.firstPacket > 25),
    nextUnder8: count(hitches, v => v.next !== null && v.next < 8),
    nextUnder13: count(hitches, v => v.next !== null && v.next < 13),
    cluster: count(hitches, v => v.seconds >= 20 && v.seconds < 25)
  };
}

// Approximate Extreme on the *same* decode sequence, including omitted IDs.
// No extra blocking. Preserve each frame's recorded selection-to-return cost.
function replay(run, wakeUs, defaultCost) {
  const p = index(run.presented), d = run.decoded;
  assert(diff(d.map(v => v[0])).every(n => n === 1));
  const rows = d.map(([id, , , handoff, done], i) => {
    const actual = p.get(id);
    if (actual) assert.equal(done, actual[2]);
    const cost = actual ? actual[4] - actual[3] : defaultCost;
    const ready = done + wakeUs + cost;
    if (i + 1 < d.length) assert(ready < d[i + 1][4]);
    return { id, ready, age: ready - handoff };
  });
  return {
    rows, pipeline: summary(rows.map(v => v.age)), fresh: intervals(rows.map(v => v.ready)),
    imputed: count(rows, v => !p.has(v.id))
  };
}

// Latest completed ID at each refresh. A common fixed delay from CPU return
// to eligibility only shifts phase. No feedback from display to acquisition.
function phase(low, extreme, rtp, phi, period) {
  const origin = low[4].ready, end = low.at(-4).ready;
  const state = () => ({ i: 0, holds: 0, skipped: 0, run: 0, longest: 0, hitches: 0 });
  const l = state(), x = state();
  function select(rows, s, at, include) {
    const prev = s.i;
    while (s.i + 1 < rows.length && rows[s.i + 1].ready <= at) s.i++;
    const id = rows[s.i].id;
    assert(rows[s.i].ready <= at && s.i < rows.length - 1);
    if (include) {
      if (prev === s.i) {
        if (!s.run) s.hitches++;
        s.holds++;
        s.longest = Math.max(s.longest, ++s.run);
      } else {
        s.run = 0;
        s.skipped += id - rows[prev].id - 1;
      }
    }
    return id;
  }
  let slots = 0, newer = 0, older = 0, gain = 0;
  for (let k = -1; origin + k * period + phi < end; k++) {
    const at = origin + k * period + phi;
    const a = select(low, l, at, k >= 0), b = select(extreme, x, at, k >= 0);
    if (k < 0) continue;
    slots++;
    newer += Number(b > a);
    older += Number(b < a);
    gain += (rtp.get(b)[1] - rtp.get(a)[1]) / 90;
  }
  return {
    phaseMs: phi / 1000, slots, newerPct: newer * 100 / slots, olderPct: older * 100 / slots,
    savedRtpMs: gain / slots, lowHolds: l.holds, extremeHolds: x.holds,
    lowSkipped: l.skipped, extremeSkipped: x.skipped,
    lowHitches: l.hitches, extremeHitches: x.hitches,
    lowLongestMs: (l.longest + 1) * period / 1000, extremeLongestMs: (x.longest + 1) * period / 1000
  };
}

function sweep(run, simulated, hz, n, includeRows = false) {
  const low = run.presented.map(v => ({ id: v[0], ready: v[4] }));
  const rtp = index(run.network_frames), period = 1e6 / hz;
  const rows = Array.from({ length: n }, (_, j) =>
    phase(low, simulated, rtp, (j + .5) * period / n, period));
  const stats = Object.fromEntries(Object.keys(rows[0]).slice(1).map(key =>
    [key, summary(rows.map(v => v[key]), round)]));
  const calm = rows.filter(v => v.extremeHolds - v.lowHolds <= 10);
  return {
    hz, n, ...stats, noAddedHolds: count(rows, v => v.extremeHolds <= v.lowHolds),
    bestMsWithAtMostTenExtraHolds: calm.length ? round(Math.max(...calm.map(v => v.savedRtpMs))) : null,
    rows: includeRows ? rows : undefined
  };
}

function controls() {
  const t = 1e6 / 60;
  const rows = Array.from({ length: 100 }, (_, id) => ({ id, ready: id * t }));
  const rtp = index(rows.map(v => [v.id, v.id * 1500]));
  const same = phase(rows, rows, rtp, 2000, t);
  assert.equal(same.newerPct + same.olderPct + same.lowHolds + same.extremeHolds, 0);
  const early = rows.map(v => ({ ...v, ready: v.ready - 6000 }));
  const lead = mean(Array.from({ length: 100 }, (_, i) =>
    phase(rows, early, rtp, (i + .5) * t / 100, t).newerPct));
  assert.equal(lead, 36);
  const late = rows.map(v => ({ ...v, ready: v.ready + (v.id === 31 ? 8000 : 0) }));
  const miss = phase(rows, late, rtp, 2000, t);
  assert.deepEqual([miss.extremeHolds, miss.extremeSkipped, miss.extremeHitches], [1, 1, 1]);
}

controls();
const captures = ids.map((id, i) => {
  const raw = readFileSync('dist/pacing-' + id + '/pacing_' + id + '.json');
  const trace = JSON.parse(raw);
  assert.equal(trace.triple_buffer, i === 1);
  assert.equal(trace.version, '2.0.0-alpha.20.test.8');
  assert.deepEqual(trace.runs.map(z => z.preset), ['Extreme', 'Low Latency', 'Balanced', 'Smooth']);
  assert.deepEqual(trace.presented_columns.slice(0, 5),
    ['frame', 'assembled_us', 'decoded_us', 'selected_us', 'presented_us']);
  return { id, images: i + 2, sha256: createHash('sha256').update(raw).digest('hex'),
    runs: trace.runs.map(measure), source: trace.runs };
});

const triple = captures[1], [extreme, low] = triple.source;
const [measuredExtreme, measuredLow] = triple.runs;
const wakeUs = Math.round(measuredExtreme.wait.median * 1000);
const missingCostUs = 220;
const { rows: check, ...validation } = replay(extreme, wakeUs, missingCostUs);
const { rows: simulated, ...model } = replay(low, wakeUs, missingCostUs);
const longGapIds = rows => rows.filter((v, i) => i && over(v.ready - rows[i - 1].ready)).map(v => v.id);
assert.deepEqual(longGapIds(check), measuredExtreme.hitches.map(h => h.frame));
assert.equal(validation.imputed, 0);
assert.equal(model.imputed, measuredLow.skipped);
assert.equal(validation.fresh.over25, measuredExtreme.fresh.over25);
assert(Math.abs(validation.pipeline.mean - measuredExtreme.pipeline.mean) < .01);
const prediction = sweep(low, simulated, 60, 2000, process.argv.includes('--phases'));
const sensitivity = [0, 150, 500].map(delay => {
  const alt = replay(low, delay, missingCostUs);
  const s = sweep(low, alt.rows, 60, 500);
  return { wakeUs: delay, meanNewerPct: s.newerPct.mean, meanSavedMs: s.savedRtpMs.mean,
    meanHolds: s.extremeHolds.mean, over25: alt.fresh.over25 };
});
console.log(JSON.stringify({
  hardware: captures.map(({ source, ...capture }) => capture),
  extremeBursts: bursts(extreme, measuredExtreme.hitches),
  model: { wakeUs, missingCostUs, validation, onLow: model, prediction, sensitivity,
    drift: sweep(low, simulated, 59.94, 500) }
}, null, 2));
