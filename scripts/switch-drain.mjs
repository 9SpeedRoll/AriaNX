// node scripts/switch-drain.mjs drain_1.json [drain_2.json ...]
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const presets = ['Extreme', 'Low Latency'];
const ms = us => Math.abs(us) < 0.5 ? '0.000' : (us / 1000).toFixed(3);
const uint = v => Number.isSafeInteger(v) && v >= 0;
const median = values => quantile(values, 0.5);
const metric = pair => pair?.map(ms).join('/') ?? 'NA';
const optionalStats = values => values.length ? stats(values) : null;
function quantile(values, q) {
  const sorted = [...values].sort((a, b) => a - b);
  const i = (sorted.length - 1) * q, w = i % 1;
  return sorted[Math.floor(i)] * (1 - w) + sorted[Math.ceil(i)] * w;
}

function stats(values) {
  return [values.reduce((s, v) => s + v, 0) / values.length, quantile(values, 0.99)];
}

function trace(columns, rows, fields, native = false) {
  const required = fields.split(' ');
  assert(Array.isArray(columns) && new Set(columns).size === columns.length &&
    required.every(k => columns.includes(k)), 'Missing or duplicate trace columns');
  assert(Array.isArray(rows), 'Missing trace rows');
  let last = -1;
  return rows.map(row => {
    assert(Array.isArray(row) && row.length === columns.length && row.every(Number.isSafeInteger),
      'Invalid trace row');
    const r = Object.fromEntries(columns.map((key, i) => [key, row[i]]));
    if (native) return r; // Retired IDs can repeat or arrive out of order.
    assert(r.frame > last && required.every(k => uint(r[k])), 'Invalid or reordered trace');
    last = r.frame;
    return r;
  });
}

// The two tick domains share a nominal 32:1 rate. CPU timestamps bracket a
// separate GPU clock read. Never assume a common epoch or use retirement as
// the GPU completion time. Reject contradictory or stale calibrations.
function gpuTrace(d, flags) {
  const fields = 'submission_id frame kind cmd_slot image_slot prepare_reuses acquire_start_tick acquire_end_tick ' +
    'submit_start_tick submit_end_tick present_start_tick present_end_tick fence_start_tick fence_end_tick ' +
    'gpu_start_tick gpu_end_tick calibration_start_tick calibration_gpu_tick calibration_end_tick dropped';
  let rows = [];
  // A failed GPU export must not suppress the independent owner observations.
  try {
    if (!d.gpu?.length) flags.add('GPU trace unavailable');
    else rows = trace(d.gpu_columns, d.gpu, fields, true).sort((a, b) => a.submission_id - b.submission_id);
  } catch (err) {
    if (!(err instanceof assert.AssertionError)) throw err;
    flags.add('malformed GPU trace');
  }
  const fresh = new Map(), cpu = ticks => ticks / 19.2;
  if (d.gpu_dropped || rows.some((r, i) => r.dropped || (i && r.submission_id !== rows[i - 1].submission_id + 1)))
    flags.add('GPU trace loss');
  const sync = rows.filter(r => r.calibration_gpu_tick > 0 && r.calibration_start_tick > 0 &&
    r.calibration_end_tick >= r.calibration_start_tick).map(r => {
    const mid = (r.calibration_start_tick + r.calibration_end_tick) / 2;
    return { mid, offset: mid - r.calibration_gpu_tick / 32, radius: (r.calibration_end_tick - r.calibration_start_tick) / 2 };
  });
  if (!sync.length) flags.add('GPU calibration unavailable');
  const offsets = sync.map(c => c.offset);
  const spread = sync.length ? cpu(Math.max(...offsets) - Math.min(...offsets)) : null;
  if (sync.length && cpu(Math.max(...sync.map(c => c.offset - c.radius)) -
      Math.min(...sync.map(c => c.offset + c.radius))) > 100) flags.add('GPU clock drift');
  let usable = 0, measured = 0;
  for (const r of rows) {
    if (r.kind === 1) {
      if (fresh.has(r.frame)) flags.add('duplicate fresh GPU frame');
      fresh.set(r.frame, r);
    }
    if (r.kind < 1 || r.kind > 5 || ![0, 1].includes(r.cmd_slot) || ![0, 1].includes(r.image_slot) ||
        r.prepare_reuses < 0 || r.submission_id < 1 || r.acquire_start_tick < 0 ||
        !(r.submit_start_tick > 0 && r.submit_start_tick <= r.submit_end_tick &&
        r.submit_end_tick <= r.present_start_tick && r.present_start_tick <= r.present_end_tick &&
        r.present_end_tick <= r.fence_start_tick && r.fence_start_tick <= r.fence_end_tick &&
        r.acquire_start_tick <= r.acquire_end_tick && r.acquire_end_tick <= r.submit_start_tick)) {
      flags.add('invalid GPU submission');
      continue;
    }
    r.observed = cpu(r.fence_end_tick - r.submit_start_tick);
    r.submitToReturn = cpu(r.present_end_tick - r.submit_start_tick);
    if (!r.gpu_start_tick && !r.gpu_end_tick) continue;
    measured++;
    if (r.gpu_start_tick <= 0 || r.gpu_end_tick <= r.gpu_start_tick) {
      flags.add('invalid GPU counters');
      continue;
    }
    r.work = cpu((r.gpu_end_tick - r.gpu_start_tick) / 32);
    const distance = c => Math.abs(c.mid - r.submit_start_tick);
    const syncAt = sync.reduce((best, c) => !best || distance(c) < distance(best) ? c : best, null);
    if (!syncAt || cpu(distance(syncAt)) > 2e6 || cpu(syncAt.radius) > 200 || flags.has('GPU clock drift')) continue;
    const start = cpu(r.gpu_start_tick / 32 + syncAt.offset - r.submit_start_tick);
    const uncertainty = cpu(syncAt.radius) + 1;
    if (start < -uncertainty || start + r.work > r.observed + uncertainty) {
      flags.add('GPU clock bounds');
      continue;
    }
    r.delay = start;
    r.uncertainty = uncertainty;
    usable++;
  }
  const calibration = sync.length ? `${sync.length} clock pairs, offset span ${ms(spread)} ms, worst bracket ±${ms(cpu(Math.max(...sync.map(c => c.radius))))} ms`
    : 'no usable clock pairs';
  return { rows, fresh, summary: `GPU submissions ${rows.length}, usable timestamps ${usable}/${measured}, ${calibration}.` };
}

function gpuWindow(rows, gpu, decoded, flags) {
  const samples = [];
  let ready = 0, later = 0, reuses = 0, unknown = 0;
  for (const p of rows) {
    const r = gpu.fresh.get(p.frame);
    if (!r) {
      flags.add('missing fresh GPU submission');
      continue;
    }
    samples.push(r);
    if (r.prepare_reuses > 0) reuses++;
    if (r.submitToReturn > p.presented_us - p.selected_us + 2) {
      flags.add('GPU row outside owner interval');
      continue;
    }
    const next = decoded.get(p.frame + 1);
    if (!next || r.delay === undefined) continue;
    // S ≤ submit start ≤ native return ≤ P. Bound the offset between the
    // owner epoch and the CPU timer. Decoder output precedes publication.
    if (p.selected_us + r.delay - r.uncertainty > next.decoded_us) ready++;
    else if (p.presented_us - r.submitToReturn + r.delay + r.uncertainty < next.decoded_us) later++;
    else unknown++;
  }
  const dist = k => optionalStats(samples.map(r => r[k]).filter(Number.isFinite));
  const n = samples.filter(r => r.delay !== undefined).length;
  return { n, delay: dist('delay'), work: dist('work'), observed: dist('observed'), reuses, ready, later, unknown };
}

function marker(d, key, shown, gpu, flags) {
  const m = d[key], isRefill = key === 'refill';
  const label = isRefill ? 'Refill' : 'Initial restore';
  const expected = !isRefill || d.arm === 'skip';
  const native = gpu.rows.filter(r => r.kind === (isRefill ? 3 : 5));
  if (native.length !== Number(!!m?.submitted) || (native.length && native[0].frame !== m?.frame))
    flags.add(key + ' GPU mismatch');
  if (!m) {
    if (isRefill && d.event) flags.add('missing refill');
    return null;
  }
  assert(typeof m.attempted === 'boolean' && typeof m.submitted === 'boolean' &&
    (!m.submitted || m.attempted) && (expected || !m.attempted), 'Invalid ' + key + ' action');
  const at = shown.findIndex(p => p.frame === m.frame);
  assert(at >= 0 && shown[at].presented_us === m.presented_us && at + 1 < shown.length,
    label + ' marker disagrees with fresh return');
  const next = shown[at + 1];
  if (expected && !m.submitted) flags.add('incomplete ' + key);
  const g = native[0], prior = gpu.fresh.get(m.frame), after = gpu.fresh.get(next.frame);
  let kind = m.submitted ? 'repeat' : expected ? 'missing repeat' : 'sham';
  if (g && prior && after) {
    if (g.submission_id !== prior.submission_id + 1 || g.submission_id + 1 !== after.submission_id ||
        g.present_end_tick <= prior.present_end_tick || g.present_end_tick >= after.present_end_tick)
      flags.add(key + ' GPU ordering');
    kind += ' at native +' + ms((g.present_end_tick - prior.present_end_tick) / 19.2) + ' ms';
  }
  return { ...m, next, line: `${label} frame ${m.frame}, ${kind}. Next fresh ID ${next.frame}, gap ${ms(next.presented_us - m.presented_us)} ms.` };
}

function window(rows, gpu, decoded, flags) {
  assert(rows.length, 'Empty analysis window');
  const gaps = rows.map(p => p.gap);
  return {
    n: rows.length,
    age: stats(rows.map(p => p.presented_us - p.assembled_us)),
    wait: stats(rows.map(p => p.selected_us - p.decoded_us)),
    gap: stats(gaps), max: Math.max(...gaps), hitches: gaps.filter(g => g > 25000).length,
    acquire: stats(rows.map(p => p.acquire_us)), fence: stats(rows.map(p => p.fence_us)),
    source: median(rows.map(p => p.phase)),
    // On the same IDs, changes in mean age equal changes in return minus handoff.
    handoff: rows.reduce((s, p) => s + p.handoff, 0) / rows.length,
    relative: rows.reduce((s, p) => s + p.relative, 0) / rows.length,
    selection: rows.reduce((s, p) => s + p.relative + p.selected_us - p.presented_us, 0) / rows.length,
    gpu: gpu && gpuWindow(rows, gpu, decoded, flags),
  };
}

// Isolate the final RCAS diagnostic from the reversible timing experiment.
// graphics.rcas changes on the first fresh draw after the 31.5 s boundary.
function tailControl(data, run, shown, gpu) {
  const start = shown[0]?.presented_us;
  const idx = data.graphics_columns?.indexOf('rcas') ?? -1;
  if (!run.graphics || idx < 0 || !shown.length || !run.network_frames || !data.network_columns)
    return 'RCAS control unavailable.';
  const pivot = shown.findIndex((p, i) => p.presented_us >= start + 31.4e6 &&
    run.graphics[i - 1]?.[idx] === 1 && run.graphics[i]?.[idx] === 0);
  if (pivot < 1 || shown[pivot].presented_us > start + 31.8e6)
    return 'RCAS control unavailable. No on → off request at 31.5 s.';
  const network = new Map(run.network_frames.map(n => [n[data.network_columns.indexOf('frame')],
    n[data.network_columns.indexOf('rtp_timestamp')]]));
  const t = shown[pivot].presented_us, anchor = network.get(shown[pivot].frame);
  // Compare two equal 2.8-second windows. Keep the transition gap separate.
  const flags = new Set(), rows = [[], []];
  const retired = data.graphics_columns.indexOf('retired_gpu_us');
  const sharpen = data.graphics_columns.indexOf('retired_sharpen_us');
  const sampled = [0, 0], sharpened = [0, 0];
  if (run.network_dropped_rows) flags.add('network trace loss');
  for (const [i, p] of shown.entries()) {
    const dt = p.presented_us - t;
    if (dt < -2.8e6 || dt > 2.8e6 || i === pivot) continue;
    const prev = shown[i - 1], rtp = network.get(p.frame);
    if (!prev || !uint(rtp) || !uint(anchor)) return 'RCAS control incomplete.';
    const g = run.graphics[i], side = Number(i > pivot);
    if (g?.[idx] !== Number(i < pivot)) flags.add('RCAS request changed');
    // Retired pass counters can describe earlier draws in either slot. Keep
    // this cross-check independent of timing for the current submission.
    if (Math.abs(i - pivot) > 2 && sharpen >= 0 && g?.[retired] > 0) {
      sampled[side]++;
      if (g[sharpen] > 0) sharpened[side]++;
    }
    if (p.menu_open || p.frame !== prev.frame + 1) flags.add('menu or extra skipped IDs');
    const ticks = (rtp - anchor) | 0;
    rows[side].push({ ...p, gap: p.presented_us - prev.presented_us,
      phase: (ticks - (p.frame - shown[pivot].frame) * 1500) * 1000 / 90,
      handoff: p.assembled_us - t - ticks * 1000 / 90, relative: dt - ticks * 1000 / 90 });
  }
  if (rows.some(w => w.length < 158)) return 'RCAS control incomplete or sparse.';
  const [on, off] = rows.map(w => window(w, gpu, new Map(), flags));
  if (Math.abs(off.source - on.source) > 2000 || Math.abs(off.handoff - on.handoff) > 2000)
    flags.add('source or handoff timing shifted');
  const coverage = sampled.map((n, i) => n ? sharpened[i] + '/' + n : 'NA').join(' → ');
  if (sampled[0] && !sharpened[0]) flags.add('no sharpening observed with RCAS requested');
  if (sharpened[1]) flags.add('sharpening observed with RCAS off');
  return `RCAS on → off requested. GPU work ${metric(on.gpu.work)} → ${metric(off.gpu.work)}, age ${metric(on.age)} → ${metric(off.age)}, ` +
    `gap ${metric(on.gap)} → ${metric(off.gap)} ms, >25 ${on.hitches} → ${off.hitches}, ` +
    `transition gap ${ms(t - shown[pivot - 1].presented_us)} ms, Δselection−RTP ${ms(off.selection - on.selection)}, ` +
    `Δreturn−RTP ${ms(off.relative - on.relative)} ms, retired sharpening ${coverage} (retirement can lag, cutover ±2 excluded).` +
    (flags.size ? ' Check ' + [...flags].join(', ') + '.' : '');
}

function baselineRecovery(rows, before, refillDt) {
  // Measure time to return to the original wait, even if it happens prior to
  // refill. Two consecutive one-second bins limit single-frame false alarms.
  const bins = Array.from({ length: 10 }, () => []);
  for (const p of rows) {
    const i = Math.ceil((p.dt - refillDt) / 1e6) + 1;
    if (bins[i]) bins[i].push(p.selected_us - p.decoded_us);
  }
  const match = bins.map(v => v.length >= 55 && Math.abs(stats(v)[0] - before.wait[0]) <= 1000);
  const at = match.findIndex((v, i) => v && match[i + 1] && i !== 1);
  if (at === 0) return 'Wait already within 1 ms of baseline for two seconds before refill.';
  return at < 0 ? 'Baseline wait not recovered for two consecutive seconds within 8 s.'
    : `Returned to baseline wait at refill +${at - 2} s (within 1 ms for two seconds).`;
}

// Keep observations when a preceding omission might prevent the next trigger.
// Use only fully covered seconds, with a minimum count close to 60 fps.
function waitHistory(shown, origin, marked) {
  if (!shown.length) return [];
  const count = Math.min(60, Math.floor((shown.at(-1).presented_us - origin) / 1e6));
  const buckets = Array.from({ length: count }, () => []);
  for (const p of shown) {
    const bucket = buckets[Math.floor((p.presented_us - origin) / 1e6)];
    if (bucket && !p.menu_open && p.decoded_us <= p.selected_us) bucket.push(p.selected_us - p.decoded_us);
  }
  const means = buckets.map(b => b.length >= 55 ? b.reduce((s, v) => s + v, 0) / b.length : NaN);
  const label = marked ? 'event' : 'first return';
  const lines = [`D→S by second from ${label} (mean ms, – sparse): ${means.map(v =>
    Number.isFinite(v) ? (v / 1000).toFixed(2) : '–').join(' ')}`];
  if (!marked) return lines;
  const start = means.findIndex((v, i) => i >= 1 && v < 1000 && means[i + 1] < 1000);
  if (start < 0) return lines;
  let end = start + 2;
  while (means[end] < 1000) end++;
  const high = means.findIndex((v, i) => i >= end && v >= 3000 && means[i + 1] >= 3000);
  const tail = end === means.length ? 'still low at last full second'
    : high < 0 ? 'no sustained high wait observed afterward' : `high again at +${high} s`;
  lines.push(`Low wait from +${start} s through +${end} s, ${tail}.`);
  return lines;
}

function trial(data, run) {
  const { event: e, arm, status, version } = run.drain;
  const reversible = version === 3;
  assert(reversible || version === undefined, 'Unknown drain schema');
  const shown = trace(data.presented_columns, run.presented,
    'frame assembled_us decoded_us selected_us presented_us acquire_us fence_us menu_open');
  const history = reversible ? shown.filter(p => p.presented_us - shown[0].presented_us < 31.5e6) : shown;
  const flags = new Set(), notes = [];
  const gpu = reversible && gpuTrace(run.drain, flags);
  const restore = gpu && marker(run.drain, 'restore', shown, gpu, flags);
  const refill = gpu && marker(run.drain, 'refill', shown, gpu, flags);
  if (gpu) {
    notes.push(gpu.summary);
    if (restore) {
      notes.push(restore.line);
      const age = restore.presented_us - shown[0].presented_us;
      if (age < 2e6 || age > 3e6) flags.add('initial restore outside window');
    }
    if (refill) notes.push(refill.line);
    notes.push(tailControl(data, run, shown, gpu));
    const gaps = shown.slice(1).map((p, i) => p.presented_us - shown[i].presented_us);
    if (gaps.length) notes.push(`Full trial fresh gap ${metric(stats(gaps))} ms, >25 ${gaps.filter(v => v > 25000).length}, max ${ms(Math.max(...gaps))} ms.`);
  }
  if (e === null) {
    if (gpu && shown.length) {
      const usable = shown.filter(p => !p.menu_open && p.presented_us >= shown[0].presented_us + 4e6 &&
        p.presented_us < shown[0].presented_us + 31.5e6);
      const g = gpuWindow(usable, gpu, new Map(), flags);
      notes.push(`Pre-RCAS GPU after 4 s. Calibrated ${g.n}, submit→GPU start ${metric(g.delay)}, work ${metric(g.work)} ms.`);
    }
    const reason = {
      insufficient_video: 'Insufficient video',
      no_stable_window: 'No stable window',
      low_wait: 'Already low wait',
    }[status] ?? 'Check scene motion and timing';
    return { history: [...notes, ...flags, ...waitHistory(history, shown[0]?.presented_us, false)],
      error: 'No eligible event. ' + reason };
  }
  assert(status === undefined || status === 'triggered', 'Event and trigger status disagree');
  assert(e && [e.frame, e.submitted_us, e.decoded_us, e.selected_us].every(uint) &&
    e.submitted_us <= e.decoded_us && e.decoded_us <= e.selected_us &&
    typeof e.prepared === 'boolean', 'Malformed event');
  assert(run.report?.profile?.fps === 60, 'Expected a 60 fps stream');
  assert(run.network_dropped_rows === 0, 'Dropped network trace rows');
  const net = trace(data.network_columns, run.network_frames, 'frame rtp_timestamp assembled_us');
  const decoded = trace(data.decoded_columns, run.decoded, 'frame submitted_us decoded_us');
  const packets = new Map(net.map(r => [r.frame, r]));
  const outputs = new Map(decoded.map(r => [r.frame, r]));
  const output = outputs.get(e.frame), anchor = packets.get(e.frame);
  assert(output && anchor && output.submitted_us === e.submitted_us &&
    output.decoded_us === e.decoded_us, 'Event does not match network and decoder traces');
  const at = shown.findIndex(p => p.frame >= e.frame);
  const skip = arm === 'skip';
  assert(at > 0 && shown[at - 1].frame === e.frame - 1 &&
    shown[at].frame === e.frame + Number(skip) && shown[at - 1].presented_us <= e.selected_us &&
    (skip ? shown[at].selected_us > e.selected_us : shown[at].selected_us === e.selected_us),
    'Event and surrounding presented IDs/timestamps disagree');
  const t = e.selected_us;
  const elapsed = t - shown[0].presented_us;
  if (e.mean_wait_us !== undefined) {
    const wait = shown.slice(at - 120, at).reduce((s, p) => s + p.selected_us - p.decoded_us, 0);
    assert(at >= 120 && Math.floor(wait / 120) === e.mean_wait_us, 'Trigger history disagrees');
  }
  const span = reversible ? 7 : 10;
  const refillDt = refill ? refill.presented_us - t : 0;
  if (refill && (refillDt < 10e6 || refillDt > 11e6)) flags.add('refill outside window');
  const end = refillDt + (span + 1) * 1e6;
  assert(shown[0].presented_us < t - span * 1e6 && shown.at(-1).presented_us >= t + end,
    'Incomplete pre/post coverage');
  if (reversible) {
    if (elapsed < (restore ? 10e6 : 8e6) || elapsed > 12e6 ||
        (restore && t - restore.presented_us < 7.25e6)) flags.add('event outside trigger window');
    if (e.mean_wait_us < 3000 || e.selected_us - e.decoded_us < 1000) flags.add('low trigger wait');
    if (skip && gpu.fresh.has(e.frame)) flags.add('omitted ID reached GPU');
    const first = gpu.fresh.get(shown[at].frame);
    if (skip && first) {
      notes.push(`First fresh after omission ID ${first.frame}, submission ${first.submission_id}, image ${first.image_slot}, reuses ${first.prepare_reuses}.`);
    }
  } else if (elapsed < 12.5e6 || elapsed > 17.5e6) flags.add('event outside trigger window');
  if (!e.prepared) flags.add('unprepared event');
  if (run.graphics) assert(run.graphics.length === shown.length, 'Unaligned graphics rows');
  const clocks = new Set(), settings = new Set();
  const rows = [];
  for (const [i, p] of shown.entries()) {
    const prev = shown[i - 1];
    assert(p.assembled_us <= p.decoded_us && p.decoded_us <= p.selected_us &&
      p.selected_us <= p.presented_us && (!prev || prev.presented_us <= p.selected_us),
      'Invalid owner timeline');
    const dt = p.presented_us - t;
    if (dt < -span * 1e6 || dt >= end) continue;
    const d = outputs.get(p.frame), n = packets.get(p.frame);
    assert(d && n && d.submitted_us === p.assembled_us && d.decoded_us === p.decoded_us,
      'Missing or mismatched decoder/network row');
    if (d.enqueue_us !== undefined) assert(d.enqueue_us === n.assembled_us &&
      d.receive_us === n.first_packet_us, 'Network timestamps disagree with decoder row');
    assert(!p.menu_open, 'Menu open in analysis window');
    if (p.frame !== prev.frame + 1 && !(skip && i === at)) flags.add('extra skipped IDs');
    for (const hz of [d.nvdec_before_hz, d.nvdec_after_hz]) if (hz > 0) clocks.add(hz);
    if (run.graphics) {
      const g = run.graphics[i];
      assert(g?.length === data.graphics_columns?.length, 'Unaligned graphics rows');
      settings.add(['rcas', 'upscaling_mode', 'dithering', 'show_fps', 'debug', 'logs']
        .map(k => g[data.graphics_columns.indexOf(k)]).join('/'));
    }
    // Signed RTP elapsed handles a 32-bit wrap. Only differences cross clock domains.
    const ticks = (n.rtp_timestamp - anchor.rtp_timestamp) | 0;
    const phase = (ticks - (p.frame - e.frame) * 1500) * 1000 / 90;
    rows.push({ ...p, dt, phase, relative: dt - ticks * 1000 / 90,
      handoff: p.assembled_us - t - ticks * 1000 / 90,
      gap: p.presented_us - prev.presented_us });
  }
  const summarize = subset => window(subset, gpu, outputs, flags);
  const before = summarize(rows.filter(p => p.dt < 0));
  const immediate = summarize(rows.filter(p => p.dt >= 0 && p.dt < 1e6));
  const drained = rows.filter(p => p.dt >= 1e6 && p.dt < (span + 1) * 1e6);
  const post = summarize(drained);
  const windows = [[`[-${span},0)`, before], ['[0,1)', immediate], [`[1,${span + 1})`, post]];
  let refilled;
  if (gpu) {
    const first = gpu.fresh.get(rows[0].frame), last = gpu.fresh.get(rows.at(-1).frame);
    if (first && last && gpu.rows.some(r => r.submission_id > first.submission_id &&
        r.submission_id < last.submission_id && [2, 4].includes(r.kind))) flags.add('unplanned redraw');
    if (drained.length && ![1, 5].every(s => {
      const segment = drained.filter(p => p.dt >= s * 1e6 && p.dt < (s + 3) * 1e6);
      return segment.length >= 165 && stats(segment.map(p => p.selected_us - p.decoded_us))[0] + 1000 < before.wait[0];
    })) notes.push('No sustained reduction >1 ms in D→S across the first and last three drained seconds.');
    if (refill) {
      const now = summarize(rows.filter(p => p.dt > refillDt && p.dt < refillDt + 1e6));
      refilled = summarize(rows.filter(p => p.dt >= refillDt + 1e6));
      windows.push(['refill (0,1)', now], ['refill [1,8)', refilled]);
      if (now.n < 55 || refilled.n < 399) flags.add('sparse delivery');
      notes.push(baselineRecovery(rows, before, refillDt));
    }
    if ([before, post, refilled].some(w => w && w.gpu.n < 35)) flags.add('sparse calibrated GPU samples');
  }
  // Check adjacent network rows, including the picture intentionally omitted from presentation.
  let longRtp = 0, longRx = 0;
  for (let i = 1; i < net.length; i++) {
    const a = net[i - 1], b = net[i];
    if (b.frame < rows[0].frame || b.frame > rows.at(-1).frame) continue;
    if (b.frame !== a.frame + 1) flags.add('network ID loss');
    const ticks = (b.rtp_timestamp - a.rtp_timestamp) >>> 0;
    if (ticks > 2250) longRtp++;
    // Isolated ~25 ms source intervals can be followed by ~8 ms catch-up.
    if (!ticks || ticks > 2700) flags.add('RTP gap/reset');
    if (b.assembled_us - a.assembled_us > 25000) longRx++;
    assert(b.assembled_us >= a.assembled_us, 'Receiver clock reversed');
  }
  if (longRx) flags.add('assembly gap');
  if (before.n < span * 57 || post.n < span * 57 || immediate.n < 55) flags.add('sparse delivery');
  if (clocks.size > 1) flags.add('NVDEC clock change');
  if (settings.size > 1) flags.add('graphics changed');
  if (run.phase_lock?.reports_queued) flags.add('phase feedback active');
  // A source step can disappear from a single multi-second median.
  const seconds = Array.from({ length: span + Math.ceil(end / 1e6) }, () => []);
  for (const p of rows) seconds[span + Math.floor(p.dt / 1e6)].push(p.phase);
  if (seconds.some(s => s.length >= 30 && Math.abs(median(s) - before.source) > 2000))
    flags.add('RTP phase shift');
  if (rows.some(p => p.gap > 25000 && !(skip && p.frame === e.frame + 1) &&
    !(refill?.submitted && p.frame === refill.next.frame))) flags.add('other return gaps');
  const { profile, runtime = {} } = run.report;
  const config = JSON.stringify([profile.width, profile.height, profile.codec, profile.bitrate_kbps,
    runtime.operation_mode, runtime.cpu_clock_hz, runtime.gpu_clock_hz, runtime.memory_clock_hz,
    [...clocks], [...settings]]);
  const sample = skip ? e : shown[at];
  const costs = [sample.acquire_us, sample.fence_us].map(v => uint(v) ? ms(v) : 'NA').join('/');
  const edge = `IDs ${shown[at - 1].frame}→${shown[at].frame}, gap ${ms(shown[at].presented_us - shown[at - 1].presented_us)} ms`;
  return { before, post, refilled, reversible, windows, flags, config, event: e, elapsed, longRtp, longRx, costs, edge,
    restored: !!restore?.submitted,
    history: [...notes, ...waitHistory(history, t, true)] };
}

function pair(a, b) {
  if (a.error || b.error) return 'No comparison';
  const issues = new Set([...a.flags, ...b.flags]);
  if (a.reversible !== b.reversible) return 'No comparison. Inconsistent drain versions.';
  if (a.config !== b.config) issues.add('profile, clocks or HUD differ');
  if (a.event.prepared !== b.event.prepared) issues.add('preparation differs');
  if (a.restored !== b.restored) issues.add('initial restoration differs');
  if (Math.abs(a.before.wait[0] - b.before.wait[0]) > 2000) issues.add('baseline waits differ');
  function comparison(x, y, label) {
    const shift = fn => (fn(a[x]) - fn(a[y])) - (fn(b[x]) - fn(b[y]));
    const delta = k => [0, 1].map(i => ms(shift(w => w[k][i]))).join('/');
    const handoff = shift(w => w.handoff);
    if (Math.abs(handoff) > 2000) issues.add('handoff timing shifted');
    const gpu = shift(w => w.gpu?.delay?.[0]);
    return `${label}, skip minus control. Age ${delta('age')}, D→S ${delta('wait')}, gap ${delta('gap')} ms. ` +
      `Δhandoff−RTP ${ms(handoff)}, Δreturn−RTP ${ms(shift(w => w.relative))} ms.` +
      (Number.isFinite(gpu) ? ` Mean submit→GPU start ${ms(gpu)} ms.` : '');
  }
  const lines = [comparison('post', 'before', a.reversible ? 'Drained − before' : 'Post minus before')];
  if (a.refilled && b.refilled) {
    lines.push(comparison('refilled', 'post', 'Refilled − drained'), comparison('refilled', 'before', 'Refilled − before'));
  }
  const status = issues.size ? 'Confounded (' + [...issues].join(', ') + ')' : 'Aligned';
  return `${status}. ` + lines.join('\n');
}

export function report(data) {
  assert(Array.isArray(data.runs) && data.runs.length === 4, 'Expected four drain trials');
  const lines = [
    'Mean/p99 ms by return time relative to event selection. Gaps include the intentional omission.',
    'Age ends after Present returns. Acquire and fence can overlap decode. Scanout is unknown.',
    'RTP phase uses 90 kHz time minus 60 fps by ID. Shifts from before use median phase and mean handoff and return relative to RTP.',
    'Flags include RTP steps >30 ms, one-second phase, baseline wait or paired handoff shifts >2 ms.',
    'Low and high wait require two full seconds below 1 ms or at least 3 ms respectively. Recovery second excluded.',
  ];
  const trials = new Map();
  if (data.runs.some(r => r.drain?.version === 3)) lines.push(
    'Refill time starts after its marked fresh return. Gaps span repeats. Wait history stops before the RCAS tail.',
    'GPU start is the sampled first timestamp after setup. Work ends before composition. Fence time is observation after submit.',
    'Next D counts use submission and native return bounds. Decoder output precedes publication.',
  );
  let lastSkip = 0;
  for (const [i, run] of data.runs.entries()) {
    const arm = run.drain?.arm, name = `${run.preset} ${arm}`;
    assert(presets.includes(run.preset) && ['skip', 'control'].includes(arm) && !trials.has(name),
      'Need one skip and one control for each of Extreme and Low Latency');
    let result;
    try {
      result = trial(data, run);
    } catch (err) {
      if (!(err instanceof assert.AssertionError)) throw err;
      result = { error: err.message };
    }
    trials.set(name, result);
    lines.push('', `Trial ${i + 1} · ${name}`);
    if (result.error) {
      lines.push(`Inconclusive. ${result.error}`);
      lines.push(...(result.history || []));
      if (lastSkip && run.drain.event === null) {
        lines.push(`Possible carryover from trial ${lastSkip}. Inspect wait history and repeat from a fresh stream.`);
      }
      continue;
    }
    if (arm === 'skip') lastSkip = i + 1;
    const { before, windows, flags, event, elapsed, longRtp, longRx, costs } = result;
    lines.push(`Frame ${event.frame} at ${(elapsed / 1e6).toFixed(3)} s, prepared ${event.prepared}. ${[...flags].join(', ') || 'Verified'}`,
      `${result.edge}. Event acquire/fence ${costs} ms. Prior 120-frame mean D→S ${uint(event.mean_wait_us) ? ms(event.mean_wait_us) : 'NA'} ms.`,
      `Intervals >25 ms during analysis. RTP ${longRtp}, assembly ${longRx}.`, ...result.history,
      'Window (s) | N | Age | D→S | Gap | >25 | Max gap | Acquire | Fence | ΔRTP phase | Δhandoff−RTP | Δreturn−RTP');
    for (const [label, w] of windows) {
      lines.push([label, w.n, metric(w.age), metric(w.wait), metric(w.gap), w.hitches, ms(w.max),
        metric(w.acquire), metric(w.fence), ms(w.source - before.source), ms(w.handoff - before.handoff),
        ms(w.relative - before.relative)].join(' | '));
    }
    if (result.reversible) {
      lines.push('Window (s) | Calibrated | Submit→GPU start | GPU work | Submit→fence seen | Reused | Next D before/after/uncertain');
      for (const [label, { gpu: g }] of windows) {
        lines.push([label, g.n, metric(g.delay), metric(g.work), metric(g.observed), g.reuses,
          [g.ready, g.later, g.unknown].join('/')].join(' | '));
      }
    }
  }
  lines.push('');
  for (const preset of presets) {
    lines.push(preset + ' · ' + pair(trials.get(preset + ' skip'), trials.get(preset + ' control')));
  }
  return lines.join('\n');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const paths = process.argv.slice(2);
  if (!paths.length) {
    console.error('Usage: node scripts/switch-drain.mjs drain_1.json [drain_2.json ...]');
    process.exitCode = 1;
  }
  for (const [i, path] of paths.entries()) {
    try {
      console.log(`Capture ${i + 1}\n${report(JSON.parse(readFileSync(path, 'utf8')))}\n`);
    } catch (err) {
      const reason = err instanceof assert.AssertionError ? err.message : 'Check file and JSON format.';
      console.error(`Capture ${i + 1} failed. ${reason}`);
      process.exitCode = 1;
    }
  }
}
