// Replay a renderer-start group, including Test 10 recovery banks.
// See rust/docs/reports/switch-startup-test6.md.
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { join } from 'node:path';
import { analyze, recoveryLine } from './switch-display-sweep.mjs';

const [dir, group] = process.argv.slice(2);
assert(dir && /^\d+$/.test(group), 'Expected <directory> <group-id>');

// Match the online calibration in controls/drain/probe.rs. Only a calibration
// already available to that submission can enter the live detector.
function trigger(rows, thresholdUs) {
  const marks = [];
  let pair = 0, last, other, frame, at, offset;
  for (const r of rows) {
    const image = r[4];
    if (r[2] !== 1 || r[19] || image < 0 || image > 2) {
      last = undefined;
      pair = 0;
      marks.length = 0;
    } else {
      if (last !== undefined && last !== image) {
        if (r[1] > frame && image === other) pair++;
        else {
          pair = 2;
          marks.length = 0;
        }
        other = last;
      } else {
        pair = 1;
        marks.length = 0;
        other = undefined;
      }
      last = image;
      frame = r[1];
    }
    if (r[16] > 0 && r[17] > 0 && r[18] >= r[16] && r[18] - r[16] <= 3840) {
      at = r[16];
      offset = (r[16] + r[18]) * 16 - r[17];
    }
    if (last === undefined || r[14] <= 0 || r[15] <= r[14] || !at || Math.abs(r[8] - at) > 38400000) continue;
    const ticks = r[14] + offset - r[8] * 32;
    if (ticks < 0 || ticks > 61440000) continue;
    marks.push([r[8], Math.floor(ticks * 10 / 6144)]);
    if (marks.length > 12) marks.shift();
    if (pair >= 60 && marks.length === 12 && r[8] - marks[0][0] <= 38400000 &&
        marks.filter(m => m[1] >= thresholdUs).length >= 10) return r;
  }
}

function stats(values) {
  if (!values.length) return '—';
  const sorted = [...values].sort((a, b) => a - b);
  function quantile(p) {
    const k = (sorted.length - 1) * p, i = Math.floor(k);
    return sorted[i] + (k - i) * ((sorted[i + 1] ?? sorted[i]) - sorted[i]);
  }
  return [quantile(.5), sorted.reduce((a, b) => a + b, 0) / sorted.length, quantile(.99)]
    .map(v => v.toFixed(3)).join('/');
}

const files = readdirSync(dir).filter(f => f.startsWith('display_sweep_' + group + '_') && f.endsWith('.json'))
  .sort((a, b) => a.localeCompare(b, 'en', { numeric: true }));
assert(files.length, 'No captures for group');
const passes = new Set(), matched = [];
let late = 0, paired = 0, assembled = 0;
for (const file of files) {
  const data = JSON.parse(readFileSync(join(dir, file), 'utf8'));
  const p = analyze(data);
  assert(p.mode === 'starts' && String(p.id) === group && !passes.has(p.pass), file);
  assert.deepEqual(p.issues, [], file + ' ' + p.issues.join(', '));
  passes.add(p.pass);
  const d = data.runs[0].drain;
  const rows = [...d.probe.search.startup_gpu, ...d.gpu].sort((a, b) => a[8] - b[8]);
  const seconds = r => (r[8] - rows[0][8]) / 19200000;
  const start = trigger(rows, 11000), severe = trigger(rows, 25000);
  // This replay checks the passive watcher. Test 10's independent controller
  // can omit a picture before the watcher has accumulated its samples.
  assert.equal(start?.[1] ?? null, p.watch.first_delayed_frame, file);
  assert.equal(Boolean(start), p.watch.delayed, file);
  const times = new Map(rows.filter(r => r[2] === 1).map(r => [r[1], seconds(r)]));
  const samples = p.timing.matched;
  matched.push(...samples);
  late += p.timing.late;
  paired += p.timing.lateMatched;
  assembled += p.timing.lateAssembly;
  const last = samples.filter(s => times.get(s.frame) > seconds(rows.at(-1)) - 5);
  const count = a => a.filter(s => s.wait >= 25).length + '/' + a.length;
  const time = r => r ? seconds(r).toFixed(3) : '—';
  const steady = p.windows.flatMap(w => w.rows);
  console.log('Pass', p.pass, '11/25ms trigger (s)', time(start), time(severe),
    'first image 2 (s)', time(rows.find(r => r[4] === 2)), 'behind', p.behind,
    p.affected.length ? 'steady fresh intervals' : 'fresh intervals', stats(steady.map(r => r.gap).filter(Number.isFinite)),
    'high waits', count(samples), 'first 40s', count(samples.filter(s => times.get(s.frame) < 40)),
    'last 5s', count(last), stats(last.map(s => s.wait)));
  if (p.watch.recovery) console.log(recoveryLine(p));
}
const high = matched.filter(s => s.wait >= 25);
console.log('Samples', matched.length, 'high wait', high.length,
  'slow assembly', matched.filter(s => s.assembly >= 25).length, 'both', high.filter(s => s.assembly >= 25).length);
console.log('During high waits, assembly', stats(high.map(s => s.assembly)), 'draw', stats(high.map(s => s.draw)));
console.log('Late presentations', late, 'paired', paired, 'late assembly gaps', assembled);
