// Offline analysis of Switch Compare 4. The presentation timestamps share
// the playback owner's epoch. No transport or physical display clock needed.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

const period = 1e6 / 60;
const mod = t => (t % period + period) % period;
const wrap = t => mod(t + period / 2) - period / 2;
const count = (a, f) => a.filter(f).length;
const submit = p => p.presented_us - p.present_us;
const gap = ({a,b}) => b.presented_us - a.presented_us;
const age = ({b}) => b.presented_us - b.assembled_us;
const early = ({a,b}) => b.selected_us - a.presented_us;
const after = p => Math.max(0, p.b.fence_us - early(p) - 1);

function quantile(values, fraction) {
  assert(values.length);
  const a = [...values].sort((x,y) => x-y);
  const r = fraction * (a.length - 1), i = Math.floor(r);
  return a[i] + (r-i) * (a[Math.ceil(r)] - a[i]);
}

// Unwrap near the circular mean before taking the median. A cluster
// straddling the start of the period must not split in two.
export function phaseOf(times) {
  const sum = f => times.reduce((s,t) => s + f(mod(t)*2*Math.PI/period), 0);
  const center = Math.atan2(sum(Math.sin),sum(Math.cos))*period/(2*Math.PI);
  return mod(center + quantile(times.map(t => wrap(t-center)), 0.5));
}

function stats(rows, fn) {
  if (!rows.length) return '-';
  const xs = rows.map(fn);
  assert(xs.every(Number.isFinite));
  return [xs.reduce((s,x)=>s+x)/xs.length, quantile(xs,0.99)]
    .map(us => (us/1000).toFixed(3)).join('/');
}

function unpack(columns, rows, required) {
  for (const key of required.split(' ')) assert(columns.includes(key), key);
  return rows.map(row => {
    assert.equal(row.length, columns.length);
    return Object.fromEntries(columns.map((key,i) => [key,row[i]]));
  });
}

function pairs(data, run) {
  const shown = unpack(data.presented_columns, run.presented,
    'frame assembled_us selected_us presented_us acquire_us fence_us present_us menu_open');
  const decoded = unpack(data.decoded_columns, run.decoded, 'frame submitted_us decoded_us');
  const index = new Map(decoded.map((d,i) => [d.frame,i]));
  assert.equal(index.size, decoded.length, 'Repeated decoder frame ID');
  assert(decoded.every((d,i)=>!i || d.decoded_us>=decoded[i-1].decoded_us));
  const packets = data.network_columns && run.network_frames ?
    new Map(unpack(data.network_columns,run.network_frames,'frame rtp_timestamp assembled_us')
      .map(p=>[p.frame,p])) : null;
  const step = (n,m) => (m.rtp_timestamp - n.rtp_timestamp) >>> 0;
  const out = [];
  for (let i=1; i<shown.length; i++) {
    const a=shown[i-1], b=shown[i];
    if (a.menu_open || b.menu_open) continue;
    const pair = {a,b, index:i, train:run.preset==='Extreme' && i<shown.length/2};
    assert(early(pair)>=0 && b.presented_us>=b.selected_us);
    assert(b.fence_us+b.acquire_us+b.present_us<=gap(pair)+1);
    const n=packets?.get(a.frame), m=packets?.get(b.frame);
    const id=index.get(b.frame);
    pair.steady = !!(n && m && b.frame===a.frame+1 && id===index.get(a.frame)+1 &&
      step(n,m)>=1440 && step(n,m)<=1566 && m.assembled_us-n.assembled_us<=25000 &&
      gap(pair)<=25000);
    if (pair.steady) {
      pair.lead = a.selected_us-decoded[id].decoded_us;
      pair.next = decoded[id+1]?.decoded_us;
      const following = shown[i+1];
      if (following && !following.menu_open) {
        pair.followingGap = following.presented_us-b.presented_us;
      }
      pair.spacing = b.assembled_us-a.assembled_us;
      // Necessary conditions for the newer 5 ms branch only. Owner polls,
      // queue depth and the other selection rules aren't captured here.
      pair.fourSteps = id>=4 && [0,1,2,3].every(k => {
        const u=decoded[id-k-1], v=decoded[id-k];
        const x=packets.get(u.frame), y=packets.get(v.frame);
        return x && y && step(x,y)>=1455 && step(x,y)<=1545 &&
          v.submitted_us>=u.submitted_us && v.submitted_us-u.submitted_us<100000;
      });
    }
    // These conditions are known by the time b is selected. They do
    // not use b's final fence measurement or any future decode.
    pair.prompt = a.fence_us>5000 && a.presented_us-a.selected_us>=a.fence_us &&
      early(pair)<=1000;
    if (pair.prompt) {
      assert(index.has(b.frame));
      const limit = Math.min(a.presented_us+8000, a.presented_us+b.fence_us-1);
      for (let j=index.get(b.frame)+1; j<decoded.length; j++) {
        const d=decoded[j];
        if (d.decoded_us>limit) break;
        if (d.decoded_us<=b.selected_us) continue;
        pair.newer = true;
        const next = shown[i+1];
        pair.skipped = !!next && !next.menu_open && index.get(next.frame)>j;
        break;
      }
    }
    out.push(pair);
  }
  return out;
}

// Fixed return opportunities, not a GPU timing simulator. Missing a fresh
// picture leaves the previous one visible and extends the next fresh gap.
// The old captures have no filter flags. The caller chooses the assumption.
export function replayExtreme(data, mode = 'direct', guard = 250) {
  assert(['direct', 'partial', 'full'].includes(mode));
  assert(Number.isFinite(guard) && guard >= 0);
  const run = data.runs.find(r => r.preset === 'Extreme');
  assert.equal(run.report.profile.fps, 60);
  const rows = pairs(data, run);
  assert(rows.length && rows.length === run.presented.length - 1, 'requires uninterrupted gameplay');
  const decoded = unpack(data.decoded_columns, run.decoded, 'frame submitted_us decoded_us');
  const index = new Map(decoded.map((d,i) => [d.frame,i]));
  assert(decoded.every((d,i) => d.submitted_us <= d.decoded_us &&
    (!i || d.submitted_us >= decoded[i-1].submitted_us)));
  const recorded = p => {
    const i = index.get(p.frame);
    assert.equal(decoded[i]?.submitted_us, p.assembled_us);
    assert(decoded[i].decoded_us <= p.selected_us);
    return i;
  };
  let held = recorded(rows[0].a), prior = rows[0].a.presented_us;
  let base = held;
  const samples = rows.map(p => {
    const {b} = p;
    const original = recorded(b);
    assert(original > base);
    base = original;
    // Partial subtracts even idle time before selection. Full assumes the
    // entire fence ran late, capped by the time before the Present call.
    const budget = Math.max(0, submit(b) - b.selected_us);
    const wait = mode === 'full' ? b.fence_us : mode === 'partial' ? after(p) : 0;
    const cutoff = b.selected_us + Math.min(wait, budget) - guard;
    let pick = original;
    for (let j = original+1; j < decoded.length && decoded[j].decoded_us <= cutoff; j++) {
      if (decoded[j].decoded_us > b.selected_us) pick = j;
    }
    const fresh = pick > held;
    const interval = b.presented_us - prior;
    if (fresh) {
      held = pick;
      prior = b.presented_us;
    }
    return {
      fresh, changed:fresh && pick !== original, interval, steady:p.steady,
      stall:gap(p) > 25000, age:b.presented_us-decoded[held].submitted_us,
    };
  });
  function summarize(group) {
    const fresh = group.filter(s => s.fresh);
    return {
      slots:group.length, changed:count(group,s=>s.changed), repeats:group.length-fresh.length,
      age:stats(fresh,s=>s.age), includingRepeats:stats(group,s=>s.age),
      gap:stats(fresh,s=>s.interval), over25:count(fresh,s=>s.interval>25000),
    };
  }
  return {
    all:summarize(samples),
    steady:summarize(samples.filter(s=>s.steady)),
    stalls:summarize(samples.filter(s=>s.stall)),
  };
}

// Conditional on a long fence, the first possible 60 Hz tick is at
// least cutoff after the previous recorded return. Do not snap to the
// closest tick using the outcome. Short waits may follow another regime.
export function fit(rows, cutoff) {
  const long = rows.filter(p => p.b.fence_us>cutoff);
  const training = long.filter(p => p.train);
  const test = long.filter(p => !p.train);
  if (!training.length || !test.length) return null;
  const phase = phaseOf(training.map(p => submit(p.b)));
  const delta = quantile(training.map(p => submit(p.b)-submit(p.a)), 0.5);
  const predicted = p => phase + period*Math.ceil((p.a.presented_us+cutoff-phase)/period);
  const residual = p => submit(p.b)-predicted(p);
  const error = p => Math.abs(residual(p));
  const adjusted = p => Math.abs(residual(p)-p.b.buffer_lock_us);
  const fixed = p => Math.abs(submit(p.b)-submit(p.a)-delta);
  const starts = test.filter(p => p.a.fence_us<=cutoff);
  const misses = test.filter(p => error(p)>250);
  const other = p => submit(p.b)-p.b.selected_us-p.b.fence_us-
    p.b.buffer_lock_us-p.b.frame_lock_us;
  const spikes = test.filter(p => other(p)>1000);
  return {
    cutoff, phaseUs:Math.round(phase), train:training.length, heldOut:test.length,
    grid:stats(test,error), maxErrorUs:Math.ceil(Math.max(...test.map(error))),
    fixed:stats(test,fixed), bufferAdjusted:stats(test,adjusted),
    previousBuffer:stats(test,p=>Math.abs(residual(p)-p.a.buffer_lock_us)),
    frameInstead:stats(test,p=>Math.abs(residual(p)-p.b.frame_lock_us)),
    starts:starts.length, startFixed:stats(starts,fixed), startGrid:stats(starts,error),
    startAdjusted:stats(starts,adjusted), misses:misses.length,
    bufferOver250:count(test,p=>p.b.buffer_lock_us>250),
    matched:count(misses,p=>p.b.buffer_lock_us>250),
    adjustedMisses:count(test,p=>adjusted(p)>250),
    gapsOver25:count(test,p=>gap(p)>25000),
    otherOver1:spikes.length, otherCost:stats(spikes,other), otherAdjusted:stats(spikes,adjusted),
  };
}

// Compare isolated updates with clean neighbors. Keep the following
// interval, since a late draw can make the next one look unusually early.
function overlayTiming(data, run, rows) {
  if (!run.graphics) return;
  const col = data.graphics_columns.indexOf('overlay_upload_pixels');
  assert(col>=0 && run.graphics.length===run.presented.length);
  const uploaded = p => run.graphics[p.index][col]>0;
  const updates = rows.filter(uploaded);
  const spacing = updates.slice(1).map((p,i)=>p.b.selected_us-updates[i].b.selected_us);
  const middle = rows.filter((p,i)=>p.steady && rows[i-1]?.steady && rows[i+1]?.steady &&
    rows[i-1].b===p.a && rows[i+1].a===p.b && !uploaded(rows[i-1]) && !uploaded(rows[i+1]));
  const group = subset => ({
    frames:subset.length, gap:stats(subset,gap), next:stats(subset,p=>p.followingGap),
    draw:stats(subset,p=>p.b.presented_us-p.b.selected_us),
  });
  return {
    uploads:count(run.graphics,r=>r[col]>0), pixels:[...new Set(run.graphics.map(r=>r[col]).filter(x=>x>0))],
    medianPeriodMs:spacing.length ? quantile(spacing,0.5)/1000 : null,
    near250:count(spacing,d=>Math.abs(d-250000)<=25000), periods:spacing.length,
    upload:group(middle.filter(uploaded)), clean:group(middle.filter(p=>!uploaded(p))),
    hitches:rows.filter(p=>gap(p)>25000).map(p=>({
      frame:p.b.frame, gapUs:gap(p), handoffUs:p.b.assembled_us-p.a.assembled_us,
      queueUs:p.b.selected_us-p.b.decoded_us, fenceUs:p.b.fence_us, upload:uploaded(p),
    })),
  };
}

// HUD windows average quantized draw times. Use raw owner timestamps to
// distinguish a long draw from a missed fresh frame within the same preset.
function renderWindows(run, rows) {
  const draw = p => p.b.presented_us - p.b.selected_us;
  const group = subset => ({
    frames:subset.length, lateAtLeast10:count(subset,p=>after(p)>=10000),
    over25:count(subset,p=>gap(p)>25000), gap:stats(subset,gap),
    beforeSelection:stats(subset,early), draw:stats(subset,draw),
    lateFloor:stats(subset,after), age:stats(subset,age),
  });
  const reported = run.report?.stats;
  const range = d => d && [d.min,d.max];
  return {
    renderRange:range(reported?.render_ms), gpuRange:range(reported?.gpu_render_ms),
    stages:{
      queue:rows.every(p=>Number.isFinite(p.b.decoded_us))
        ? stats(rows,p=>p.b.selected_us-p.b.decoded_us) : undefined,
      draw:stats(rows,draw), fence:stats(rows,p=>p.b.fence_us),
      age:stats(rows,age), gap:stats(rows,gap),
    },
    atLeast14:group(rows.filter(p=>draw(p)>=14000)),
    atMost1:group(rows.filter(p=>draw(p)<=1000)),
    steadyAtLeast14:group(rows.filter(p=>p.steady && draw(p)>=14000)),
    steadyAtMost1:group(rows.filter(p=>p.steady && draw(p)<=1000)),
  };
}

export function analyze(data) {
  const modes = data.runs.map(run => ({mode:run.preset, run, rows:pairs(data,run)}));
  const all = modes.flatMap(m=>m.rows);
  const profiled = ['buffer_lock_us','frame_lock_us'].every(k=>data.presented_columns.includes(k));
  const results = {version:data.version, intervals:all.length,
    longFences:count(all,p=>p.b.fence_us>5000), prompt:count(all,p=>p.prompt)};
  if (profiled && all.length) {
    results.clock = [3000,5000,8000].map(c=>fit(all,c));
  }
  results.modes = modes.map(({mode,run,rows})=>{
    const hits = rows.filter(p=>p.prompt);
    const steady=rows.filter(p=>p.steady);
    const marked=steady.filter(p=>p.prompt);
    const tail=steady.filter(p=>age(p)>30000);
    const result = {mode, render:renderWindows(run,rows), overlay:overlayTiming(data,run,rows),
      steadyAge:stats(steady,age), steadyGap:stats(steady,gap),
      prompt:hits.length, afterOver5:count(hits,p=>after(p)>5000),
      afterOver10:count(hits,p=>after(p)>10000), gapsOver25:count(hits,p=>gap(p)>25000),
      age:stats(hits,age), gap:stats(hits,gap), after:stats(hits,after),
      newer:count(hits,p=>p.newer), skipped:count(hits,p=>p.skipped),
      steady:steady.length, steadyPrompt:marked.length, markedAge:stats(marked,age),
      markedGap:stats(marked,gap), otherAge:stats(steady.filter(p=>!p.prompt),age),
      over25:count(steady,p=>age(p)>25000), markedOver25:count(marked,p=>age(p)>25000),
      over30:tail.length, markedOver30:count(tail,p=>p.prompt)};
    if (mode==='Low Latency' && tail.length) {
      const spaced=tail.filter(p=>p.spacing>=4000);
      const followed=tail.filter(p=>p.followingGap!=null);
      result.tail = {
        previousReady:count(tail,p=>p.lead>0), lead:stats(tail,p=>p.lead),
        noSuccessorYet:count(tail,p=>p.next>p.b.selected_us),
        noSuccessorAtReturn:count(tail,p=>p.next>p.b.presented_us),
        shortSpacing:tail.length-spaced.length, failedRtp:count(spaced,p=>!p.fourSteps),
        eligible:count(spaced,p=>p.fourSteps && p.lead>=5000),
        following:followed.length, nextGap:stats(followed,p=>p.followingGap),
        nextOver25:count(followed,p=>p.followingGap>25000),
        // Isolated counterfactual: advance one picture, with the current
        // slot now repeating it and every other return time unchanged.
        advancedGap:stats(followed,p=>gap(p)+p.followingGap),
        advancedOver25:count(followed,p=>gap(p)+p.followingGap>25000),
      };
    }
    return result;
  });
  return results;
}

if (process.argv[1] && import.meta.url===pathToFileURL(process.argv[1]).href) {
  const replay = process.argv[2] === '--replay';
  for (const file of process.argv.slice(replay ? 3 : 2)) {
    const data = JSON.parse(readFileSync(file));
    if (replay) {
      for (const mode of ['direct','partial','full']) {
        console.log(file, mode, 'mean/p99 ms', JSON.stringify(replayExtreme(data,mode)));
      }
    } else {
      console.log(file, 'mean/p99 ms', JSON.stringify(analyze(data)));
    }
  }
}
