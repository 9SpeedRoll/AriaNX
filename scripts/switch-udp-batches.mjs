// node scripts/switch-udp-batches.mjs benchmark.json oldest.log newer.log [benchmark2.json ...]
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const uint = n => Number.isSafeInteger(n) && n >= 0;
const batch = 16; // rust/switch/tailscale/udp.c, artemis_tsnx_batch

export function measure({ stats }, logs) {
  const end = Date.parse(stats?.captured_at);
  const duration = stats?.duration_seconds;
  assert(Number.isFinite(end) && Number.isFinite(duration) && duration > 0, 'Invalid recording window');
  const begin = end - duration * 1000;
  let prev, checked = 0;
  const windows = [];
  for (const log of logs) {
    for (const line of log.split(/\r?\n/)) {
      if (!line.includes('Built-in UDP interval=')) continue;
      const at = Date.parse(line.slice(1, 20).replace(' ', 'T') + 'Z');
      if (!(begin <= at && at <= end) || (prev && at < prev.at)) continue;
      const f = Object.fromEntries([...line.matchAll(/\b(\w+)=(\S+)/g)].map(m => [m[1], m[2]]));
      const [id, packets, batches, batched, errors] =
        ['interval', 'outerPackets', 'batches', 'batched', 'outerRecvErr'].map(key => Number(f[key]));
      assert([id, packets, batches, batched, errors].every(uint) && batched <= packets &&
        ['true', 'false'].includes(f.batchDisabled), 'Invalid tunnel counters');
      const a = prev;
      if (a && id === a.id && packets === a.packets && batches === a.batches &&
          batched === a.batched && errors === a.errors) continue;
      prev = { at, id, packets, batches, batched, errors };
      // Stages reset at each status snapshot. Packet and batch counts are cumulative.
      // Duplicates, missing intervals and counter resets cannot serve as measured deltas.
      if (!a || id !== a.id + 1 || packets < a.packets || batches < a.batches ||
          batched < a.batched || errors < a.errors || !f.recv) continue;
      assert(/^\d+,\d+,\d+$/.test(f.recv), 'Invalid receive stage');
      const values = f.recv.split(',').map(Number);
      const [calls, total, peak] = values;
      assert(values.length === 3 && values.every(uint) && peak <= total && total <= calls * peak,
        'Invalid receive stage');
      checked++;
      // Equality forces every attempt to be successful and all 16 slots to be used.
      if (calls && f.batchDisabled === 'false' && errors === a.errors && batches - a.batches === calls &&
          batched - a.batched === calls * batch && packets - a.packets === calls * batch) {
        windows.push({ calls, total, peak });
      }
    }
  }
  assert(checked, 'No adjacent timed tunnel summaries in the recording window');
  return { checked, windows };
}

function row(label, { checked, windows }) {
  const calls = windows.reduce((n, w) => n + w.calls, 0);
  const total = windows.reduce((n, w) => n + w.total, 0);
  const values = [label, checked, windows.length, calls, calls * batch, total];
  if (!calls) return values.concat('NA', 'NA', 'NA', 'NA', 'NA').join(',');
  const means = windows.map(w => w.total / w.calls).sort((a, b) => a - b);
  const mean = means.reduce((a, b) => a + b, 0) / means.length;
  const i = (means.length - 1) * 0.99, weight = i % 1;
  const p99 = means[Math.floor(i)] * (1 - weight) + means[Math.ceil(i)] * weight;
  return values.concat((total / calls).toFixed(2), (total / (calls * batch)).toFixed(2),
    mean.toFixed(2), p99.toFixed(2), Math.max(...windows.map(w => w.peak))).join(',');
}

export function report(results) {
  const lines = [
    'Built-in tunnel only. Log seconds within each manual recording. Every selected receive returned 16 datagrams.',
    'Wall time includes scheduling. Queue residence and individual-call p99 are unavailable.',
    'capture,timed_windows,full_windows,calls,datagrams,total_us,mean_us_per_call,mean_us_per_datagram,' +
      'mean_of_window_means_us_per_call,p99_of_window_means_us_per_call,max_call_us',
    ...results.map((result, i) => row(i + 1, result)),
  ];
  if (results.length > 1) lines.push(row('pooled', {
    checked: results.reduce((n, r) => n + r.checked, 0),
    windows: results.flatMap(r => r.windows),
  }));
  return lines.join('\n');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    const groups = [];
    for (const path of process.argv.slice(2)) {
      if (/\.json$/i.test(path)) groups.push([path]);
      else {
        assert(groups.length, 'Pass a manual benchmark before its logs');
        groups.at(-1).push(path);
      }
    }
    assert(groups.length && groups.every(g => g.length >= 2),
      'Usage: node scripts/switch-udp-batches.mjs benchmark.json oldest.log [newer.log ...] [benchmark2.json ...]');
    const read = path => readFileSync(path, 'utf8');
    console.log(report(groups.map(([file, ...logs]) => measure(JSON.parse(read(file)), logs.map(read)))));
  } catch (error) {
    console.error(error instanceof assert.AssertionError ? error.message : 'Check the benchmark and log files.');
    process.exitCode = 1;
  }
}
