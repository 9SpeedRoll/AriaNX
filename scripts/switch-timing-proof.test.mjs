import assert from 'node:assert/strict';
import test from 'node:test';
import { fastest, report, schedules } from './switch-timing-proof.mjs';

function ordered(n, end, start = 0) {
  if (!n) return [[]];
  const rows = [];
  for (let x = start; x <= end - n + 1; ++x) {
    for (const next of ordered(n - 1, end, x + 1)) rows.push([x, ...next]);
  }
  return rows;
}

test('certificates agree with all feasible four-frame schedules on a small clock', () => {
  const inputs = ordered(4, 6), candidates = ordered(4, 7);
  let checked = 0;
  for (const d of inputs) for (const p of inputs) {
    if (d.some((t,i) => t > p[i])) continue;
    const possible = candidates.filter(x => x.every((t,i) => t >= d[i]));
    const delay = x => Math.max(0, ...x.map((t,i) => t - p[i]));
    for (const cap of [1,2,3]) {
      const count = x => x.filter((t,i) => i && t - x[i-1] > cap).length;
      const smooth = possible.filter(x => !count(x));
      for (const budget of [0,1]) {
        const fit = schedules(d, p, budget, cap);
        const all = possible.filter(x => delay(x) <= budget);
        assert.equal(fit.blocks.length, Math.min(...all.map(count)));
        assert(all.some(x => x.every((t,i) => t === fit.latest[i])));
        assert.equal(count(fit.latest), fit.blocks.length);
        assert.equal(fit.delay, Math.min(...smooth.map(delay)));
        assert(smooth.every(x => x.every((t,i) => fit.earliest[i] <= t)));
        assert(smooth.some(x => x.every((t,i) => fit.earliest[i] === t)));
        ++checked;
      }
    }
  }
  assert.equal(checked, 2940);
});

test('a chain can force a gap when no individual transition does', () => {
  const d = [1,2,8], p = [1,5,8];
  const fit = schedules(d, p, 0, 3);
  assert.deepEqual(fit.blocks, [{ start: 0, end: 2, excess: 1 }]);
  assert.deepEqual(fit.earliest, [2,5,8]);
  assert.equal(fit.delay, 1);
  assert.equal(schedules(d,p,1,3).blocks.length, 0);
  assert.equal(schedules([1,25001],[1,25001]).blocks.length, 0);
  assert.throws(() => schedules([1,3],[1,2]));
  assert.throws(() => schedules([1,1],[2,3]));
});

test('best k keeps distinct frames and gives the 2 ms test a rounding allowance', () => {
  assert.deepEqual(fastest([10000,3002,1000], 2), { best: '2.001/2.982', kept: 2, duration: 4002 });
  assert.deepEqual(fastest([5000,1000,3003], 2), { best: '2.002/2.983', kept: 1, duration: 4003 });
  assert.throws(() => fastest([500], 2));
});

function capture() {
  return {
    network_columns: ['frame','first_packet_us','last_packet_us','assembled_us','rtp_timestamp','data_packets','repaired_packets'],
    decoded_columns: ['frame','receive_us','enqueue_us','submitted_us','decoded_us'],
    presented_columns: ['frame','assembled_us','decoded_us','selected_us','presented_us','present_us','menu_open'],
    runs: ['Extreme','Low Latency','Balanced','Smooth'].map(preset => ({
      preset, network_dropped_rows: 0,
      network_frames: [[7,100,1090,1100,0xffffff00,20,0],[8,30100,31090,31100,1244,20,1],[10,60100,61090,61100,2744,1,0]],
      decoded: [[7,100,1100,500,2200],[8,30100,31100,30500,32200],[10,60100,61100,60500,62200]],
      presented: [[7,500,2200,2300,2600,200,0],[8,30500,32200,32400,32700,100,0],[10,60500,62200,62600,62900,100,0]],
    })),
  };
}

test('RTP wrap, skipped ID, GPU bounds and independent clock origins', () => {
  const d = capture(), text = report(d);
  assert(text.includes('Receive / post-handoff sums (us) | 3000/6700'));
  assert(text.includes('20 data shards without repairs, frames / mean/p99 (ms) | 1 / 0.990/0.990'));
  assert(text.includes('Regular RTP pairs / gaps / forced / forced with free decode | 1 / 1 / 1 / 1'));
  assert(text.includes('Handoff to commands <=2 ms, certain / possible | 1/2'));
  for (const r of d.runs) {
    for (const row of r.network_frames) for (const j of [1,2,3]) row[j] += 123456789;
    for (const row of r.decoded) for (const j of [1,2]) row[j] += 123456789;
  }
  assert.equal(report(d), text);
  for (const change of [
    r => { r.network_dropped_rows++; }, r => { r.presented[0][6] = 1; },
    r => { r.network_frames[1][2]++; r.network_frames[1][3]++; },
    r => { r.decoded.splice(1,1); }, r => { r.network_frames.splice(1,1); },
  ]) {
    const sample = capture();
    change(sample.runs[0]);
    assert.throws(() => report(sample));
  }
});
