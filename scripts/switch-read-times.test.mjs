// node --test scripts/switch-read-times.test.mjs
import assert from 'node:assert/strict';
import test from 'node:test';
import { report } from './switch-read-times.mjs';

function benchmark() {
  return {
    network_columns: ['frame', 'rtp_timestamp', 'host_latency_us', 'first_packet_us', 'last_packet_us',
      'assembled_us', 'data_packets', 'repaired_packets', 'fec_recovery_us', 'rx_call_us_at_first',
      'rx_call_us_at_last', 'rx_calls', 'rx_timeouts', 'rx_peak_us', 'packet_size', 'rx_inbox'],
    network_dropped_rows: 0,
    network_frames: [
      [700001, 0, 0, 500, 700, 1000, 2, 0, 0, 500, 600, 1, 0, 100, 1392, 0],
      [700002, 1500, 0, 11000, 25000, 26000, 3, 0, 0, 9600, 21600, 3, 1, 8000, 1392, 0],
      [700003, 3000, 0, 57000, 57000, 58000, 1, 0, 0, 50600, 50600, 0, 0, 0, 1392, 0],
    ],
  };
}

test('manual capture splits the 25 ms boundary, timeouts and a single-packet frame', () => {
  const data = benchmark();
  const text = report(data);
  const [normal, long] = text.split('| Assembly >25 ms |');
  assert.match(normal, /1392 \/ common-c \(socket or NetBird ring\)/);
  assert.match(normal, /Before first, in reads \| 9.000\/9.000/);
  assert.match(normal, /Before first, outside reads \| 1.000\/1.000/);
  assert.match(normal, /Within span, in reads \| 12.000\/12.000/);
  assert.match(normal, /Within span, outside reads \| 2.000\/2.000/);
  assert.match(normal, /Whole interval in reads \| 21.000\/21.000/);
  assert.match(normal, /Whole interval outside reads \| 4.000\/4.000/);
  assert.match(normal, /Peak read within span \| 8.000\/8.000/);
  assert.match(normal, /Zero returns within span \(total\) \| 1/);
  assert.match(long, /Before first, in reads \| 29.000\/29.000/);
  assert.match(long, /Within span, in reads \| 0.000\/0.000/);
  assert.match(long, /Calls within span \(count\) \| 0.000\/0.000/);
  assert.match(long, /Whole interval outside reads \| 3.000\/3.000/);
  data.network_columns.reverse();
  for (const row of data.network_frames) row.reverse();
  assert.equal(report(data), text);
});

test('comparison never bridges runs or missing IDs, counts recorder losses separately', () => {
  const { network_columns, ...a } = benchmark();
  const b = benchmark();
  a.preset = 'Extreme';
  b.preset = 'private-host';
  b.network_dropped_rows = 2;
  b.network_frames[2][0] += 4;
  for (const frame of b.network_frames) frame[15] = 1;
  const text = report({ network_columns, runs: [a, b] });
  assert.match(text, /Extreme \| Run 2 \| Pooled/);
  assert.match(text, /1392 \/ common-c \(socket or NetBird ring\) \| 1392 \/ Tailscale inbox \| Mixed/);
  assert.match(text, /Dropped rows reported by recorder \| 0 \| 2 \| 2/);
  assert.match(text, /Missing frame IDs within runs \| 0 \| 4 \| 4/);
  assert.match(text, /Nonadjacent pairs omitted \| 0 \| 1 \| 1/);
  assert.match(text, /Adjacent intervals \| 2 \| 1 \| 3/);
  assert.match(text, /Assembly interval \| 32.000\/32.000 \| NA \| 32.000\/32.000/);
  assert.doesNotMatch(text, /private-host|700001/);
});

test('older nine-column captures still report receiver durations and interpolated p99', () => {
  const data = benchmark();
  data.network_columns.length = 9;
  for (const row of data.network_frames) row.length = 9;
  data.network_frames[2].splice(3, 3, 40000, 40000, 41000);
  const text = report(data);
  assert.match(text, /Read counters unavailable/);
  assert.match(text, /Assembly interval \| 20.000\/24.900/);
  assert.match(text, /First to last packet \| 7.000\/13.860/);
  assert.doesNotMatch(text, /Within span, in reads|Configured packet/);
});

test('one microsecond of independent rounding is accounted for in both segments', () => {
  const data = benchmark();
  data.network_frames[1].splice(9, 2, 10601, 24602);
  const text = report(data);
  assert.match(text, /Read deltas rounded down by 1 µs \| 2/);
  assert.match(text, /Whole interval in reads \| 24.000\/24.000/);
  assert.match(text, /Whole interval outside reads \| 1.000\/1.000/);
});

test('malformed traces and impossible durations fail explicitly', () => {
  const partial = benchmark();
  partial.network_columns.pop();
  assert.throws(() => report(partial), /Incomplete read columns/);
  for (const [index, value, reason] of [
    [0, 700001, /Reordered/], [3, 999, /Reordered/], [5, 24999, /Reordered/],
    [9, 599, /Read counter/], [9, 10602, /Read counter/], [10, 23602, /Read counter/],
    [10, 9599, /Read counter/], [10, -1, /Invalid network sample/],
    [11, 0, /Inconsistent/], [12, 4, /Inconsistent/], [13, 13000, /Inconsistent/],
    [14, 0, /Invalid packet size/], [15, 2, /Invalid packet size/],
  ]) {
    const data = benchmark();
    data.network_frames[1][index] = value;
    assert.throws(() => report(data), reason);
  }
});
