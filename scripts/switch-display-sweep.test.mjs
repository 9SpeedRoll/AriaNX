import assert from 'node:assert/strict';
import test from 'node:test';
import { analyze, report } from './switch-display-sweep.mjs';

function capture(arm, pass = 1) {
  const search = { id: 123, attempt: pass, sweep: { arm, events: [] }, startup_gpu: [] };
  const run = {
    presented: [], graphics: [], preset: 'Low Latency',
    presentation_modes: [{ display: { triple_buffer: true, buffer_count: 3, swap_interval: 0 } }],
    drain: { probe: { search, phase: 'Finished' }, gpu: [] },
  };
  const startup = ['paced_start', 'startup_redraw'].includes(arm);
  const target = startup ? 3 : 100;
  const draws = { triple: 3, double: 2, double_reserve: 2, redraw: 1, startup_redraw: 1 }[arm] ?? 0;
  const action = { drain_redraw: 'drain' }[arm] ?? arm;
  const event = { frame: target, action, completed: true, draws, image: null, wait_us: null };
  search.sweep.events.push(event);
  if (arm === 'paced_start') {
    search.sweep.events = Array.from({ length: 7 }, (_, i) => ({ ...event, frame: i + 2, wait_us: 1200 }));
  }
  if (arm === 'drain_redraw') search.sweep.events.push(
    { ...event, action: 'second_drain', frame: 140 },
    { ...event, action: 'redraw', frame: 180, draws: 1 },
  );
  const sequence = (gpu, from, to) => {
    let nextImage = 0;
    const draw = (frame, kind, tick) => {
      const prev = gpu.at(-1);
      const reserve = arm === 'reserve' && prev?.[1] === target ||
        arm === 'double_reserve' && prev?.[2] === 8 && kind === 8;
      const start = reserve ? prev[11] + 120 : tick - 4000;
      const image = reserve ? 2 : nextImage;
      if (reserve) event.image = image;
      nextImage = (image + 1) % (frame < target ? 2 : 3);
      const lag = frame < target ? 32 : 1;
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
  sequence(run.drain.gpu, 60, 300);
  return { runs: [run] };
}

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
