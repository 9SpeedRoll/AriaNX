import assert from 'node:assert/strict';
import test from 'node:test';
import { report } from './switch-pipeline.mjs';

function benchmark() {
  return {
    trace_version: 1,
    profile: { fps: 60, bitrate_kbps: 11000 },
    preset: 'Extreme',
    presentation_modes: [{ preset: 'Extreme', first_presented: 0, display: { buffer_count: 3 } }],
    network_dropped_rows: 0, decoded_dropped_rows: 0, presented_dropped_rows: 0, mode_dropped_rows: 0,
    network_columns: ['frame', 'rtp_timestamp', 'first_packet_us', 'last_packet_us',
      'assembled_us', 'repaired_packets'],
    network_frames: [[8, 12000, 900000, 901000, 901500, 0], [9, 13500, 916700, 918000, 918700, 0]],
    decoded_columns: ['frame', 'receive_us', 'enqueue_us', 'submitted_us', 'decoded_us'],
    decoded: [[8, 900000, 901500, 10000, 13000], [9, 916700, 918700, 27200, 30200]],
    presented_columns: ['frame', 'assembled_us', 'decoded_us', 'selected_us', 'presented_us',
      'acquire_us', 'fence_us', 'present_us', 'menu_open'],
    presented: [[8, 10000, 13000, 15000, 15300, 100, 200, 20, 0],
      [9, 27200, 30200, 32000, 32300, 120, 220, 30, 0]],
  };
}

test('manual and legacy comparisons use identical pipeline and replay clocks', () => {
  const manual = benchmark();
  const { network_columns, decoded_columns, presented_columns, profile,
    preset, network_frames, decoded, presented } = manual;
  const run = { report: { profile }, preset, network_frames, decoded, presented, network_dropped_rows: 0 };
  const comparison = { network_columns, decoded_columns, presented_columns, runs: [run] };
  assert.equal(report(manual), report(comparison));
  assert.match(report(manual), /Matched frames \| 2 \|/);
  const lines = '\n2\n8500 10000 13000 12000\n25200 27200 30200 13500';
  assert.equal(report(manual, true), 'PIPELINE' + lines);
  const current = { ...comparison, trace_version: 1, runs: [{ ...manual, report: { profile } }] };
  assert.equal(report(current, true), 'PIPELINE' + lines);
  current.runs[0].presented_dropped_rows = 1;
  assert.throws(() => report(current), /Incomplete presented trace/);
  comparison.runs.push({ ...run, preset: 'Low Latency' });
  assert.match(report(comparison), /Capture 1 \| Extreme \| Low Latency \|/);
  assert.equal(report(comparison, true), 'PIPELINE' + lines + lines);
});

test('reject network-only, truncated and mixed captures before reporting or replaying', () => {
  const data = benchmark();
  assert.throws(() => report({ network_frames: data.network_frames }), /Network-only benchmark/);
  for (const stage of ['network', 'decoded', 'presented', 'mode']) {
    assert.throws(() => report({ ...data, [stage + '_dropped_rows']: 1 }, true), /Incomplete/);
  }
  assert.throws(() => report({ ...data, profile: { ...data.profile, fps: 30 } }), /60 fps/);
  assert.throws(() => report({ ...data, preset: 'Mixed or unknown' }), /Mixed/);
  data.presentation_modes.push({ preset: 'Extreme', first_presented: 1, display: { buffer_count: 2 } });
  assert.throws(() => report(data), /Mixed presentation modes/);
});
