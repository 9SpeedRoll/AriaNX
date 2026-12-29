import assert from 'node:assert/strict';
import test from 'node:test';
import { analyze, report } from './switch-display-sweep.mjs';

function capture(arm, pass = 1, rescue = []) {
  const search = { id: 123, attempt: pass, sweep: { arm, events: [] }, startup_gpu: [] };
  const run = {
    presented: [], graphics: [], preset: 'Low Latency',
    presentation_modes: [{ display: { triple_buffer: true, buffer_count: 3, swap_interval: 0 } }],
    drain: { probe: { search, phase: 'Finished' }, gpu: [] },
  };
  const startup = ['paced_start', 'startup_redraw', 'startup_reserve', 'delayed_start'].includes(arm);
  const target = startup ? arm === 'startup_redraw' ? 3 : 1 : 100;
  const draws = { triple: 3, double: 2, double_reserve: 2, redraw: 1, redraw_reserve: 1, startup_redraw: 1 }[arm] ?? 0;
  const action = arm.startsWith('drain_') ? 'drain' : arm;
  const event = { frame: target, action, completed: true, draws, image: null, wait_us: null };
  if (arm !== 'observe') search.sweep.events.push(event);
  const burst = { reserve3: 3, reserve10: 10, reserve60: 60, startup_reserve: 8 }[arm];
  if (burst) search.sweep.events = Array.from({ length: burst }, (_, i) => ({
    ...event, frame: target + i, action: 'reserve',
  }));
  if (arm === 'paced_start') {
    search.sweep.events = Array.from({ length: 7 }, (_, i) => ({ ...event, frame: i + 2, wait_us: 1200 }));
  }
  if (arm === 'drain_redraw') search.sweep.events.push(
    { ...event, action: 'second_drain', frame: 140 },
    { ...event, action: 'redraw', frame: 180, draws: 1 },
  );
  if (arm === 'drain_reserve') search.sweep.events.push({ ...event, action: 'reserve', frame: 180 });
  rescue.forEach((action, i) => search.sweep.events.push({
    ...event, action, frame: target + 610 * (i + 1), draws: +(action === 'redraw'),
  }));
  const recovery = search.sweep.events.at(-1)?.frame;
  const sequence = (gpu, from, to) => {
    let nextImage = 0;
    const draw = (frame, kind, tick) => {
      const prev = gpu.at(-1);
      const reserve = search.sweep.events.find(e => e.action === 'reserve' && prev?.[1] === e.frame) ??
        (prev?.[2] === 8 && (arm === 'double_reserve' && kind === 8 || arm === 'redraw_reserve' && kind === 1) ? event : null);
      const start = reserve ? prev[11] + 120 : tick - 4000;
      const image = reserve && !burst && !rescue.length ? 2 : nextImage;
      if (reserve) reserve.image = image;
      nextImage = (image + 1) % (frame < (rescue.length ? recovery : target) ? 2 : 3);
      const lag = frame < target ? 32 : rescue.length && frame < recovery ? 31 : 1;
      const gpuStart = (tick + lag * 19200) * 32 + 12345;
      const cal = (frame - from) % 60 === 0 ? [tick - 12, tick * 32 + 12345, tick + 12] : [0, 0, 0];
      gpu.push([gpu.length + 1, frame, kind, gpu.length % 2, image, 0, start, start + 2500,
        tick, tick + 100, tick + 500, tick + 1920, tick + 700000, tick + 701000,
        gpuStart, gpuStart + 614400, ...cal, 0]);
    };
    for (let i = from; i < to; i++) {
      const t = 20000000 + i * 320000, e = search.sweep.events.find(x => x.frame === i);
      if (e?.action.includes('drain')) continue;
      for (let n = e?.draws ?? 0; n; n--) draw(i - 1, 8, t - n * 9600);
      draw(i, 1, t);
      if (gpu === run.drain.gpu) {
        const us = Math.round(i * 1e6 / 60);
        run.presented.push([i, us, us + 3000, us + 6000, us + 6100, 150, 0, 100, 0]);
        run.graphics.push(new Array(15).fill(0));
      }
    }
  };
  sequence(search.startup_gpu, 1, 60);
  sequence(run.drain.gpu, 60, rescue.length ? recovery + 180 : 300);
  return { runs: [run] };
}

test('repeat startup summary separates natural launch from resets and reports missing passes', () => {
  const passes = [1,3].map(i => {
    const data = capture('observe', i);
    Object.assign(data.runs[0].drain.probe.search.sweep, {
      mode:'starts', status:i === 3 ? 'two_image_delay' : 'no_sustained_delay',
      starts:{delayed:i === 3, longest_pair:99, first_delayed_frame:i === 3 ? 75 : null},
    });
    return analyze(data);
  });
  const text = report(passes, {summaryOnly:true});
  assert.match(text,/2\/20 saved · 1 delay triggers/);
  assert.match(text,/Natural launch/);
  assert.match(text,/Reset 2/);
  assert.match(text,/Missing passes 2, 4/);
  assert.match(text,/first trigger frame 75/);
  assert.match(text,/First 5s GPU wait/);
  assert.match(text,/first high frame 1 · last high frame 99/);
  assert.ok(passes[1].timing);
});

function treatment(bank, count) {
  const data = capture(['observe', 'drain', 'drain_redraw'][count]);
  const run = data.runs[0], sweep = run.drain.probe.search.sweep;
  run.auto_omissions = [100, 140].slice(0, count).map(id => [id, Math.round(id * 1e6 / 60) + 6000]);
  run.auto_omissions_dropped_rows = 0;
  Object.assign(sweep, {
    arm: 'observe', mode: 'starts', status: 'no_sustained_delay', events: [],
    starts: { bank, delayed: false, first_delayed_frame: null, recovery: {
      startup_animation_enabled: true, detected: !!count, skipped: count,
      reason: ['observing', 'first_drain', 'second_drain'][count],
      baseline_us: count ? 46000 : null, recent_us: count === 2 ? 29000 : null,
    } },
  });
  return data;
}

test('Test 10 separates the controller from the passive trigger and keeps induced gaps out of transport stalls', () => {
  for (const bank of ['recovery_reference', 'recovery_40']) for (const count of [0, 1, 2]) {
    const data = treatment(bank, count), run = data.runs[0];
    for (const row of run.presented) if (row[0] >= 230) row[4] += 12000;
    const p = analyze(data);
    assert.deepEqual(p.issues, []);
    assert.equal(p.arm, bank);
    assert.equal(p.watch.delayed, false);
    assert.equal(p.affected.length, count * 5);
    assert.equal(p.timing.late, 1);
    assert.deepEqual(p.affected.filter(r => r.missing).map(r => r.frame), [101, 141].slice(0, count));
    const text = report([p], { summaryOnly: true });
    assert(text.includes((count ? 1 : 0) + ' delay triggers'));
    assert(text.includes('skips ' + count));
    if (count) assert.match(text, /event gaps ms 101=33\.33/);
    if (count === 2) assert.match(text, /baseline→recheck age 46\.000→29\.000 ms/);
  }
});

test('monitor omissions require a recovery bank and matching, complete owner events', () => {
  for (const mutate of [
    (run, w) => { w.bank = 'reference'; delete w.recovery; },
    (run, w) => { w.bank = { stress: 1 }; },
    (run, w) => { delete w.recovery; },
    (run, w) => { w.recovery.skipped = 1; },
    (run, w) => { w.recovery.detected = false; },
    (run, w) => { run.auto_omissions.push([200, 3333333]); w.recovery.skipped = 3; },
    run => { run.auto_omissions_dropped_rows = 1; },
    run => { run.auto_omissions[0][0]++; },
    run => { run.auto_omissions[0][1] = 0; },
    run => { run.auto_omissions.reverse(); },
    run => { run.drain.probe.search.sweep.mode = 'baseline'; },
  ]) {
    const data = treatment('recovery_40', 2), run = data.runs[0];
    mutate(run, run.drain.probe.search.sweep.starts);
    const p = analyze(data);
    assert.match(p.issues.join(), /automatic omission|recovery/);
    assert.equal(p.affected.length, 0);
  }
});

test('reserve matches the following image and measures actual dequeue timing', () => {
  const p = analyze(capture('reserve'));
  assert.deepEqual(p.issues, []);
  assert.equal(p.observed[0].reserved.image, 2);
  assert.equal(p.observed[0].reserved.request, 120 / 19200);
  assert.equal(p.affected[0].frame, 101);
  assert.equal(p.affected.length, 5);
  assert.equal(p.windows[0].rows[0].wait, 32);
  assert.equal(p.final[0].wait, 1);
  assert.equal(p.final[0].start, 7);
  assert.equal(p.final[0].end, 8);
  assert(p.cycle.atEnd);
  assert.match(report([p]), /Incomplete sweep · missing passes 2,/);
});

test('verify each retained redraw and the reserved image inside a burst', () => {
  for (const [arm, n] of [['redraw', 1], ['double', 2], ['triple', 3], ['double_reserve', 2]]) {
    const data = capture(arm), p = analyze(data);
    assert.deepEqual(p.issues, []);
    const e = p.observed[0];
    assert.equal(e.redraws.length, n);
    assert.equal(e.fresh.gap, .5);
    if (arm === 'double_reserve') assert.equal(e.reserved, e.redraws[1]);
    data.runs[0].drain.gpu.find(v => v[2] === 8)[2] = 2;
    assert.match(analyze(data).issues.join(), /redraw mismatch/);
  }
});

test('assign both intentional omissions to affected intervals and keep later gaps visible', () => {
  const data = capture('drain_redraw'), run = data.runs[0];
  for (const v of run.presented) if (v[0] >= 230) v[4] += 12000;
  const p = analyze(data);
  assert.deepEqual(p.issues, []);
  assert.deepEqual(p.affected.filter(v => v.missing).map(v => v.frame), [101, 141]);
  assert.equal(p.windows.length, 4);
  assert.equal(p.affected.length, 15);
  assert.equal(p.final.filter(v => v.gap > 25).length, 1);
  assert.match(report([p]), /Steady hitches 230=28\.66/);
});

test('startup actions are verified in the prefix and reset transitions stay separate', () => {
  const p = analyze(capture('startup_redraw')), data = capture('paced_start', 2);
  data.runs[0].drain.probe.search.transition = [[10, 1000], [14, 81000], [15, 98000]];
  const s = analyze(data);
  for (const x of [p, s]) {
    assert.deepEqual(x.issues, []);
    assert.equal(x.affected.length, 0);
  }
  assert.equal(s.reset.gap, 80);
  assert.equal(s.reset.missing, 3);
  const text = report([s, p]);
  assert.match(text, /Reset gap 80\.000/);
  assert.match(text, /natural startup_redraw · 1\/1/);
  assert.throws(() => report([p, p]), /Duplicate pass/);
});

test('exclude missed interventions, wrong images and unreliable GPU traces from arm totals', () => {
  for (const [alter, issue] of [
    [(s) => { s.sweep.events = []; }, 'no trigger'],
    [(s) => { s.sweep.events[0].completed = false; }, 'incomplete reserve'],
    [(s) => { s.sweep.events[0].image = 1; }, 'reservation not confirmed'],
    [(_, gpu) => gpu.splice(30, 1), 'GPU trace loss'],
    [(_, gpu) => gpu.forEach(v => v[18] = v[16] + 5000), 'no final GPU samples'],
    [(_, gpu) => gpu.forEach(v => v[14] = v[15] = 0), 'no final GPU samples'],
  ]) {
    const data = capture('reserve'), d = data.runs[0].drain;
    alter(d.probe.search, d.gpu);
    const p = analyze(data);
    assert(p.issues.includes(issue), p.issues.join());
    assert.match(report([p]), /natural reserve · 0\/1/);
  }
});

test('distinguish sustained rotation from a single image 2 and late relapse', () => {
  const data = capture('control'), gpu = data.runs[0].drain.gpu;
  for (const row of gpu.slice(-20)) row[4] = row[0] % 2;
  const p = analyze(data);
  assert(p.cycle.sustained);
  assert(!p.cycle.atEnd);
  for (const row of gpu) row[4] = row[0] === 120 ? 2 : row[0] % 2;
  assert(!analyze(data).cycle.sustained);
});

test('keep an ineligible drain, partial start and interrupted follow-up out of completed arms', () => {
  for (const arm of ['drain', 'drain_redraw', 'paced_start']) {
    const data = capture(arm);
    const sweep = data.runs[0].drain.probe.search.sweep;
    sweep.events.pop();
    sweep.status = 'no_stable_window';
    const p = analyze(data);
    assert.match(p.issues.join(), /no trigger|no follow-up redraw|incomplete start pacing/);
    assert.match(report([p]), /no_stable_window/);
  }
});

test('group a launch-only route with its resets but do not pool different configurations', () => {
  const a = capture('reserve'), b = capture('control', 2);
  a.route_sample = 'Wi-Fi';
  const compare = () => report([analyze(b), analyze(a)]);
  assert.match(compare(), /Final steady windows by arm/);
  b.route_sample = 'USB';
  assert.match(compare(), /Mixed configurations/);
  b.route_sample = null;
  b.runs[0].report = { profile: { bitrate_kbps: 30000 } };
  assert.match(compare(), /Mixed configurations/);
});

function test3(arm, pass = 1, baseline = 'severe', id = 123, rescue = []) {
  const data = capture(arm, pass, rescue);
  const s = data.runs[0].drain.probe.search;
  s.id = id;
  Object.assign(s.sweep, {
    mode: pass === 1 ? 'adaptive' : 'extended', baseline, series: 123, status: 'completed',
    rescue: !!rescue.length, continue_extended: !!rescue.length,
  });
  data.route_sample = 'USB';
  return data;
}

test('each reserved image in a burst must match the next submission, with one disturbance window', () => {
  for (const n of [3, 10, 60]) {
    const data = test3('reserve' + n, 2);
    const p = analyze(data);
    assert.deepEqual(p.issues, []);
    assert.equal(p.observed.length, n);
    assert(p.observed.every(e => e.reserved.request === 120 / 19200 && e.reserved.beforeRetire));
    assert.equal(p.windows.length, 2);
    assert.equal(p.affected.length, n + 4);
    assert.equal(p.final[0].frame, n + 105);
    assert.match(report([p]), new RegExp('before CPU slot retirement ' + n + '/' + n));
    const events = data.runs[0].drain.probe.search.sweep.events;
    events[1].image = (events[1].image + 1) % 3;
    assert(analyze(data).issues.includes('reservation not confirmed'));
    events.splice(1, 1);
    assert(analyze(data).issues.includes('incomplete reservation burst'));
  }
});

test('new warmup arms use startup rows only, including unknown previous slot retirement', () => {
  for (const arm of ['delayed_start', 'startup_reserve']) {
    const p = analyze(test3(arm, 3));
    assert.deepEqual(p.issues, []);
    assert.equal(p.affected.length, 0);
    assert.equal(p.observed[0].fresh.frame, 1);
    if (arm === 'startup_reserve') {
      assert.equal(p.observed.length, 8);
      assert.equal(p.observed[0].reserved.beforeRetire, null);
    }
  }
});

test('reserve after retained Present targets fresh, reserve after drain targets the subsequent frame', () => {
  const redraw = test3('redraw_reserve', 2), drain = test3('drain_reserve');
  const r = analyze(redraw), d = analyze(drain);
  assert.deepEqual(r.issues, []);
  assert.deepEqual(d.issues, []);
  assert.equal(r.observed[0].reserved, r.observed[0].fresh);
  assert.equal(r.affected[0].frame, 100);
  assert.equal(d.observed[1].reserved.frame, 181);
  assert.equal(d.affected[5].frame, 181);
  drain.runs[0].drain.probe.search.sweep.events.pop();
  assert(analyze(drain).issues.includes('no follow-up reserve'));
});

test('natural coverage is stratified by baseline, route and bitrate, with observer and missed arms visible', () => {
  const control = test3('control'), reserve = test3('reserve', 1, 'severe', 124);
  const observed = test3('observe', 1, 'rotating', 125);
  const reset = test3('drain', 2), missed = test3('drain_reserve', 1, 'moderate', 126);
  missed.runs[0].drain.probe.search.sweep.events.pop();
  const history = () => report([control, reserve, reset, observed, missed].map(analyze));
  assert.deepEqual(analyze(observed).issues, []);
  assert.match(history(), /severe · control 1\/1 · reserve 1\/1 · drain 0\/0 .*missing drain, drain_redraw, drain_reserve/);
  assert.match(history(), /moderate .*drain_reserve 0\/1/);
  assert.match(history(), /125 \| adaptive \| rotating \| observe/);
  assert.doesNotMatch(history(), /Incomplete sweep/);
  reserve.route_sample = 'Wi-Fi';
  assert.doesNotMatch(history(), /severe · control 1\/1 · reserve 1\/1/);
  reserve.route_sample = 'USB';
  reserve.runs[0].report = { profile: { bitrate_kbps: 40000 } };
  assert.doesNotMatch(history(), /severe · control 1\/1 · reserve 1\/1/);
});

test('rolling extended progress survives another adaptive launch without joining its timing windows', () => {
  const first = test3('reserve'), next = test3('redraw', 1, 'low', 124);
  for (const data of [first, next]) data.runs[0].drain.probe.search.sweep.continue_extended = true;
  assert.match(report([analyze(first)]), /Extended series 123 · missing resets 2, 3/);
  const text = report([first, test3('reserve', 2), next, test3('triple', 3, 'low', 124)].map(analyze));
  assert.match(text, /Extended series 123 · missing resets 4, 5/);
  assert.equal(text.match(/Extended series/g).length, 1);
  assert.match(text, /low · control 0\/0 · reserve 0\/0 · redraw 1\/1/);
});

test('compact report distinguishes missing passes, ineligible arms and mixed settings across resumes', () => {
  const first = test3('observe', 1, 'unknown'), reset = test3('reserve3', 2);
  const resume = test3('reserve', 1, 'low', 124), incomplete = test3('reserve10', 3, 'low', 124);
  for (const data of [first, resume]) data.runs[0].drain.probe.search.sweep.continue_extended = true;
  incomplete.runs[0].drain.probe.search.sweep.events.pop();
  reset.route_sample = incomplete.route_sample = null;
  const compact = () => report([first, reset, resume, incomplete].map(analyze), { summaryOnly: true });
  assert.doesNotMatch(compact(), /Final steady windows|before CPU slot|^Pass /m);
  assert.match(compact(), /124\/3 \| extended \| low \| reserve10 .*inconclusive/);
  assert.match(compact(), /missing resets 4, 5, .*inconclusive resets 3/);
  assert.match(compact(), /No valid reset yet .*reserve10/);
  assert.doesNotMatch(compact(), /No valid reset yet .*reserve3/);
  resume.queue_settings = incomplete.queue_settings = { jitter_buffer: true };
  assert.equal(compact().match(/No valid reset yet/g).length, 2);
  assert.match(compact(), /No valid reset yet .*reserve3/);
});

test('quantify median assembly gain and flag a later high-wait second despite sustained rotation', () => {
  const data = test3('reserve');
  for (const row of data.runs[0].drain.gpu) if (row[1] >= 230) {
    row[14] += 19 * 614400;
    row[15] += 19 * 614400;
  }
  assert.match(report([analyze(data)]), /severe \| reserve \| completed \| 31\.000 \| 2 \| 2 \|/);
});

test('severe rescue cannot credit its rotation, latency gain or omissions to the original natural arm', () => {
  for (const arm of ['reserve', 'control']) {
    const data = test3(arm, 1, 'severe', 123, ['drain', 'second_drain', 'redraw']);
    data.runs[0].graphics[800][14] = 1;
    const p = analyze(data), r = p.rescue;
    assert.deepEqual(p.issues, []);
    assert.deepEqual(r.issues, []);
    assert.equal(p.final.at(-1).frame, 709);
    assert.equal(p.images[2], 0);
    assert.equal(p.behind, 0);
    assert(!p.cycle.sustained);
    assert.equal(p.affected.length, 5);
    assert.equal(r.affected.length, 15);
    assert.equal(r.affected[0].frame, 711);
    assert.equal(r.behind, 1);
    assert(r.cycle.atEnd);
    const text = report([p]);
    assert.match(text, /Same launch · rescue · severe · drain → second_drain → redraw/);
    assert.match(text, /natural (control|reserve) · 1\/1 · 0\/1 .*31\.000\/31\.000\/31\.000/);
    const compact = report([p], { summaryOnly: true });
    assert.match(compact, /123 \| adaptive .*before rescue \| 1\.000 .*32\.000→31\.000 .*0\/0 \| 0\/0/);
    assert.match(compact, /123 \| rescue .*completed \| 30\.000 .*31\.000→1\.000 .*2\/0 \| 2\/0/);
    assert.match(compact, /severe · .*drain 0\/0 · drain_redraw 0\/0/);
  }
});

test('an incomplete rescue remains separate from a completed control window', () => {
  const data = test3('control', 1, 'severe', 123, ['drain']);
  const s = data.runs[0].drain.probe.search.sweep;
  s.events[1].completed = false;
  s.status = 'scheduled';
  const p = analyze(data);
  assert.deepEqual(p.issues, []);
  assert(p.rescue.issues.includes('incomplete drain'));
  assert.match(report([p]), /severe · control 1\/1 · reserve 0\/0 · drain 0\/0/);
});

test('transport and post-submit delays stay separate even when both equal 32 ms', () => {
  const data = capture('observe');
  const r = data.runs[0];
  Object.assign(r.drain.probe.search.sweep, { mode:'baseline', status:'observed' });
  data.network_columns = ['frame','rtp_timestamp','host_latency_us','first_packet_us','last_packet_us','assembled_us'];
  r.network_available = true;
  r.network_frames = r.presented.map(([id]) => {
    const t = 500000000 + id * 16667;
    return [id,0,0,t,t + 500,t + (id === 150 ? 32000 : 1000)];
  }).reverse();
  r.report = {stats:{actual_video_mbps:{mean:37.3}}};
  // The production watcher may submit a retained picture during warmup.
  r.drain.probe.search.startup_gpu[3][2] = 8;
  const p = analyze(data);
  assert.deepEqual(p.issues,[]);
  assert.equal(p.timing.matched.find(x => x.frame === 150).wait,1);
  const text = report([p],{summaryOnly:true});
  assert.match(text,/Measured video 37.300 Mbps/);
  assert.match(text,/GPU waits ≥25 ms 40\/240, same-frame assembly 1.000/);
  assert.match(text,/assembly ≥25 ms on GPU samples 1\/240, same-frame GPU wait 1.000/);
  r.network_frames.push(r.network_frames[0]);
  assert.equal(analyze(data).timing.matched.length,239);
  r.network_available = false;
  assert.equal(analyze(data).timing.matched.length,0);
});
