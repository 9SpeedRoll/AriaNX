// node scripts/switch-display-sweep.mjs benchmarks [group-id]
// node scripts/switch-display-sweep.mjs file1.json [file2.json ...]
// Accepts display_sweep plus the older Test 5 backlog_search and Test 9
// wifi_rotation files. Use a group ID to isolate one launch. Each event
// owns its first affected interval and the next four. The last steady
// window runs to end of capture. Reset and startup samples are separate.
import assert from 'node:assert/strict';
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const cpuMs = ticks => ticks / 19200;
const fmt = x => Number.isFinite(x) ? x.toFixed(3) : '—';
const mean = xs => xs.reduce((s, x) => s + x, 0) / xs.length;
function stats(values) {
  if (!values.length) return '—';
  const a = [...values].sort((x, y) => x - y);
  const q = p => {
    const k = (a.length - 1) * p, i = Math.floor(k);
    return a[i] + (k - i) * ((a[i + 1] ?? a[i]) - a[i]);
  };
  return [q(.5), mean(a), q(.99)].map(fmt).join('/');
}

function gpuRows(raw, issues) {
  // Rows arrive on retirement, so restore submission order. The startup
  // prefix and recording may have independently restarted serial numbers.
  const rows = [...raw].sort((a, b) => a[0] - b[0]);
  const cal = rows.filter(v => v[16] > 0 && v[17] > 0 && v[18] >= v[16] && v[18] - v[16] <= 3840);
  return rows.map((v, i) => {
    assert(v.length === 20 && v.every(Number.isSafeInteger), 'Invalid GPU row');
    const prev = rows[i - 1];
    const contiguous = prev && prev[0] + 1 === v[0];
    if ((prev && !contiguous) || v[19]) issues.add('GPU trace loss');
    const row = {
      frame: v[1], kind: v[2], image: v[4], tick: v[8], acquire: cpuMs(v[7] - v[6]),
      request: contiguous ? cpuMs(v[6] - prev[11]) : null,
      gap: contiguous ? cpuMs(v[8] - prev[8]) : null,
      submitToReturn: cpuMs(v[11] - v[8]),
    };
    if (row.image < 0 || row.image > 2 || row.acquire < 0 || v[7] > v[8] || v[8] > v[11])
      issues.add('invalid GPU timing or image');
    if (!v[14] && !v[15]) return row;
    // 19.2 MHz CPU and 614.4 MHz GPU clocks. Use the nearest valid
    // calibration bracket within two seconds. Unsampled waits are unknown.
    const distance = c => Math.abs(c[16] - v[8]);
    const c = cal.reduce((a, b) => !a || distance(b) < distance(a) ? b : a, null);
    if (!c || distance(c) > 38400000 || v[14] <= 0 || v[15] <= v[14]) {
      issues.add('unusable GPU sample');
      return row;
    }
    const wait = cpuMs((v[14] - c[17]) / 32 + (c[16] + c[18]) / 2 - v[8]);
    const draw = (v[15] - v[14]) / 614400;
    if (wait < 0 || wait + draw > cpuMs(v[13] - v[8]) + .101) {
      issues.add('inconsistent GPU clocks');
      return row;
    }
    return { ...row, wait, draw };
  });
}

// Count only consecutive cyclic submissions. A lone sighting of slot 2,
// repeated image or missing row is insufficient evidence of persistence.
function rotation(rows) {
  let run = 0, longest = 0, seconds = 0;
  for (const [i, row] of rows.entries()) {
    if (row.gap == null || !i || row.image === rows[i - 1].image) run = 1;
    else if (run >= 2 && row.image === rows[i - 2].image) run = 2;
    else run++;
    if (run > longest) {
      longest = run;
      seconds = cpuMs(row.tick - rows[i + 1 - run].tick) / 1000;
    }
  }
  const first = rows.find(x => x.image === 2);
  return {
    longest: longest < 3 ? 0 : longest, seconds: longest < 3 ? 0 : seconds,
    firstThird: first?.frame, sustained: longest >= 60, atEnd: run >= 60,
    tailSeconds: run >= 60 ? cpuMs(rows.at(-1).tick - rows.at(-run).tick) / 1000 : 0,
  };
}

function describeEvent(e, gpu, issues) {
  const skip = ['drain', 'second_drain'].includes(e.action);
  const expected = { redraw: 1, double: 2, triple: 3, double_reserve: 2, startup_redraw: 1 }[e.action] ?? 0;
  const i = gpu.findIndex(x => x.kind === 1 && x.frame >= e.frame);
  const fresh = gpu[i];
  if (!e.completed) issues.add('incomplete ' + e.action);
  if (!fresh || (skip ? fresh.frame === e.frame : fresh.frame !== e.frame))
    issues.add('missing or mismatched ' + e.action + ' target');
  let j = i;
  while (j > 0 && gpu[j - 1].kind === 8) j--;
  const redraws = gpu.slice(j, i);
  if (redraws.length !== expected || e.draws !== expected ||
      redraws.some(x => x.frame !== gpu[j - 1]?.frame || x.frame >= e.frame))
    issues.add('redraw mismatch for ' + e.action);
  // A single reservation is made AFTER fresh Present. The double
  // variant reserves the second retained image after the first redraw.
  const reserved = e.action === 'reserve' ? gpu[i + 1] : e.action === 'double_reserve' ? redraws[1] : null;
  if (['reserve', 'double_reserve'].includes(e.action) &&
      (!fresh || !reserved || reserved.image !== e.image || reserved.gap == null ||
        reserved.kind !== (e.action === 'reserve' ? 1 : 8)))
    issues.add('reservation not confirmed');
  return { ...e, redraws, reserved, fresh };
}

function experiment(probe) {
  const s = probe.search;
  if (s.sweep) return s.sweep;
  // Reuse the historical controls without pooling them into the new arms.
  if (s.wifi_redraw != null) return {
    arm: s.wifi_redraw ? 'legacy_redraw' : 'legacy_control',
    events: (probe.stimuli ?? []).map(e => ({
      ...e, action: s.wifi_redraw ? 'redraw' : 'control', completed: true, draws: +s.wifi_redraw,
    })),
  };
  return {
    arm: probe.events.some(e => e.action === 'drain') ? 'legacy_drain' : 'legacy_sweep',
    events: probe.events.filter(e => e.action.endsWith('drain')).map(e => ({ ...e, draws: 0 })),
  };
}

function analyzeFrames(shown, gpu, events, issues) {
  const fresh = new Map();
  for (const row of gpu) if (row.kind === 1) {
    if (fresh.has(row.frame)) issues.add('duplicate fresh frame');
    fresh.set(row.frame, row);
  }
  // An omission owns the interval across the absent ID. Reserving after
  // Present can affect the following interval, never the preceding one.
  const boundaries = events.map(e => ({
    action: e.action, index: shown.findIndex(v => v[0] >= e.frame + (e.action === 'reserve' ? 1 : 0)),
  }));
  if (boundaries.some(e => e.index < 0)) issues.add('missing event interval');
  const windows = [{ name: events.length ? 'before' : 'recording', rows: [] }];
  const affected = [];
  let last = -Infinity;
  for (const [i, v] of shown.entries()) {
    const prev = shown[i - 1], frame = v[0], g = fresh.get(frame);
    assert(v.length === 9 && v.every(Number.isSafeInteger), 'Invalid presentation row');
    if (prev && (frame <= prev[0] || v[4] < prev[4])) issues.add('stream discontinuity');
    if (!g && i < shown.length - 2) issues.add('missing fresh submission');
    const row = {
      frame, at: v[4], gap: prev ? (v[4] - prev[4]) / 1000 : null,
      missing: prev ? Math.max(0, frame - prev[0] - 1) : 0, wait: g?.wait,
      request: g?.request, acquire: g?.acquire, fence: v[6] / 1000,
    };
    if (g?.wait != null) {
      // Align native Present end with owner return. GPU end excludes overlays.
      row.start = (v[4] - v[1]) / 1000 - g.submitToReturn + g.wait;
      row.end = row.start + g.draw;
    }
    for (const e of boundaries) if (e.index === i) {
      windows.push({ name: 'after ' + e.action, rows: [] });
      last = i;
    }
    if (i - last < 5) affected.push(row);
    else windows.at(-1).rows.push(row);
  }
  return { windows, affected };
}

export function analyze(data) {
  const run = data.runs?.[0], drain = run?.drain, probe = drain?.probe, search = probe?.search;
  assert(search && data.runs.length === 1, 'Expected a single display sweep pass');
  const { arm, status, events } = experiment(probe), issues = new Set();
  assert(!data.presented_columns || data.presented_columns[4] === 'presented_us', 'Unsupported presentation trace');
  assert(!drain.gpu_columns || drain.gpu_columns[14] === 'gpu_start_tick', 'Unsupported GPU trace');
  const modes = run.presentation_modes, display = modes?.[0]?.display;
  if (modes?.length !== 1 || !display?.triple_buffer || display.buffer_count !== 3 || display.swap_interval !== 0)
    issues.add('display changed or not triple buffered');
  if (drain.gpu_dropped || run.gpu_fifo_dropped_rows || run.presented_dropped_rows ||
      run.gpu_dropped_rows || run.mode_dropped_rows) issues.add('trace loss');
  if (run.auto_omissions?.length || run.auto_omissions_dropped_rows) issues.add('automatic omission');
  if (run.presented.some(v => v[8])) issues.add('menu opened');
  if (search.silent && run.graphics.some(v => v[1] >= 0)) issues.add('unexpected overlay');
  if (/changed|interrupted|failed|unavailable|incomplete|no input|menu opened/i.test(probe.phase)) issues.add(probe.phase);
  const startup = gpuRows(search.startup_gpu ?? [], issues), gpu = gpuRows(drain.gpu, issues);
  const early = ['paced_start', 'startup_redraw'].includes(arm);
  const observed = events.map(e => describeEvent(e, early ? startup : gpu, issues));
  if (!events.length && arm !== 'legacy_sweep') issues.add('no trigger');
  if (arm === 'paced_start' && events.length !== 7) issues.add('incomplete start pacing');
  if (arm === 'drain_redraw' && !events.some(e => e.action === 'redraw')) issues.add('no follow-up redraw');
  if (status === 'scheduled' || status === 'waiting') issues.add('unfinished pass');
  if (startup.filter(x => x.kind === 8).length + gpu.filter(x => x.kind === 8).length !==
      events.reduce((n, e) => n + e.draws, 0)) issues.add('retained draw count mismatch');
  const { windows, affected } = analyzeFrames(run.presented, gpu, early ? [] : observed, issues);
  const final = windows.at(-1).rows;
  if (!final.some(x => x.wait != null)) issues.add('no final GPU samples');
  const tr = search.transition;
  const reset = tr?.length >= 2 ? {
    gap: (tr[1][1] - tr[0][1]) / 1000,
    missing: tr.at(-1)[0] - tr[0][0] - (tr.length - 1),
  } : null;
  const profile = run.report?.profile;
  const last = observed.at(-1);
  const post = !last || early ? gpu : gpu.filter(x => x.frame >= last.frame + (last.action === 'reserve' ? 1 : 0));
  return {
    id: search.id, pass: search.attempt, arm, phase: status ?? probe.phase, route: data.route_sample,
    config: [data.version, run.preset, profile?.codec, profile?.width, profile?.height, profile?.fps,
      profile?.bitrate_kbps, display?.operation_mode].join(' · '),
    startup, reset, observed, windows, affected, issues: [...issues], final,
    images: [0, 1, 2].map(n => gpu.filter(x => x.image === n).length),
    behind: run.graphics.filter(v => v[14] === 1).length,
    cycle: rotation(post), sweep: !!search.sweep,
  };
}

const samples = (rows, key) => rows.map(r => r[key]).filter(Number.isFinite);
const metric = (rows, key) => stats(samples(rows, key));
function summary(label, rows) {
  const gap = samples(rows, 'gap'), long = gap.filter(ms => ms > 25);
  return [label, rows.length, samples(rows, 'wait').length, metric(rows, 'wait'),
    metric(rows, 'start'), metric(rows, 'end'), stats(gap),
    [long.length, fmt(long.reduce((a, b) => a + b, 0)), fmt(gap.length ? Math.max(...gap) : null)].join('/'),
    rows.reduce((total, row) => total + row.missing, 0),
    metric(rows, 'request'), metric(rows, 'acquire'), metric(rows, 'fence')].join(' | ');
}
const columns = 'Window | Frames | Marks | GPU wait | Assembly→GPU start | Assembly→GPU end | Fresh interval | >25 ms count/total, max gap | Missing IDs | Request | Acquire | Fence';

function edge(row) {
  return row ? 'image ' + row.image + ' request/acquire/submit gap ' +
    [row.request, row.acquire, row.gap].map(fmt).join('/') : 'no GPU row';
}

function passReport(p, previous) {
  const { startup, cycle } = p;
  const lines = ['', 'Pass ' + p.pass + ' · ' + p.arm + ' · ' + p.phase,
    'Images 0/1/2 ' + p.images.join('/') + ' · queue hints ' + p.behind +
    ' · first image 2 in final window ' + (cycle.firstThird ?? 'none') +
    ' · longest three-image run ' + cycle.longest + ' draws (' + fmt(cycle.seconds) + ' s)' +
    ' · sustained to end ' + (cycle.atEnd ? fmt(cycle.tailSeconds) + ' s' : 'no')];
  if (p.issues.length) lines.push('Inconclusive · ' + p.issues.join(', '));
  if (p.reset) {
    const end = previous?.final?.at(-1)?.at;
    const before = previous?.final.filter(x => x.at >= end - 1000000) ?? [];
    const after = startup.filter(x => cpuMs(x.tick - startup[0].tick) < 1000);
    lines.push('Reset gap ' + fmt(p.reset.gap) + ' ms · missing IDs across reset and next four intervals ' +
      p.reset.missing + ' · GPU wait last recorded second → first second after reset ' +
      metric(before, 'wait') + ' → ' + metric(after, 'wait'));
  }
  if (startup.length) {
    const first = startup.slice(0, 10);
    lines.push('Startup images ' + first.map(x => x.image).join('') +
      ' · submit gaps ' + first.slice(1).map(x => fmt(x.gap)).join(' ') +
      ' · first GPU waits ' + startup.filter(x => x.wait != null).slice(0, 3)
        .map(x => fmt(x.wait) + ' at +' + fmt(cpuMs(x.tick - startup[0].tick))).join(', '));
  }
  for (const e of p.observed) {
    const info = [e.action + ' at ' + e.frame, e.completed ? 'completed' : 'incomplete'];
    if (e.wait_us != null) info.push('recorded wait ' + fmt(e.wait_us / 1000) + ' ms');
    if (e.median_submit_to_gpu_us != null) info.push('prior median GPU wait ' + fmt(e.median_submit_to_gpu_us / 1000));
    if (e.preparation_us) info.push('acquire/fence ' + e.preparation_us.map(x => fmt(x / 1000)).join('/'));
    if (e.action === 'reserve') info.push(edge(e.reserved));
    else if (e.redraws.length) info.push(...e.redraws.map(x => 'retained ' + edge(x)), 'fresh ' + edge(e.fresh));
    lines.push(info.join(' · '));
  }
  lines.push(columns, ...p.windows.map(w => summary(w.name, w.rows)));
  if (p.affected.length) lines.push(summary('event intervals', p.affected),
    'Event gaps ' + p.affected.map(x => x.frame + '=' + fmt(x.gap)).join(' '));
  const hitches = p.windows.flatMap(w => w.rows.filter(x => x.gap > 25));
  if (hitches.length) lines.push('Steady hitches ' + hitches.map(x => x.frame + '=' + fmt(x.gap)).join(' '));
  // Keep relapses visible even when the full final window averages low.
  const bins = new Map();
  for (const row of p.final) {
    const second = Math.floor((row.at - p.final[0].at) / 1e6);
    if (!bins.has(second)) bins.set(second, []);
    if (row.wait != null) bins.get(second).push(row.wait);
  }
  lines.push('Final mean GPU wait per second ' +
    [...bins].map(([s, xs]) => '+' + s + '=' + fmt(mean(xs))).join(' '));
  return lines;
}

export function report(passes) {
  const groups = new Map();
  for (const p of passes) {
    if (!groups.has(p.id)) groups.set(p.id, []);
    groups.get(p.id).push(p);
  }
  const lines = [
    'All timing in ms. Triples give median/mean/p99 unless labeled. Ages use calibrated video pass samples, excluding overlay and scanout.',
    'Event intervals include the first affected fresh interval and the next four. Three-image rotation requires 60 consecutive cyclic draws.',
    'Request measures the start of acquisition from the previous native Present return. Natural launches are separate from renderer resets.',
  ];
  for (const [id, group] of groups) {
    group.sort((a, b) => a.pass - b.pass);
    const arms = new Map();
    // The launch route can be absent from later files of the same group.
    const routes = new Set(group.map(x => x.route).filter(Boolean));
    lines.push('', ['Group ' + id, ...routes, group[0].config].join(' · '));
    const seen = new Set(group.map(p => p.pass));
    assert(seen.size === group.length, 'Duplicate pass in group ' + id);
    if (group[0].sweep) {
      const missing = Array.from({ length: 11 }, (_, i) => i + 1).filter(n => !seen.has(n));
      if (missing.length) lines.push('Incomplete sweep · missing passes ' + missing.join(', '));
    }
    for (const [i, p] of group.entries()) {
      const prev = group[i - 1];
      lines.push(...passReport(p, prev?.pass === p.pass - 1 ? prev : null));
      const key = (p.pass === 1 ? 'natural ' : '') + p.arm;
      if (!arms.has(key)) arms.set(key, []);
      arms.get(key).push(p);
    }
    if (routes.size > 1 || group.some(p => p.config !== group[0].config)) {
      lines.push('Mixed configurations. Review passes separately.');
      continue;
    }
    lines.push('', 'Final steady windows by arm · valid passes/total · sustained to end/valid', columns);
    for (const [arm, trials] of arms) {
      const valid = trials.filter(p => !p.issues.length);
      const held = valid.filter(p => p.cycle.atEnd).length;
      lines.push(summary(arm + ' · ' + valid.length + '/' + trials.length + ' · ' + held + '/' + valid.length,
        valid.flatMap(p => p.final)));
    }
  }
  return lines.join('\n');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    let files = process.argv.slice(2);
    assert(files.length, 'Run node scripts/switch-display-sweep.mjs <directory> [group-id] or <files...>');
    if (statSync(files[0]).isDirectory()) {
      const [dir, id] = files;
      assert(files.length <= 2 && (!id || /^\d+$/.test(id)), 'Expected directory and optional numeric group ID');
      files = readdirSync(dir).filter(file => {
        const m = file.match(/^(?:display_sweep|backlog_search|wifi_rotation)_(\d+)_\d+_\d+\.json$/);
        return m && (!id || m[1] === id);
      }).map(file => join(dir, file));
    }
    assert(files.length, 'No matching display captures');
    const passes = [];
    for (const file of files) {
      try {
        passes.push(analyze(JSON.parse(readFileSync(file, 'utf8'))));
      } catch (e) {
        console.error(file, e.message);
        process.exitCode = 1;
      }
    }
    if (passes.length) console.log(report(passes));
  } catch (e) {
    console.error(e.message);
    process.exitCode = 1;
  }
}
