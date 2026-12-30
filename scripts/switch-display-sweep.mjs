// node scripts/switch-display-sweep.mjs benchmarks [group-id] [--summary]
// node scripts/switch-display-sweep.mjs file1.json [file2.json ...] [--summary]
// Accepts display_sweep plus the older Test 5 backlog_search and Test 9
// wifi_rotation files. Use a group ID to isolate one launch. Each event
// owns its first affected interval and the next four. A reservation burst
// owns all its intervals plus four. Reset and startup samples are separate.
import assert from 'node:assert/strict';
import { readFileSync, readdirSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const cpuMs = ticks => ticks / 19200;
const fmt = x => Number.isFinite(x) ? x.toFixed(3) : '—';
const mean = xs => xs.reduce((s, x) => s + x, 0) / xs.length;
const delayedArms = ['control', 'reserve', 'drain', 'drain_redraw', 'drain_reserve'];
const adaptiveArms = { low: ['control', 'reserve', 'redraw'], moderate: delayedArms, severe: delayedArms };
const burstSize = { reserve3: 3, reserve10: 10, reserve60: 60, startup_reserve: 8 };
const extendedArms = [...delayedArms, ...Object.keys(burstSize), 'redraw', 'double', 'triple',
  'double_reserve', 'redraw_reserve', 'paced_start', 'startup_redraw', 'delayed_start'];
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
  const slots = new Map();
  return rows.map((v, i) => {
    assert(v.length === 20 && v.every(Number.isSafeInteger), 'Invalid GPU row');
    const prev = rows[i - 1];
    const contiguous = prev && prev[0] + 1 === v[0];
    if ((prev && !contiguous) || v[19]) issues.add('GPU trace loss');
    // Native fence_start is captured before the CPU waits on this command
    // slot. It does not tell us when the compositor released the image.
    if (!contiguous) slots.clear();
    const prior = slots.get(v[3]);
    slots.set(v[3], v);
    const row = {
      frame: v[1], kind: v[2], image: v[4], tick: v[8], acquire: cpuMs(v[7] - v[6]),
      beforeRetire: prior?.[12] > 0 ? v[6] < prior[12] : null,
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
  const expected = { redraw: 1, double: 2, triple: 3, double_reserve: 2, redraw_reserve: 1, startup_redraw: 1 }[e.action] ?? 0;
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
  // The reservation follows the first retained Present in both redraw
  // variants. In redraw_reserve the next submission is the fresh frame.
  const reserved = e.action === 'reserve' ? gpu[i + 1] :
    e.action === 'double_reserve' ? redraws[1] : e.action === 'redraw_reserve' ? fresh : null;
  if (['reserve', 'double_reserve', 'redraw_reserve'].includes(e.action) &&
      (!fresh || !reserved || reserved.image !== e.image || reserved.gap == null || reserved.request < 0 ||
        reserved.kind !== (e.action === 'double_reserve' ? 8 : 1)))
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

// Test 10 runs the gameplay controller alongside the original passive
// watcher. The controller logs its omissions on the owner trace, never as
// manual drain actions. Only accept them in the two explicit treatment banks.
function recoveryEvents(run, sweep, issues) {
  const watch = sweep?.starts, stats = watch?.recovery, rows = run.auto_omissions;
  const treatment = ['recovery_reference', 'recovery_40'].includes(watch?.bank);
  if (!treatment || sweep.mode !== 'starts' || sweep.arm !== 'observe' || sweep.events.length) {
    if (rows?.length || run.auto_omissions_dropped_rows) issues.add('automatic omission');
    if (treatment || stats) issues.add('invalid recovery assignment');
    return [];
  }
  if (!Array.isArray(rows) || run.auto_omissions_dropped_rows !== 0 ||
      stats?.skipped !== rows.length || rows.length > 2 || (rows.length && !stats.detected)) {
    issues.add('invalid recovery omission count or trace loss');
    return [];
  }
  const events = [];
  for (const row of rows) {
    const [frame, selected] = Array.isArray(row) ? row : [];
    const i = run.presented.findIndex(v => v[0] >= frame);
    if (row?.length !== 2 || !Number.isSafeInteger(frame) || !Number.isSafeInteger(selected) ||
        i < 1 || run.presented[i - 1][0] !== frame - 1 || run.presented[i][0] === frame ||
        selected < run.presented[i - 1][4] || selected > run.presented[i][3] ||
        (events.length && frame <= events.at(-1).frame)) {
      issues.add('recovery omission does not match displayed IDs and timing');
      return [];
    }
    events.push({ action: events.length ? 'second_drain' : 'drain', frame, selected_us: selected,
      completed: true, draws: 0 });
  }
  return events;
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
  const burst = events.length > 1 && events.every(e => e.action === 'reserve');
  if (burst && boundaries.some((e, i) => e.index !== boundaries[0].index + i))
    issues.add('interrupted reservation burst');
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
      if (!burst || e === boundaries[0])
        windows.push({ name: burst ? 'after burst' : 'after ' + e.action, rows: [] });
      last = i;
    }
    if (i - last < 5) affected.push(row);
    else windows.at(-1).rows.push(row);
  }
  return { windows, affected };
}

function measurement({ gpu, startup, graphics, observed, windows, affected, issues, early, monitor }) {
  if (!monitor && startup.filter(x => x.kind === 8).length + gpu.filter(x => x.kind === 8).length !==
      observed.reduce((n, e) => n + e.draws, 0)) issues.add('retained draw count mismatch');
  const final = windows.at(-1)?.rows ?? [];
  if (!final.some(x => x.wait != null)) issues.add('no final GPU samples');
  const last = observed.at(-1);
  const post = !last || early ? gpu : gpu.filter(x => x.frame >= last.frame + (last.action === 'reserve' ? 1 : 0));
  return {
    startup, entry: entryLine(startup, gpu), observed, windows, affected, issues: [...issues], final, cycle: rotation(post),
    images: [0, 1, 2].map(n => gpu.filter(x => x.image === n).length),
    behind: graphics.filter(v => v[14] === 1).length,
  };
}

// Each clock has its own origin. Join on frame number only, and compute
// differences on the same clock. A late first packet and a long assembly
// span are different observations, even when both delay the next Present.
function transportTiming(data, run, gpu, startup, induced) {
  const columns = data.network_columns;
  const valid = run.network_available && columns?.[0] === 'frame' &&
    columns[3] === 'first_packet_us' && columns[4] === 'last_packet_us' && columns[5] === 'assembled_us';
  const network = new Map(), draws = new Map();
  for (const r of valid ? run.network_frames ?? [] : []) {
    if (!Number.isSafeInteger(r[0])) continue;
    const ok = r.slice(3,6).every(Number.isSafeInteger) && r[3] > 0 && r[4] >= r[3] && r[5] >= r[4];
    network.set(r[0], network.has(r[0]) || !ok ? null : r);
  }
  for (const g of gpu) if (g.kind === 1)
    draws.set(g.frame, draws.has(g.frame) ? null : g);
  const timing = {
    frames: run.presented.length, late: 0, lateMatched: 0, lateFirst: 0, lateAssembly: 0,
    dropped: run.network_dropped_rows, assembly: [], lastToReady: [], matched: [],
    redraws: [...startup, ...gpu].filter(g => g.kind === 8).map(g => g.frame),
    mbps: run.report?.stats?.actual_video_mbps?.mean,
  };
  let prev;
  for (const [i, v] of run.presented.entries()) {
    const net = network.get(v[0]), g = draws.get(v[0]);
    if (i && !induced.has(v[0]) && v[4] - run.presented[i-1][4] > 25000) {
      timing.late++;
      if (net && prev) {
        timing.lateMatched++;
        if (net[3] - prev[3] > 25000) timing.lateFirst++;
        if (net[5] - prev[5] > 25000) timing.lateAssembly++;
      }
    }
    prev = net;
    if (!net) continue;
    const assembly = (net[5] - net[3]) / 1000;
    timing.assembly.push(assembly);
    timing.lastToReady.push((net[5] - net[4]) / 1000);
    if (g?.wait != null) timing.matched.push({ frame:v[0], assembly, wait:g.wait, draw:g.draw });
  }
  return timing;
}

function timingLine(t) {
  const slow = t.matched.filter(x => x.wait >= 25);
  const late = t.matched.filter(x => x.assembly >= 25);
  return [
    'Measured video ' + fmt(t.mbps) + ' Mbps',
    'stock redraw IDs ' + (t.redraws.join(',') || 'none'),
    'packet matches ' + t.assembly.length + '/' + t.frames + ' (trace loss ' + (t.dropped ?? 'unknown') + ')',
    'first packet→assembly ' + stats(t.assembly),
    'last packet→assembly ' + stats(t.lastToReady),
    'gaps >25 ms at Present ' + t.late + ', matched ' + t.lateMatched + ', first packet ' + t.lateFirst + ', assembled ' + t.lateAssembly,
    'paired GPU wait ' + metric(t.matched,'wait') + ', draw ' + metric(t.matched,'draw'),
    'GPU waits ≥25 ms ' + slow.length + '/' + t.matched.length + ', same-frame assembly ' + metric(slow,'assembly'),
    'assembly ≥25 ms on GPU samples ' + late.length + '/' + t.matched.length + ', same-frame GPU wait ' + metric(late,'wait'),
  ].join(' · ');
}

export function analyze(data) {
  const run = data.runs?.[0], drain = run?.drain, probe = drain?.probe, search = probe?.search;
  assert(search && data.runs.length === 1, 'Expected a single display sweep pass');
  const { arm, status, events, mode, baseline, series, rescue } = experiment(probe), issues = new Set();
  assert(!data.presented_columns || data.presented_columns[4] === 'presented_us', 'Unsupported presentation trace');
  assert(!drain.gpu_columns || drain.gpu_columns[14] === 'gpu_start_tick', 'Unsupported GPU trace');
  const modes = run.presentation_modes, display = modes?.[0]?.display;
  if (modes?.length !== 1 || !display?.triple_buffer || display.buffer_count !== 3 || display.swap_interval !== 0)
    issues.add('display changed or not triple buffered');
  if (drain.gpu_dropped || run.gpu_fifo_dropped_rows || run.presented_dropped_rows ||
      run.gpu_dropped_rows || run.mode_dropped_rows) issues.add('trace loss');
  const automatic = recoveryEvents(run, search.sweep, issues);
  if (run.presented.some(v => v[8])) issues.add('menu opened');
  if (search.silent && run.graphics.some(v => v[1] >= 0)) issues.add('unexpected overlay');
  if (/changed|interrupted|failed|unavailable|incomplete|no input|menu opened/i.test(probe.phase)) issues.add(probe.phase);
  const startup = gpuRows(search.startup_gpu ?? [], issues), gpu = gpuRows(drain.gpu, issues);
  const early = ['paced_start', 'startup_redraw', 'startup_reserve', 'delayed_start'].includes(arm);
  const split = rescue && events[1]?.action === 'drain';
  if (rescue && (!split || !['reserve', 'control'].includes(arm) || events[0]?.action !== arm ||
      search.attempt !== 1 || baseline !== 'severe')) issues.add('invalid rescue assignment');
  const tailIssues = split ? new Set(issues) : issues;
  const observed = (automatic.length ? automatic : events)
    .map((e, i) => describeEvent(e, early ? startup : gpu, i ? tailIssues : issues));
  if (!events.length && !['legacy_sweep', 'observe'].includes(arm)) issues.add('no trigger');
  if (burstSize[arm] && (observed.length !== burstSize[arm] ||
      observed.some((e, i) => e.action !== 'reserve' || (i && observed[i - 1].reserved !== e.fresh))))
    issues.add('incomplete reservation burst');
  if (arm === 'paced_start' && events.length !== 7) issues.add('incomplete start pacing');
  if (arm === 'drain_redraw' && !events.some(e => e.action === 'redraw')) issues.add('no follow-up redraw');
  if (arm === 'drain_reserve' && !events.some(e => e.action === 'reserve')) issues.add('no follow-up reserve');
  if (['scheduled', 'waiting', 'burst', 'recheck'].includes(status)) tailIssues.add('unfinished pass');
  const { windows, affected } = analyzeFrames(run.presented, gpu, early ? [] : observed, issues);
  const induced = new Set(automatic.length ? affected.map(row => row.frame) : []);
  const tr = search.transition;
  const reset = tr?.length >= 2 ? {
    gap: (tr[1][1] - tr[0][1]) / 1000,
    missing: tr.at(-1)[0] - tr[0][0] - (tr.length - 1),
  } : null;
  const profile = run.report?.profile;
  const pass = {
    timing: !split && (search.attempt === 1 || mode === 'starts') && mode ? transportTiming(data, run, gpu, startup, induced) : null,
    watch: search.sweep?.starts,
    id: search.id, pass: search.attempt, mode, series: series ?? search.id, baseline,
    arm: search.sweep?.starts?.recovery ? search.sweep.starts.bank : arm,
    extended: mode === 'extended' || !!search.sweep?.continue_extended,
    phase: status ?? probe.phase, route: data.route_sample, reset, sweep: !!search.sweep,
    config: [data.version, run.preset, profile?.codec, profile?.width, profile?.height, profile?.fps,
      profile?.bitrate_kbps, display?.operation_mode].join(' · '),
    settings: JSON.stringify([data.queue_settings, profile?.decoder_threads, display?.output_size,
      data.gpu_overlap, data.early_post_fence, data.queued_prep, data.adaptive_reserve]),
  };
  if (!split) return { ...pass, ...measurement({
    monitor: mode === 'baseline' || mode === 'starts',
    gpu, startup, graphics: run.graphics, observed, windows, affected, issues, early,
  }) };

  // A rescue is subsequent treatment on the same launch. End all primary
  // metrics at the omitted ID, including rotation and hitch attribution.
  const cut = events[1].frame;
  const count = run.presented.filter(v => v[0] < cut).length;
  const primary = measurement({
    gpu: gpu.filter(x => x.frame < cut), startup, graphics: run.graphics.slice(0, count),
    observed: observed.slice(0, 1), windows: windows.slice(0, 2),
    affected: affected.filter(x => x.frame < cut), issues,
  });
  const follow = measurement({
    gpu: gpu.filter(x => x.frame >= cut), startup: [], graphics: run.graphics.slice(count),
    observed: observed.slice(1), windows: windows.slice(2),
    affected: affected.filter(x => x.frame >= cut), issues: tailIssues,
  });
  return {
    ...pass, ...primary, phase: 'before rescue',
    rescue: {
      ...follow, id: pass.id, pass: 1, mode: 'rescue', baseline,
      arm: follow.observed.map(e => e.action).join(' → '), phase: pass.phase, before: primary.final,
    },
  };
}

const samples = (rows, key) => rows.map(r => r[key]).filter(Number.isFinite);
const metric = (rows, key) => stats(samples(rows, key));
function median(rows, key) {
  const a = samples(rows, key).sort((x, y) => x - y);
  return (a[Math.floor(a.length / 2)] + a[Math.ceil(a.length / 2) - 1]) / 2;
}

// Restrict the relapse check to the final steady window. Use one-second
// bins so a single Wi-Fi stall cannot be mistaken for persistent delay.
function recovery(p) {
  const bins = new Map();
  for (const row of p.final) {
    const second = Math.floor((row.at - p.final[0].at) / 1e6);
    if (!bins.has(second)) bins.set(second, []);
    if (row.wait != null) bins.get(second).push(row.wait);
  }
  let low = 0, longest = 0, relapse = null;
  for (const [s, waits] of bins) {
    if (waits.length < 5 || !bins.has(s - 1)) low = 0;
    if (waits.length >= 5 && waits.filter(x => x <= 9).length >= .8 * waits.length) {
      longest = Math.max(longest, ++low);
    } else {
      if (longest && relapse == null && waits.length >= 5 && waits.filter(x => x >= 11).length >= .8 * waits.length)
        relapse = s;
      low = 0;
    }
  }
  return { bins, longest, relapse };
}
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
  const title = p.mode === 'rescue' ? 'Same launch' : 'Pass ' + p.pass;
  const lines = ['', [title, p.mode, p.baseline, p.arm, p.phase].filter(Boolean).join(' · '),
    'Images 0/1/2 ' + p.images.join('/') + ' · queue hints ' + p.behind +
    ' · first image 2 in final window ' + (cycle.firstThird ?? 'none') +
    ' · longest three-image run ' + cycle.longest + ' draws (' + fmt(cycle.seconds) + ' s)' +
    ' · sustained to end ' + (cycle.atEnd ? fmt(cycle.tailSeconds) + ' s' : 'no')];
  if (p.issues.length) lines.push('Inconclusive · ' + p.issues.join(', '));
  if (p.reset) {
    const tail = (previous?.rescue ?? previous)?.final ?? [];
    const end = tail.at(-1)?.at;
    const before = tail.filter(x => x.at >= end - 1000000);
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
  const reservations = p.observed.filter(e => e.reserved);
  if (reservations.length) {
    const rows = reservations.map(e => e.reserved);
    lines.push('Reserved images ' + rows.map(r => r.image).join('') +
      ' · request before CPU slot retirement ' + rows.filter(r => r.beforeRetire).length +
      '/' + rows.filter(r => r.beforeRetire != null).length + ' known of ' + rows.length +
      ' · request ' + metric(rows, 'request') + ' · acquire ' + metric(rows, 'acquire') +
      ' · submit gap ' + metric(rows, 'gap'));
  }
  for (const e of burstSize[p.arm] ? p.observed.slice(0, 1) : p.observed) {
    const info = [e.action + ' at ' + e.frame, e.completed ? 'completed' : 'incomplete'];
    if (e.wait_us != null) info.push('recorded wait ' + fmt(e.wait_us / 1000) + ' ms');
    if (e.median_submit_to_gpu_us != null) info.push('prior median GPU wait ' + fmt(e.median_submit_to_gpu_us / 1000));
    if (e.median_end_us != null) info.push('prior median assembly→GPU end ' + fmt(e.median_end_us / 1000));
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
  const { bins } = recovery(p);
  lines.push('Final mean GPU wait per second ' +
    [...bins].map(([s, xs]) => '+' + s + '=' + fmt(mean(xs))).join(' '));
  if (p.rescue) lines.push(...passReport(p.rescue));
  return lines;
}

// Older recordings kept GPU-only startup rows separately from packet
// timing. Report this interval even if the paired window is completely clean.
function entryLine(startup, gpu) {
  const first = startup[0] ?? gpu[0];
  if (!first) return 'Startup unavailable';
  const rows = [...startup, ...gpu].filter(r => cpuMs(r.tick - first.tick) < 5000);
  const fresh = rows.filter(r => r.kind === 1 && r.wait != null);
  const high = fresh.filter(r => r.wait >= 25);
  const frame = r => r?.frame ?? 'none';
  return ['First 5s GPU wait ' + metric(fresh, 'wait'),
    '≥25 ms ' + high.length + '/' + fresh.length,
    'first high frame ' + frame(high[0]),
    'last high frame ' + frame(high.at(-1)),
    'first image 2 frame ' + frame(rows.find(r => r.image === 2)),
    'redraw frames ' + (rows.filter(r => r.kind === 8).map(r => r.frame).join(',') || 'none')].join(' · ');
}

function groupBy(passes, key) {
  const groups = new Map();
  for (const p of passes) {
    const k = key(p);
    if (!groups.has(k)) groups.set(k, []);
    groups.get(k).push(p);
  }
  return groups;
}

const outcomeColumns = 'Launch/pass | Mode | Baseline | Arm | Status | Gain ms | Longest low (bins) | Relapse s | Rotation at end (s) | GPU wait ms | Assembly→GPU end ms | >25 ms event/steady | Missing IDs event/steady';
export function recoveryLine(p) {
  const r = p.watch.recovery;
  const ms = us => us == null ? '—' : fmt(us / 1000);
  return [p.watch.bank, 'controller detected ' + r.detected, r.reason, 'skips ' + r.skipped,
    'startup animation ' + r.startup_animation_enabled,
    'baseline→recheck age ' + ms(r.baseline_us) + '→' + ms(r.recent_us) + ' ms',
    'omitted IDs ' + (p.observed.map(e => e.frame).join(',') || 'none'),
    'event gaps ms ' + (p.affected.map(x => x.frame + '=' + fmt(x.gap)).join(' ') || 'none')].join(' · ');
}

function outcome(p) {
  const { longest, relapse } = recovery(p);
  const before = p.before ?? (p.windows.length > 1 ? p.windows[0].rows : []);
  const gain = median(before, 'end') - median(p.final, 'end');
  const change = key => fmt(median(before, key)) + '→' + fmt(median(p.final, key));
  const steady = p.windows.flatMap(w => w.rows);
  const split = count => [p.affected, steady].map(count).join('/');
  return [p.pass === 1 ? p.id : p.id + '/' + p.pass, p.mode, p.baseline, p.arm,
    p.phase + (p.issues.length ? ' (inconclusive)' : ''), fmt(gain), longest, relapse ?? '—', fmt(p.cycle.tailSeconds),
    change('wait'), change('end'), split(rows => rows.filter(r => r.gap > 25).length),
    split(rows => rows.reduce((n, r) => n + r.missing, 0))].join(' | ');
}

function history(passes) {
  const loops = groupBy(passes.filter(p => p.mode === 'starts'), p => p.id);
  const starts = passes.filter(p => p.mode && p.mode !== 'starts' && p.pass === 1).sort((a, b) => a.id - b.id);
  const series = groupBy(passes.filter(p => p.extended), p => p.series);
  if (!starts.length && !series.size && !loops.size) return [];
  const lines = ['', 'Display diagnostics · stream starts and renderer resets',
    'Transport timings in ms show median/mean/p99. First-packet and assembly gaps compare the same successive displayed IDs.',
    'Medians show before intervention → final steady window. Positive gain means lower assembly→GPU end. Scanout is unobserved.',
    'Low and relapse use one-second bins with ≥5 samples and ≥80% GPU waits ≤9 ms or ≥11 ms respectively.',
    'Relapse is the first high bin after a low bin. Times start at the final steady window.'];
  for (const [id, trials] of loops) {
    trials.sort((a, b) => a.pass - b.pass);
    const seen = new Set(trials.map(p => p.pass));
    const missing = Array.from({length:20}, (_,i) => i+1).filter(n => !seen.has(n));
    const delayed = trials.filter(p => p.watch?.delayed || p.watch?.recovery?.detected);
    lines.push('', 'Renderer starts ' + id + ' · ' + trials.length + '/20 saved · ' + delayed.length + ' delay triggers',
      'Pass 1 is the natural launch. Later passes reopen only the renderer. A delay trigger can include moderate waits.');
    if (trials.some(p => p.watch?.recovery)) {
      lines.push('Triggers count either the passive watcher or the recovery controller once per pass. First trigger frame refers to the passive watcher.',
        'Event gaps include each omission and the next four intervals. Late transport comparisons exclude those intervals.');
    }
    if (missing.length) lines.push('Missing passes ' + missing.join(', '));
    for (const p of trials) {
      lines.push([p.pass === 1 ? 'Natural launch' : 'Reset ' + (p.pass - 1), p.route, p.config].filter(Boolean).join(' · '),
        outcomeColumns, outcome(p), p.entry +
        ' · longest alternating pair ' + (p.watch?.longest_pair ?? 'unknown') +
        ' · first trigger frame ' + (p.watch?.first_delayed_frame ?? 'none'));
      if (p.watch?.recovery) lines.push(recoveryLine(p));
      if (p.timing) lines.push(timingLine(p.timing));
    }
  }
  if (starts.some(p => p.rescue))
    lines.push('Rescue rows share the preceding launch. Their gain is relative to the primary window before the first omission. Coverage counts only the primary arm.');
  const routes = new Map(starts.map(p => [p.id, p.route]));
  const route = p => p.route ?? routes.get(p.id) ?? 'Unknown route';
  const config = p => JSON.stringify([route(p), p.config, p.settings]);
  const configurations = groupBy(starts, config);
  for (const group of configurations.values()) {
    const first = group[0];
    lines.push('', [route(first), first.config].join(' · '), outcomeColumns);
    for (const p of group) {
      lines.push(outcome(p), p.entry);
      if (p.timing) lines.push(timingLine(p.timing));
      if (p.rescue) lines.push(outcome(p.rescue));
    }
    const adaptive = group.filter(p => p.mode === 'adaptive');
    if (!adaptive.length) continue;
    lines.push('Adaptive coverage · valid starts/attempts');
    for (const [baseline, arms] of Object.entries(adaptiveArms)) {
      const missing = [];
      const counts = arms.map(arm => {
        const trials = adaptive.filter(p => p.baseline === baseline && p.arm === arm);
        const valid = trials.filter(p => !p.issues.length).length;
        if (!valid) missing.push(arm);
        return arm + ' ' + valid + '/' + trials.length;
      });
      lines.push([baseline, ...counts, 'missing ' + (missing.join(', ') || 'none')].join(' · '));
    }
  }
  for (const [id, group] of series) {
    const resets = group.filter(p => p.pass > 1).sort((a, b) => a.pass - b.pass);
    const missing = extendedArms.map((_, i) => i + 2).filter(n => !resets.some(p => p.pass === n));
    lines.push('', 'Extended series ' + id + ' · missing resets ' + (missing.join(', ') || 'none') +
      ' · inconclusive resets ' + (resets.filter(p => p.issues.length).map(p => p.pass).join(', ') || 'none'));
    for (const trials of groupBy(group, config).values()) {
      const rows = trials.filter(p => p.pass > 1).sort((a, b) => a.pass - b.pass);
      const untested = extendedArms.filter(arm => !rows.some(p => p.arm === arm && !p.issues.length));
      lines.push([route(trials[0]), trials[0].config].join(' · '),
        'No valid reset yet · ' + (untested.join(', ') || 'none'));
      if (rows.length) lines.push(outcomeColumns, ...rows.map(outcome));
    }
  }
  return lines;
}

export function report(passes, { summaryOnly = false } = {}) {
  const groups = groupBy(passes, p => p.id);
  const compact = history(passes);
  const lines = [
    'All timing in ms. Triples give median/mean/p99 unless labeled. Ages use calibrated video pass samples, excluding overlay and scanout.',
    'Event intervals include all affected fresh intervals plus four. Three-image rotation requires 60 consecutive cyclic draws.',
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
    if (summaryOnly && compact.length) continue;
    if (group[0].sweep && !group[0].mode) {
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
    if (routes.size > 1 || group.some(p => p.config !== group[0].config || p.settings !== group[0].settings)) {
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
  return (summaryOnly && compact.length ? compact : [...lines, ...compact]).join('\n');
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    let files = process.argv.slice(2);
    const summaryOnly = files.at(-1) === '--summary';
    if (summaryOnly) files.pop();
    assert(files.length, 'Run node scripts/switch-display-sweep.mjs <directory> [group-id] [--summary] or <files...>');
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
    if (passes.length) console.log(report(passes, { summaryOnly }));
  } catch (e) {
    console.error(e.message);
    process.exitCode = 1;
  }
}
