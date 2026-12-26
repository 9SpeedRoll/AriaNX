// node --test scripts/switch-udp-batches.test.mjs
import assert from 'node:assert/strict';
import test from 'node:test';
import { measure, report } from './switch-udp-batches.mjs';

const capture = { stats: { captured_at: '2026-12-26T00:00:08Z', duration_seconds: 6 } };
function log(sec, id, batches, recv = '1,100,100', overrides = {}) {
  const fields = { interval: id, batches, batched: batches * 16, outerPackets: batches * 16,
    batchDisabled: false, outerRecvErr: 0, recv, ...overrides };
  return `[2026-12-26 00:00:0${sec}] private-host Built-in UDP ` +
    Object.entries(fields).map(([k, v]) => `${k}=${v}`).join(' ');
}

test('rotated logs, duplicates, boundaries and weighted mean vs p99 of window means', () => {
  const lines = [log(1, 1, 1), log(2, 2, 2), log(3, 3, 3), log(4, 4, 6, '3,900,500')];
  const sample = measure(capture, [lines.join('\n'), [...lines.slice(2), log(9, 5, 7)].join('\r\n')]);
  const text = report([sample]);
  assert.match(text, /1,2,2,4,64,1000,250.00,15.63,200.00,298.00,500$/);
  assert.doesNotMatch(text, /private-host|2026-12/);
  assert.match(text, /individual-call p99 are unavailable/);
});

test('partial, empty, fallback, disabled and error intervals are not all-full', () => {
  const base = log(2, 1, 1);
  for (const next of [
    log(3, 2, 2, '1,100,100', { batched: 31, outerPackets: 31 }),
    log(3, 2, 2, '2,200,100'),
    log(3, 2, 1, '0,0,0'),
    log(3, 2, 2, '1,100,100', { outerPackets: 33 }),
    log(3, 2, 2, '1,100,100', { batchDisabled: true }),
    log(3, 2, 2, '1,100,100', { outerRecvErr: 1 }),
  ]) assert.deepEqual(measure(capture, [base, next]), { checked: 1, windows: [] });
  const blank = measure(capture, [base, log(3, 2, 1)]);
  const text = report([blank, measure(capture, [base, log(3, 2, 2)])]);
  assert.match(text, /1,1,0,0,0,0,NA,NA,NA,NA,NA/);
  assert.match(text, /pooled,2,1,1,16,100,100.00,6.25,100.00,100.00,100$/);
});

test('resets, missing intervals and absent timing do not bridge totals', () => {
  const sample = measure(capture, [log(2, 1, 9), log(3, 2, 1), log(4, 4, 2),
    log(5, 1, 3), log(6, 2, 4).split(' recv=')[0], log(7, 3, 5), log(8, 4, 6)]);
  assert.equal(sample.checked, 2);
  assert.equal(sample.windows.length, 2);
});

test('reject missing measurements and malformed counters without echoing log text', () => {
  const base = log(2, 1, 1);
  assert.throws(() => measure({}, []), /Invalid recording window/);
  assert.throws(() => measure(capture, [base]), /No adjacent timed/);
  assert.throws(() => measure(capture, [log(2, 1, -1)]), /Invalid tunnel counters/);
  for (const recv of ['1,,', '2,300,100', '1,10,20', 'private-host']) {
    assert.throws(() => measure(capture, [base, log(3, 2, 2, recv)]), /^AssertionError.*Invalid receive stage$/);
  }
});
