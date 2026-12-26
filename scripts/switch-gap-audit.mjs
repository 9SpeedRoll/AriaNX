// Run after switch-pipeline.mjs validates the capture. Use owner timestamps
// for deadlines and receiver durations for read shares. Never mix epochs.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const data = JSON.parse(readFileSync(process.argv[2], 'utf8'));
const count = (a, test) => a.filter(test).length;
const sum = a => a.reduce((a, b) => a + b, 0);
const ratio = (a, test) => `${count(a, test)}/${a.length}`;
function stats(us, scale = 1000) {
  if (!us.length) return 'NA';
  us.sort((a, b) => a - b);
  const x = (us.length - 1) * .99, i = Math.floor(x);
  const p99 = us[i] + (x - i) * (us[Math.ceil(x)] - us[i]);
  return [sum(us) / us.length, p99].map(t => (t / scale).toFixed(3)).join('/');
}

function rows(cols, samples, names) {
  const fields = names.split(' ');
  const indices = fields.map(k => cols.indexOf(k));
  assert(indices.every(i => i >= 0), 'Need Test 7 comparison columns');
  return samples.map(row => {
    const values = indices.map(i => row[i]);
    assert(values.every(v => Number.isSafeInteger(v) && v >= 0), 'Incomplete sample');
    return Object.fromEntries(fields.map((k, i) => [k, values[i]]));
  });
}

function pairs(run) {
  assert.equal(run.network_dropped_rows, 0);
  const network = rows(data.network_columns, run.network_frames,
    'frame rtp_timestamp assembled_us rx_call_us_at_last rx_inbox');
  const outputs = rows(data.decoded_columns, run.decoded, 'frame submitted_us decoded_us');
  const shown = rows(data.presented_columns, run.presented,
    'frame assembled_us decoded_us selected_us presented_us present_us menu_open buffer_lock_us frame_lock_us acquire_us fence_us');
  const packets = new Map(network.map(n => [n.frame, n]));
  const index = new Map(outputs.map((d, i) => [d.frame, i]));
  const result = [];
  let previousSpike;
  for (let i = 1; i < shown.length; ++i) {
    const a = shown[i - 1], b = shown[i];
    if (a.menu_open || b.menu_open) {
      previousSpike = undefined;
      continue;
    }
    const gap = b.presented_us - a.presented_us;
    const deadline = a.presented_us + 25000;
    // Include skipped outputs. Don't infer readiness from the eventual pick alone.
    const next = index.has(a.frame) ? outputs[index.get(a.frame) + 1] : undefined;
    if (gap > 25000) assert(next && next.frame <= b.frame, 'Uncovered gap');
    const late = next?.submitted_us > deadline;
    const n = packets.get(a.frame), m = packets.get(next?.frame);
    const adjacent = n && m && m.frame === n.frame + 1;
    const ticks = adjacent ? (m.rtp_timestamp - n.rtp_timestamp) >>> 0 : 0;
    const steady = adjacent && b.frame === m.frame && index.has(b.frame) &&
      ticks >= 1440 && ticks <= 1566 && gap <= 25000 && m.assembled_us - n.assembled_us <= 25000;
    let read, span;
    if (late && adjacent && n.rx_inbox && m.rx_inbox) {
      span = m.assembled_us - n.assembled_us;
      read = m.rx_call_us_at_last - n.rx_call_us_at_last;
      assert(read >= 0 && read <= span + 1);
    }
    const release = b.buffer_lock_us + b.frame_lock_us;
    const cost = b.presented_us - b.selected_us;
    // Count actual intervening decoder outputs. A missing RTP ID alone
    // does not imply the presentation thread skipped a decoded picture.
    const skipped = index.has(a.frame) && index.has(b.frame)
      ? index.get(b.frame) - index.get(a.frame) - 1 : null;
    // On presented rows assembled_us is the owner's handoff timestamp.
    const decode = b.decoded_us - b.assembled_us, select = b.selected_us - b.decoded_us;
    assert(decode >= 0 && select >= 0 && cost >= 0);
    const spike = cost > 1000 && release < 500 && b.acquire_us + b.fence_us < 500;
    const distance = spike && previousSpike != null ? b.selected_us - previousSpike : null;
    if (spike) previousSpike = b.selected_us;
    // Present return is stamped slightly after the call. This is a proximity
    // check, not a recorded lock endpoint or a new eligibility cutoff.
    const target = b.presented_us - b.present_us;
    const covered = outputs[0].decoded_us <= target - 100 && outputs.at(-1).decoded_us >= target + 100;
    const aligned = covered && outputs.some(d => d.frame > b.frame && d.decoded_us > b.selected_us &&
      Math.abs(d.decoded_us - target) <= 100);
    result.push({ gap, late, read, span, release, spike, distance, aligned, covered, steady,
      assemblyGap: steady ? m.assembled_us - n.assembled_us : null,
      skipped, decode, select, cost, gpuWait: b.acquire_us + b.fence_us,
      slowFrame: b.frame_lock_us >= 500,
      slowBuffer: b.buffer_lock_us >= 500, alreadyLate: b.selected_us > deadline,
      ready: next?.decoded_us <= deadline, id: b.frame });
  }
  return result;
}

function report(name, pairs) {
  const long = pairs.filter(p => p.gap > 25000);
  const steady = pairs.filter(p => p.steady);
  const severe = long.filter(p => p.gap > 50000);
  const inbox = severe.filter(p => p.read != null);
  const slow = pairs.filter(p => p.spike);
  const large = pairs.filter(p => p.covered && p.slowBuffer);
  const small = pairs.filter(p => p.covered && !p.slowBuffer);
  const total = sum(inbox.map(p => p.span));
  const slowFrames = pairs.filter(p => p.slowFrame);
  const skipped = pairs.filter(p => p.skipped > 0);
  const tail = steady.filter(p => p.decode + p.select + p.cost > 30000);
  const client = p => p.decode + p.select + p.cost;
  // A short arrival interval can still have a nominal RTP step. Keep
  // these samples in the full steady set, then show their contribution.
  const bunched = steady.filter(p => p.assemblyGap <= 8333);
  const other = steady.filter(p => p.assemblyGap > 8333);
  console.log(name, {
    steadyCount: steady.length, steadyGap: stats(steady.map(p => p.gap)),
    steadyRelease: stats(steady.map(p => p.release)), longGap: stats(long.map(p => p.gap)),
    steadyDecode: stats(steady.map(p => p.decode)), steadySelect: stats(steady.map(p => p.select)),
    steadyToPresent: stats(steady.map(p => p.cost)),
    steadyClient: stats(steady.map(client)), steadyAssemblyGap: stats(steady.map(p => p.assemblyGap)),
    bunchedCount: bunched.length, bunchedClient: stats(bunched.map(client)),
    otherSteadyClient: stats(other.map(client)),
    steadyAcquirePlusFence: stats(steady.map(p => p.gpuWait)),
    steadyOver30WithGpuWaitOver5: ratio(tail, p => p.gpuWait > 5000),
    allGap: stats(pairs.map(p => p.gap)), allLongGapUs: sum(long.map(p => p.gap)),
    releaseOverZeroSteady: count(steady, p => p.release > 0),
    slowBuffers: count(pairs, p => p.slowBuffer), slowFrames: slowFrames.length,
    slowFramesAtGaps: count(long, p => p.slowFrame),
    slowFramesWithSkippedOutput: ratio(slowFrames, p => p.skipped > 0),
    slowFramesUnknown: count(slowFrames, p => p.skipped === null),
    skippedPairs: skipped.length, releaseAtSkips: stats(skipped.map(p => p.release)),
    intervals: pairs.length, late25: ratio(long, p => p.late), ready25: ratio(long, p => p.ready),
    lateAt25ForGapsOver50: ratio(severe, p => p.late),
    readyOver50Ids: severe.filter(p => p.ready).map(p => p.id),
    inboxPairs: inbox.length, inReadUs: sum(inbox.map(p => p.read)), receiverUs: total,
    releaseMeanP99ms: stats(pairs.map(p => p.release)),
    belowThresholdIfSubtracted: count(long, p => p.gap - p.release <= 25000),
    alignedLarge: ratio(large, p => p.aligned), alignedSmall: ratio(small, p => p.aligned),
    lowWaitSpikes: slow.length, alreadyLate: ratio(slow.filter(p => p.gap > 25000), p => p.alreadyLate),
    successiveSpikesNear250ms: ratio(slow.filter(p => p.distance != null), p => Math.abs(p.distance - 250000) <= 25000),
  });
}

const all = data.runs.map(pairs);
all.forEach((p, i) => report(data.runs[i].preset, p));
report('Pooled', all.flat());

// nv_send_done stamps acceptance before the Test 8 release drain. Output
// minus send also includes packet cleanup, relocking and receiving.
function workerRows(run) {
  const packets = new Map(rows(data.network_columns, run.network_frames,
    'frame data_packets packet_size').map(n => [n.frame, n]));
  return rows(data.decoded_columns, run.decoded,
    'frame worker_start_us decoded_us nvdec_mode nvdec_dfs_us codec_send_us codec_output_us')
    .filter(d => d.nvdec_mode > 0).map(d => {
      const worker = d.decoded_us - d.worker_start_us;
      const after = d.codec_output_us - d.codec_send_us;
      assert(worker >= 0 && after >= 0);
      return { worker, after, send: d.codec_send_us, dfs: d.nvdec_dfs_us, net: packets.get(d.frame) };
    });
}
function workerReport(label, samples) {
  if (!samples.length) return;
  const slow = samples.filter(s => s.worker > 5000);
  console.log(label, {
    samples: samples.length, workerMs: stats(samples.map(s => s.worker)),
    sendMs: stats(samples.map(s => s.send)), afterSendUs: stats(samples.map(s => s.after), 1),
    maxAfterSendUs: samples.reduce((m, s) => Math.max(m, s.after), 0),
    sendOver5AmongSlowWorkers: ratio(slow, s => s.send > 5000),
  });
}
const workers = data.runs.flatMap(workerRows);
workerReport('Worker with NVDEC timing', workers);
// Descriptive sensitivity check for the two 1024-byte Test 7/8 captures.
const band = workers.filter(({net}) => net?.packet_size === 1024 &&
  net.data_packets >= 5 && net.data_packets <= 7);
workerReport('5–7 data packets', band);
workerReport('5–7 data packets, DFS under 0.5 ms', band.filter(s => s.dfs < 500));
