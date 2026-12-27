// Replay only. Input is an optimized dashboard_transfer_cost test log.
// node scripts/switch-hud-refresh.mjs dist/alpha21-checks/transfer.log
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const samples = readFileSync(process.argv[2], 'utf8');
const captures = [
  'pacing-1798345647270', // Test 8, 3 images
  'pacing-1798345036968', // Test 8, 2 images
  'pacing-1797995081289', // normal Wi-Fi
  'pacing-1797993505187', // intentionally overloaded Wi-Fi
  'pacing-1798292755859', // USB, sparse Smooth section
  'drain-1798305458513', 'recovery-1798309584491',
];
const costs = {};
const reports = {};
const summary = a => {
  const sorted = [...a].sort((a, b) => a-b);
  const q = p => sorted[Math.ceil(p*sorted.length)-1];
  return [q(0.5), a.reduce((s,v) => s+v, 0)/a.length, q(0.99), q(1)]
    .map(us => +(us/1000).toFixed(4));
};

for (const width of [1280, 1920]) {
  const draws = [...samples.matchAll(/dashboard_ns (\d+) (\d+) (\d+)/g)]
    .filter(m => Number(m[1]) === width);
  assert(draws.length >= 240, 'Incomplete transfer benchmark for ' + width);
  const paint = draws.map(m => Number(m[2])/1000);
  const copy = draws.map(m => Number(m[3])/1000);
  costs[width] = paint.map((v,i) => v + copy[i]);
  reports[width] = {paint: summary(paint), copy: summary(copy), total: summary(costs[width])};
}
for (const ms of [2,4,8,12,18]) costs[ms+'ms'] = [ms*1000];

// Hold decoded IDs, baseline release times, and selected->return service fixed.
// Charge prior work that crosses selection to the new frame. No free CPU on
// the presenting thread until the full cost is paid, even in the late arm.
function step(selected, returned, busy, work, late) {
  const start = Math.max(selected, busy);
  const end = start + (returned - selected);
  return [end + (late ? 0 : work), end + work];
}
assert.deepEqual(step(5000,5200,0,4000,false), [9200,9200]);
assert.deepEqual(step(5000,5200,0,4000,true), [5200,9200]);
assert.deepEqual(step(7200,7400,9200,0,true), [9400,9400]);
assert.deepEqual(step(22000,22200,9200,0,true), [22200,22200]);

function replay(frames, costs, late) {
  const ages=[], intervals=[], added=[];
  let draws=0, hitches=0, newHitches=0, removed=0, worstNew=0, nextDelayed=0, follow=0;
  const phases=25;
  for(let p=0;p<phases;p++) {
    let busy=0, last=0, previous=0, due=frames[0][3]+p*10000, index=p*37;
    for(const [,assembly,,select,actual] of frames) {
      const interval=actual-previous;
      const tick = select>=due;
      if(tick) {
        draws++;
        due+=250000*(Math.floor((select-due)/250000)+1);
      }
      const work = tick ? costs[index++%costs.length] : 0;
      // Stalled streams use immediate diagnostics. No retained redraw modeled.
      const [shown, ownerFree]=step(select,actual,busy,work,late && interval < 100000);
      if(busy>select) nextDelayed++;
      busy=ownerFree;
      ages.push(shown-assembly);
      if(tick) added.push(shown-actual);
      else follow=Math.max(follow,shown-actual);
      if(previous) {
        const gap=shown-last;
        intervals.push(gap);
        if(gap>25000) {
          hitches++;
          if(interval<=25000) { newHitches++; worstNew=Math.max(worstNew,gap); }
        } else if(interval>25000) removed++;
      }
      last=shown;
      previous=actual;
    }
  }
  return {phases,draws, age:summary(ages), interval:summary(intervals), tickPenalty:summary(added),
    nextDelayed, followMaxMs:follow/1000, hitches,newHitches,removed,worstNewMs:worstNew/1000};
}

const runs=[];
for (const id of captures) {
  const data=JSON.parse(readFileSync('dist/'+id+'/'+id.replace('-','_')+'.json'));
  assert.deepEqual(data.presented_columns.slice(0,5), ['frame','assembled_us','decoded_us','selected_us','presented_us']);
  for (const [index, run] of data.runs.entries()) {
    const frames=run.presented;
    assert(frames.every(f => f[3]<=f[4] && f[8]===0));
    const times=frames.map(f=>f[4]);
    const intervals=times.slice(1).map((v,i)=>v-times[i]);
    const base={age:summary(frames.map(f=>f[4]-f[1])), interval:summary(intervals),
      hitches:intervals.filter(v=>v>25000).length};
    const scenarios={};
    for(const [label,series] of Object.entries(costs)) {
      const early=replay(frames,series,false), late=replay(frames,series,true);
      assert.equal(early.nextDelayed,late.nextDelayed);
      assert.equal(early.draws,late.draws);
      scenarios[label]={early,late};
    }
    runs.push({id,index,preset:run.preset,n:times.length,base,scenarios});
  }
}
console.log(JSON.stringify({order:'median, mean, p99, max in ms. Scenario counts pooled over 25 offsets.',reports,runs},null,2));
