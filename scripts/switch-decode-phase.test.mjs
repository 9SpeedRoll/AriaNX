// node --test scripts/switch-decode-phase.test.mjs
import assert from 'node:assert/strict';
import test from 'node:test';
import { audit, report } from './switch-decode-phase.mjs';

const columns = ['frame', 'submitted_us', 'decoded_us'];
const sample = (n, delay) => Array.from({ length: n }, (_, i) =>
  [10013 + i, i * 16000, i * 16000 + delay(i)]);

test('fit signed median excess, ignore an isolated outlier and retain the ordinal on an odd split', () => {
  const rows = sample(165, i => {
    if (i === 19) return 13000;
    if (i < 82) return i % 20 === 7 ? 2400 : 1750;
    return i % 20 === 14 ? 3100 : 1750;
  });
  const a = audit(columns, rows);
  assert.equal(a['Chosen ordinal mod 20'], 7);
  assert.equal(a['Corresponding frame ID mod 20'], 0);
  assert.equal(a['Training median excess, us'], 650);
  assert.equal(a['At most 1750 us'], 156);
  assert.equal(a['Over 3000 us'], 5);
  assert.equal(a['Held-out centered outputs, phase / others'], '4/71');
  assert.equal(a['Held-out median excess, phase / others, us'], '0/0');
  assert.equal(a['Held-out phase with positive excess'], 0);
  assert.equal(a['All held-out outputs, ms'], a['All held-out, positive phase excess removed, ms']);
});

test('keep boundary and negative excess intact while clipping only positive training-phase excess', () => {
  const rows = sample(120, i => {
    if (i < 60 && i % 20 === 2) return 2500;
    return ({ 62: 4000, 75: 3001, 82: 1000, 102: 3000 })[i] ?? 2000;
  });
  const a = audit(columns, rows);
  assert.equal(a['Chosen ordinal mod 20'], 2);
  assert.equal(a['Held-out phase, ms'], '2.000/2.980');
  assert.equal(a['Held-out phase with positive excess'], 1);
  assert.equal(a['Held-out over 3000 us, phase / others'], '0/1');
  assert.equal(a['All held-out outputs, ms'], '2.050/3.411');
  assert.equal(a['All held-out, positive phase excess removed, ms'], '2.033/3.411');
});

test('no split leakage, deterministic ties, sparse frame IDs and anonymous output', () => {
  const rows = sample(120, i => i >= 56 && i <= 58 ? 3200 : 2000);
  rows.slice(20).forEach(row => row[0] += 3);
  const a = audit(columns, rows);
  assert.equal(a['Chosen ordinal mod 20'], 0);
  assert.equal(a['Missing frame IDs'], 3);
  assert.equal(a['Corresponding frame ID mod 20'], 'NA');
  assert.deepEqual(audit([...columns].reverse(), rows.map(row => [...row].reverse())), a);
  const text = report({ decoded_columns: columns, runs: [{ decoded: rows, preset: 'private-host' }] });
  assert.match(text, /Run 1/);
  assert.doesNotMatch(text, /private-host|10013/);
});

test('reject incomplete cycles, malformed columns, bad timing and repeated IDs', () => {
  const rows = sample(56, () => 2000);
  assert.throws(() => audit(columns, rows.slice(1)), /full cycle/);
  assert.throws(() => audit([...columns, 'frame'], rows), /columns/);
  assert.throws(() => audit(['id', ...columns.slice(1)], rows), /field/);
  for (const bad of [[10013,16000,18000], [10014,16000,15999], [10014,-1,18000],
    [10014,16000,null], [10014,16000], [10014,1,2], [10014,3.5,10000]]) {
    assert.throws(() => audit(columns, [rows[0], bad, ...rows.slice(2)]));
  }
});

const extended = ['frame', 'receive_us', 'enqueue_us', 'submitted_us', 'decoded_us', 'depth_before_push',
  'worker_start_us', 'nvdec_mode', 'nvdec_wait_us', 'nvdec_dfs_us', 'nvdec_cycles', 'nvdec_before_hz',
  'nvdec_after_hz', 'codec_send_us', 'codec_output_us'];

function measured() {
  return sample(160, i => i % 20 === 5 ? 2400 : 2000).map(([id, start, end], i) => {
    const dfs = i % 20 === 5 ? 400 : 0;
    return [id, start, start + 10, start, end, 0, start + 80, 1, 900, dfs,
      1200, 300000000, 300000000, 1500 + dfs, 1800 + dfs];
  });
}

test('extended trace separates worker, codec send, output and measured DFS by held-out phase', () => {
  const rows = measured();
  rows[0][7] = 2;
  rows[1][7] = 3;
  const a = audit(extended, rows);
  assert.equal(a['Handoff to worker start, ms'], '0.080/0.080');
  assert.equal(a['Worker start to decoded, ms'], '1.940/2.320');
  assert.equal(a['NVDEC auto / startup held / fallback'], '158/1/1');
  assert.equal(a['Cached clock changes / known readings'], '0/160');
  assert.equal(a['Median cached Hz before update'], 300000000);
  assert.equal(a['Lower bound if only the fitted phase can improve, ms'], '1.900/2.000');
  assert.equal(a['Codec send, ms'], '1.520/1.900');
  assert.equal(a['Before send to output, ms'], '1.820/2.200');
  assert.equal(a['After send to output, ms'], '0.300/0.300');
  assert.equal(a['Held-out NVDEC samples, phase / others'], '4/68');
  assert.equal(a['Held-out nonzero DFS, phase / others'], '4/0');
  assert.equal(a['Held-out DFS, phase vs others, ms'], '0.400/0.400 vs 0.000/0.000');
  assert.deepEqual(audit([...extended].reverse(), rows.map(r => [...r].reverse())), a);
});

test('unavailable mode excludes zero blocks, preserving worker samples and measured zero DFS', () => {
  const rows = measured();
  for (let i = 5; i < rows.length; i += 20) rows[i].fill(0, 7);
  const a = audit(extended, rows);
  assert.equal(a['NVDEC samples available / unavailable'], '152/8');
  assert.equal(a['After send to output, ms'], '0.300/0.300');
  assert.equal(a['Held-out DFS, phase vs others, ms'], 'NA vs 0.000/0.000');
  for (const row of rows) row.fill(0, 7);
  const text = report({ decoded_columns: extended, runs: [{ decoded: rows }] });
  assert.match(text, /Codec send, ms \| NA/);
  assert.match(text, /Handoff to worker start, ms \| 0.080\/0.080/);
  assert.doesNotMatch(text, /NaN|Infinity/);
});

test('allow one microsecond rounding, reject partial timing blocks and impossible samples', () => {
  const rows = measured();
  rows[1][13] = 1801;
  rows[2][14] = 1921;
  rows[3][6] = rows[3][3] - 1;
  assert.doesNotThrow(() => audit(extended, rows));
  assert.throws(() => audit(extended.slice(0, -1), rows), /Incomplete/);
  for (const [k, value] of [[6, 2002], [7, 4], [7, 0], [8, null], [9, -1], [9, 930], [13, 1802], [14, 1922]]) {
    const broken = measured();
    broken[0][k] = value;
    assert.throws(() => audit(extended, broken));
  }
});
