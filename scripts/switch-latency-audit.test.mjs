import assert from 'node:assert/strict';
import test from 'node:test';
import { audit, rendererEvidence } from './switch-latency-audit.mjs';

test('whole-ms direct windows differ from continuous fractional filtered windows', () => {
  const frames = Array.from({length: 40}, (_, i) => ({
    selected_us: i * 16731,
    presented_us: i * 16731 + 270,
  }));
  const direct = 12000 / 201;
  const filtered = 1e6 / 16731;
  const result = rendererEvidence(frames, {min:direct, max:filtered});
  assert.match(result.direct, /^[1-9]\d*\/0$/);
  assert.match(result.filtered, /^0\/[1-9]\d*$/);
});

test('distinguish missing samples, overlay changes and late fence opportunities', t => {
  const log = t.mock.method(console, 'log', () => {});
  const run = {
    preset: 'Extreme', network_dropped_rows: 0,
    report: {stats:{rendered_fps:{min:60,max:60}}, runtime:{operation_mode:'handheld'}},
    network_frames: [[1,0,500],[2,1500,3000],[3,3000,5000],[4,4500,6000]],
    decoded: [[1,1000,2000],[2,3000,4500],[3,5000,6500],[4,7000,8500]],
    presented: [
      [1,1000,2000,2500,3000,0,0,100,0],
      [2,3000,4500,5000,15400,0,10000,100,0],
      [4,7000,8500,30000,30500,0,9000,100,0],
    ],
    graphics: [[1,-1,0,-1],[0,921600,80,-1],[0,22320,100,2100]],
  };
  const data = {
    runs: [run],
    network_columns: ['frame','rtp_timestamp','assembled_us'],
    decoded_columns: ['frame','submitted_us','decoded_us'],
    presented_columns: ['frame','assembled_us','decoded_us','selected_us','presented_us',
      'acquire_us','fence_us','present_us','menu_open'],
    graphics_columns: ['direct','overlay_upload_pixels','cpu_submit_us','retired_sharpen_us'],
  };
  audit(data);
  const output = log.mock.calls.map(c => c.arguments.join(' ')).join('\n');
  assert.match(output, /retired_sharpen_us 1 2.100\/2.100/);
  assert.match(output, /cpu_submit_us 3 0.060\/0.100/);
  assert.match(output, /direct unchanged 1/);
  assert.match(output, /filtered full 1/);
  assert.match(output, /filtered crop 1/);
  assert.match(output, /all fences >5ms 2 must start before selection 1 .* guaranteed 1/);
  assert.match(output, /Extreme reserve 2 .*\n.*\nchanged 1 repeats 0/);
  assert.match(output, /Extreme greedy 1 .*\n.*\nchanged 1 repeats 1/);
  run.graphics.pop();
  assert.throws(() => audit(data), /Unpaired graphics/);
  delete data.graphics_columns;
  delete run.graphics;
  assert.doesNotThrow(() => audit(data));
});
