// node scripts/switch-receive-windows.mjs benchmark.json stream_diag.log.1 stream_diag.log
// Manual capture plus the matching logs, oldest first. Print aggregate data only.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const uint = x => Number.isSafeInteger(x) && x >= 0;
const sum = (rows, key) => rows.reduce((total, row) => total + row[key], 0);
function median(rows, key) {
  const sorted = rows.map(row => row[key]).sort((a, b) => a - b);
  return (sorted[Math.floor((rows.length - 1) / 2)] + sorted[Math.floor(rows.length / 2)]) / 2;
}

function audit(report, logs) {
  const { network_columns: columns, network_frames: frames } = report;
  assert(report.network_dropped_rows === 0 && frames?.length, 'Need a complete manual network recording');
  const keys = ['frame', 'first_packet_us', 'last_packet_us', 'assembled_us'].map(k => columns.indexOf(k));
  assert(keys.every(i => i >= 0) && new Set(columns).size === columns.length, 'Invalid network columns');
  const index = new Map();
  const spans = frames.map((row, i) => {
    const [id, first, last, end] = keys.map(k => row[k]);
    assert([id, first, last, end].every(uint) && first > 0 && first <= last && last <= end,
      'Invalid packet timestamps');
    assert(!i || (frames[i - 1][keys[0]] < id && frames[i - 1][keys[3]] <= end), 'Reordered frames');
    index.set(id, i);
    return last - first;
  });

  // Wall time only isolates the session in rotated logs. Join by received
  // ordinal, never by rounded seconds, raw frame ID differences or clock epoch.
  const end = Date.parse(report.stats.captured_at);
  const begin = end - (frames.at(-1)[keys[3]] - frames[0][keys[3]]) / 1000;
  const anchors = [], watches = [];
  for (const log of logs) {
    for (const line of readFileSync(log, 'utf8').split(/\r?\n/)) {
      if (!line.includes('Stream watch ms=') && !line.includes('tick t=')) continue;
      const at = Date.parse(line.slice(1, 20).replace(' ', 'T') + 'Z');
      if (!(at >= begin - 2000 && at <= end + 2000)) continue;
      const fields = Object.fromEntries([...line.matchAll(/\b(\w+)=(\S+)/g)].map(m => [m[1], m[2]]));
      if (line.includes('tick t=')) {
        const match = fields.rxFrame?.match(/^(\d+)~(\d+)us$/);
        if (!match) continue;
        const id = Number(match[1]);
        if (id < frames[0][keys[0]] || id > frames.at(-1)[keys[0]]) continue;
        assert(index.has(id), 'Tick names a missing network row');
        anchors.push({ ordinal: Number(fields.in), row: index.get(id), submitted: Number(match[2]) });
      } else {
        watches.push(fields);
      }
    }
  }
  assert(anchors.length >= 2, 'Need at least two matching frame anchors');
  const { ordinal } = anchors[0], last = anchors.at(-1).ordinal;
  const offset = ordinal - anchors[0].row;
  assert(last > ordinal && anchors.every((a, i) => uint(a.ordinal) && uint(a.submitted) && a.ordinal - a.row === offset &&
    (!i || anchors[i - 1].ordinal <= a.ordinal)), 'Inconsistent frame anchors or log order');
  // Check elapsed durations independently of the count join. A constant
  // difference in clock origins or callback latency cancels here.
  const elapsedError = anchors.map(a => Math.abs((a.submitted - anchors[0].submitted)
    - (frames[a.row][keys[3]] - frames[anchors[0].row][keys[3]])));

  const windows = [];
  for (let i = 1; i < watches.length; i++) {
    const a = watches[i - 1], b = watches[i];
    assert(+a.ms < +b.ms, 'Logs overlap, are out of order or span multiple sessions');
    // Busy snapshots lack rx. Never bridge those, a dropped heartbeat or a reset.
    const lo = Number(a.rx), hi = Number(b.rx);
    if (!(lo >= ordinal && hi <= last && lo <= hi) || a.gen !== b.gen ||
        b.udpTotal - a.udpTotal !== +b.udpDelta || Math.abs((b.ms - a.ms) * 1000 - b.cpuWindowUs) > 2000) continue;
    const recv = Number(b.recvUsMeanP99?.split('/')[0]);
    const work = Number(b.betweenReadsUsMeanP99?.split('/')[0]);
    if (!uint(recv) || !uint(work)) continue;
    const row = {
      datagrams: +b.udpDelta, recvLong: +b.recvOver4096us, workLong: +b.betweenOver4096us,
      timeouts: +b.recvTimeouts, cpu: +b.cpuReceiveUs, wall: +b.cpuWindowUs, recv, work,
      frames: hi - lo, slow: spans.slice(lo - offset + 1, hi - offset + 1).filter(t => t > 25000).length,
    };
    assert(Object.values(row).every(uint) && row.wall > 0, 'Incomplete heartbeat counters');
    windows.push(row);
  }
  assert(windows.length, 'No complete windows between matching anchors');
  console.log(`Matched ${anchors.length} ticks. Maximum elapsed-time difference from the first anchor was ${Math.max(...elapsedError)} us.`);
  console.log('Intervals use cumulative received counts (previous, current].');
  console.log('group,windows,frames,spans_over_25ms,datagrams,recv_over_4096us,between_over_4096us,timeouts,median_recv_mean_us,median_between_mean_us,receive_cpu_pct');
  for (const [name, rows] of [['all', windows], ['with_slow_span', windows.filter(w => w.slow)]]) {
    if (!rows.length) continue;
    const totals = ['frames', 'slow', 'datagrams', 'recvLong', 'workLong', 'timeouts'].map(k => sum(rows, k));
    console.log([name, rows.length, ...totals, median(rows, 'recv'), median(rows, 'work'),
      (100 * sum(rows, 'cpu') / sum(rows, 'wall')).toFixed(2)].join(','));
  }
  console.log('Spans run from first to last packet. A span can cross windows. Histograms and counters are sampled separately.');
  console.log('Receive includes waiting for new frames. Both timings include descheduling. Neither identifies an individual slow packet.');
}

const [capture, ...logs] = process.argv.slice(2);
if (!logs.length) {
  console.error('Usage: node scripts/switch-receive-windows.mjs benchmark.json oldest.log [newer.log ...]');
  process.exitCode = 1;
} else {
  try {
    audit(JSON.parse(readFileSync(capture, 'utf8')), logs);
  } catch (error) {
    console.error(error instanceof assert.AssertionError ? error.message : 'Check the recording and log files.');
    process.exitCode = 1;
  }
}
