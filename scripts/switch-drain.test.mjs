import assert from 'node:assert/strict';
import test from 'node:test';
import { report } from './switch-drain.mjs';

const marker = 810;
function emptyRun(preset, arm) {
  return {
    preset, drain: { arm, status: 'triggered' }, report: { profile: { fps: 60 }, runtime: { gpu_clock_hz: 307200000 } },
    network_dropped_rows: 0, decoded: [], network_frames: [], presented: [], graphics: [],
  };
}

function run(preset, arm) {
  const skip = arm === 'skip';
  const r = emptyRun(preset, arm);
  for (let i = 0; i < 1800; i++) {
    const frame = i + 200, start = 1000000 + Math.round(i * 1e6 / 60);
    const done = start + 3400, selected = done + (skip && i > marker ? 3000 : 6000);
    // Wrap the source clock just after the event. Receiver epoch differs from the player's.
    r.network_frames.push([frame, ((i - marker - 4) * 1500) >>> 0, start + 7100000]);
    r.decoded.push([frame, start, done, 268800000, 268800000]);
    if (i === marker) {
      r.drain.event = { frame, submitted_us: start, decoded_us: done, selected_us: selected, prepared: true,
        mean_wait_us: 6000, acquire_us: skip ? 2400 : null, fence_us: skip ? 6400 : null };
      if (skip) continue;
    }
    r.presented.push([frame, start, done, selected, selected + 300, 3000, 5000, 0]);
    r.graphics.push([1, 0]);
  }
  return r;
}

function capture(make = run) {
  return {
    presented_columns: ['frame', 'assembled_us', 'decoded_us', 'selected_us', 'presented_us',
      'acquire_us', 'fence_us', 'menu_open'],
    graphics_columns: ['rcas', 'show_fps'],
    decoded_columns: ['frame', 'submitted_us', 'decoded_us', 'nvdec_before_hz', 'nvdec_after_hz'],
    network_columns: ['frame', 'rtp_timestamp', 'assembled_us'],
    runs: [make('Extreme', 'skip'), make('Low Latency', 'control'),
      make('Extreme', 'control'), make('Low Latency', 'skip')],
  };
}

test('align by event selection and count the gap across the skipped ID exactly once', () => {
  const s = report(capture());
  assert.match(s, /\[-10,0\) \| 600 \| 9.700\/9.700 \| 6.000\/6.000/);
  assert.match(s, /\[0,1\) \| 60 \| 6.700\/6.700 .* \| 1 \| 30.334/);
  assert.match(s, /\[1,11\) \| 600 \| 6.700\/6.700 .* \| 0 \| 16.667/);
  assert.match(s, /\[0,1\) \| 60 \| 9.700\/9.700 .* \| 0 \| 16.667/);
  assert.equal(s.match(/Aligned\. Post/g).length, 2);
  assert.match(s, /Event acquire\/fence 2.400\/6.400 ms/);
  assert.match(s, /Event acquire\/fence 3.000\/5.000 ms/);
  assert.match(s, /Age -3.000\/-3.000, D→S -3.000\/-3.000, gap 0.000\/0.000/);
  assert.match(s, /Δhandoff−RTP 0.000, Δreturn−RTP -3.000 ms/);
  assert.match(s, /IDs 1009→1011, gap 30.334 ms/);
});

test('later handoff can reduce age without advancing return', () => {
  const data = capture(), r = data.runs[0];
  // Move the whole post-event timeline later, undoing the fixture's earlier return.
  for (const n of r.network_frames.slice(marker + 1)) n[2] += 3000;
  for (const d of r.decoded.slice(marker + 1)) { d[1] += 3000; d[2] += 3000; }
  for (const p of r.presented.slice(marker)) {
    for (let k = 1; k <= 4; k++) p[k] += 3000;
  }
  const s = report(data);
  assert.match(s, /Extreme · Confounded \(handoff timing shifted\)/);
  assert.match(s, /Age -3.000\/-3.000, .*Δhandoff−RTP 3.000, Δreturn−RTP 0.000 ms/);
  assert.match(s, /IDs 1009→1011, gap 33.334 ms/);
});

test('show sustained low wait and later untriggered trials instead of censoring possible carryover', () => {
  const data = capture();
  const [first, later] = data.runs;
  for (const p of first.presented.slice(marker)) { p[3] -= 2800; p[4] -= 2800; }
  for (const p of later.presented) { p[3] -= 5800; p[4] -= 5800; }
  later.drain = { arm: 'control', status: 'low_wait', event: null };
  const s = report(data);
  assert.match(s, /Low wait from \+1 s through \+16 s, still low at last full second/);
  assert.match(s, /Possible carryover from trial 1/);
  assert.match(s, /D→S by second from first return.*0\.20 0\.20/);
  assert.match(s, /Low Latency · No comparison/);
});

test('show a transient low-wait interval and a return to high wait', () => {
  const data = capture(), r = data.runs[0];
  for (const p of r.presented.slice(marker, marker + 5 * 60)) { p[3] -= 2800; p[4] -= 2800; }
  const s = report(data);
  assert.match(s, /Low wait from \+1 s through \+5 s, high again at \+5 s/);
  assert.doesNotMatch(s, /Possible carryover/);
});

test('reject a fake omission, wrong control timestamp and missing marker without losing other trials', () => {
  const data = capture();
  data.runs[0].drain.arm = 'control';
  data.runs[2].drain.arm = 'skip';
  data.runs[1].drain.event.selected_us++;
  data.runs[3].drain.event = null;
  data.runs[3].drain.status = 'low_wait';
  const s = report(data);
  assert.equal(s.match(/Inconclusive/g).length, 4);
  assert.match(s, /No eligible event. Already low wait/);
  assert.equal(s.match(/No comparison/g).length, 2);
});

test('distinguish transient RTP jitter from a sustained step and check the recorded trigger history', () => {
  const data = capture();
  const net = data.runs[0].network_frames;
  net[100][1] += 760;
  net[600][1] += 760;
  for (const r of net.slice(900, 1020)) r[1] += 450;
  data.runs[1].drain.event.mean_wait_us++;
  const s = report(data);
  assert.match(s, /RTP 1, assembly 0/);
  assert.match(s, /RTP phase shift/);
  assert.doesNotMatch(s, /RTP gap\/reset/);
  assert.match(s, /Trigger history disagrees/);
});

test('diagnose confounding changes in timing, clock settings and packet continuity', () => {
  const data = capture(), r = data.runs[0];
  for (const net of r.network_frames.slice(marker + 5)) net[1] += 750;
  r.network_frames.splice(marker + 200, 1);
  r.decoded[marker + 100][4] *= 2;
  data.runs[2].report.runtime.gpu_clock_hz *= 2;
  // An unrelated lost submission cannot move later gaps across the event.
  r.presented.splice(marker + 199, 1);
  r.graphics.splice(marker + 199, 1);
  const s = report(data);
  for (const flag of ['Confounded', 'network ID loss', 'extra skipped IDs', 'assembly gap',
    'RTP phase shift', 'NVDEC clock change', 'profile, clocks or HUD differ', '8.333']) {
    assert(s.includes(flag), flag);
  }
});

test('do not accept missing rows, truncated traces, active menus or duplicate arms', () => {
  const data = capture();
  data.runs[0].decoded.splice(marker, 1);
  data.runs[1].presented.length = 900;
  data.runs[2].presented[marker][7] = 1;
  data.runs[3].network_dropped_rows++;
  const s = report(data);
  assert.equal(s.match(/Inconclusive/g).length, 4);
  data.runs[2].drain.arm = 'skip';
  assert.throws(() => report(data), /one skip and one control/);
});

// Synthetic owner/receiver clocks deliberately differ from the two native clocks.
const gpuColumns = ('submission_id frame kind cmd_slot image_slot prepare_reuses ' +
  'acquire_start_tick acquire_end_tick submit_start_tick submit_end_tick present_start_tick present_end_tick ' +
  'fence_start_tick fence_end_tick gpu_start_tick gpu_end_tick calibration_start_tick calibration_gpu_tick ' +
  'calibration_end_tick dropped').split(' ');

function experiment({ effect = true, restore = false, remainsLow = false } = {}) {
  const data = capture(emptyRun);
  const drainAt = restore ? 650 : 540, refillAt = drainAt + 601;
  data.runs = data.runs.map((_, i) => {
    const arm = i % 2 ? 'skip' : 'control', skip = arm === 'skip';
    const r = emptyRun(i < 2 ? 'Extreme' : 'Low Latency', arm);
    const d = r.drain = { version: 3, arm, status: 'triggered', refill: null, restore: null,
      gpu_columns: gpuColumns, gpu: [], gpu_dropped: 0 };
    const cpu = v => Math.round((v + 1000000) * 19.2);
    const gpu = v => cpu(v) * 32 + 2345678;
    function submit(p, kind, drained, j) {
      const id = d.gpu.length + 1;
      const s = p[4] - 200 + (kind === 1 ? 0 : 16660);
      const start = s + (drained || j > 1890 ? 1000 : 12000);
      const end = start + (j > 1890 ? 900 : 3300);
      const sample = j % 6 === 0, sync = j % 60 === 0;
      d.gpu.push([id, p[0], kind, id % 2, id % 2, +(skip && j === drainAt + 1),
        cpu(s - 1000), cpu(s - 200), cpu(s), cpu(s + 10), cpu(s + 30), cpu(s + 150),
        cpu(end - 1000), cpu(end + 100), sample ? gpu(start) : 0, sample ? gpu(end) : 0,
        sync ? cpu(end + 199) : 0, sync ? gpu(end + 200) : 0, sync ? cpu(end + 201) : 0, 0]);
    }
    for (let j = 0; j < 2100; j++) {
      const frame = j + 200, h = 1000000 + Math.round(j * 1e6 / 60);
      const drained = (restore && j <= 145) ||
        (effect && skip && j > drainAt && (j <= refillAt || remainsLow));
      const decoded = h + 3400, selected = decoded + (drained ? 200 : 6000);
      const p = [frame, h, decoded, selected, selected + 300, 1000, 3000, 0];
      r.network_frames.push([frame, ((j - drainAt - 4) * 1500) >>> 0, h + 7100000]);
      r.decoded.push([frame, h, decoded, 268800000, 268800000]);
      if (j === drainAt) {
        d.event = { frame, submitted_us: h, decoded_us: decoded, selected_us: selected, prepared: true,
          mean_wait_us: 6000, acquire_us: skip ? 1000 : null, fence_us: skip ? 3000 : null };
        if (skip) continue;
      }
      r.presented.push(p);
      r.graphics.push([+(j <= 1890), 0]);
      submit(p, 1, drained, j);
      if (j === refillAt || (j === 145 && restore)) {
        const actual = j !== refillAt || skip;
        d[j === refillAt ? 'refill' : 'restore'] = {
          frame, presented_us: p[4], attempted: actual, submitted: actual,
        };
        if (actual) submit(p, j === refillAt ? 3 : 5, drained, j);
      }
    }
    return r;
  });
  return data;
}

test('Test 3 pairs skip and refill with their controls and calibrates CPU versus GPU', () => {
  const s = report(experiment());
  assert.match(s, /Extreme · Aligned/);
  assert.match(s, /Drained − before.*Age -5.800\/-5.800.*GPU start -11.000/);
  assert.match(s, /Refilled − drained.*Age 5.800\/5.800.*GPU start 11.000/);
  assert.match(s, /Refilled − before.*Age 0.000\/0.000/);
  assert.match(s, /Refill frame 1341.*repeat/);
  assert.match(s, /Returned to baseline wait at refill \+0 s/);
  assert.match(s, /RCAS on → off requested.*3.300.*0.900/);
  assert.match(s, /First fresh after omission.*reuses 1/);
  assert.doesNotMatch(s, /Confounded|Inconclusive/);
});

test('Test 3 keeps nulls, restorative repeats and low waits that persist after refill', () => {
  const s = report(experiment({ effect: false, restore: true }));
  assert.match(s, /Initial restore frame 345/);
  assert.match(s, /Drained − before.*Age 0.000\/0.000/);
  assert.match(s, /No sustained reduction/);
  assert.match(report(experiment({ remainsLow: true })), /Baseline wait not recovered/);
});

test('Test 3 rejects fake repeats and malformed markers and preserves incomplete drained results', () => {
  const data = experiment();
  data.runs[0].drain.refill.submitted = true;
  data.runs[1].drain.refill.presented_us++;
  data.runs[2].drain.refill = null;
  data.runs[3].drain.gpu = data.runs[3].drain.gpu.filter(r => r[2] !== 3);
  const s = report(data);
  assert.match(s, /Invalid refill action/);
  assert.match(s, /Refill marker disagrees/);
  assert.match(s, /missing refill/);
  assert.match(s, /refill GPU mismatch/);
  assert.match(s, /Low Latency · Confounded/);
});

test('Test 3 rejects impossible GPU calibration, missing clock samples, and unexpected redraws', () => {
  const data = experiment();
  for (const row of data.runs[0].drain.gpu) row[17] = row[16] = row[18] = 0;
  for (const row of data.runs[1].drain.gpu) if (row[17]) row[17] += 24000000;
  data.runs[2].drain.gpu_dropped = 3;
  data.runs[3].drain.gpu[800][2] = 2;
  const s = report(data);
  for (const f of ['GPU calibration unavailable', 'GPU clock bounds', 'GPU trace loss', 'unplanned redraw'])
    assert(s.includes(f), f);
  assert.doesNotMatch(s, /Extreme · Aligned/);
});

test('Test 3 preserves GPU evidence on a withheld trigger and separates changes to the RCAS tail', () => {
  const data = experiment();
  const later = data.runs[2];
  Object.assign(later.drain, { event: null, refill: null, status: 'low_wait' });
  const s = report(data);
  assert.match(s, /Possible carryover from trial 2/);
  assert.match(s, /Pre-RCAS GPU.*12.000\/12.000/);
  assert.match(s, /RCAS on → off.*Δselection−RTP/);
  assert.match(s, /Extreme · Aligned/);
});

test('Test 3 diagnoses mixed restore conditions, false original phase and drift', () => {
  const data = experiment({ restore: true });
  data.runs[0].drain.restore = null;
  data.runs[0].drain.gpu = data.runs[0].drain.gpu.filter(r => r[2] !== 5);
  const l = data.runs[2];
  for (const r of l.drain.gpu) if (r[17] && r[1] > 900) r[17] += 700000;
  data.runs[3].graphics[1200][0] = 0;
  const s = report(data);
  for (const f of ['initial restoration differs', 'GPU clock drift', 'graphics changed']) assert(s.includes(f), f);
  assert.doesNotMatch(s, /Low Latency · Aligned/);
});

test('keep owner results if GPU collection is unavailable and keep RCAS out of wait recovery', () => {
  const data = experiment({ remainsLow: true });
  delete data.runs[0].drain.gpu_columns;
  data.runs[0].drain.gpu = [];
  for (const p of data.runs[1].presented.slice(1890)) { p[3] += 5800; p[4] += 5800; }
  const s = report(data);
  assert.match(s, /Extreme · Confounded \(GPU trace unavailable/);
  assert.match(s, /Drained − before.*Age -5.800\/-5.800/);
  assert.doesNotMatch(s, /high again at/);
});

test('RCAS is a request, and sampled retirements exclude the cutover and two adjacent submissions', () => {
  const data = experiment();
  data.graphics_columns.push('retired_gpu_us', 'retired_sharpen_us');
  for (const [i, r] of data.runs.entries()) {
    const p = r.graphics.findIndex(g => !g[0]);
    for (const [j, g] of r.graphics.entries()) {
      const edge = Math.abs(j - p) <= 2;
      const sample = edge || Math.abs(j - p) === 90;
      g.push(sample ? 3300 : -1, sample && (edge || (j < p && i === 0)) ? 2300 : -1);
    }
  }
  const s = report(data);
  assert.match(s, /RCAS on → off requested.*retired sharpening 1\/1 → 0\/1/);
  assert.match(s, /RCAS on → off requested.*retired sharpening 0\/1 → 0\/1.*no sharpening observed/);
});
