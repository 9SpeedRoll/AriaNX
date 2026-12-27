// From the repo root in a Windows Rust shell, with the nine local captures under dist.
// rustc --edition=2021 -O -C target-feature=+crt-static scripts/switch-display-recovery.rs -o dist/recovery-replay.exe
// node scripts/switch-display-recovery.mjs dist/recovery-replay.exe > dist/recovery-results.json
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {execFileSync} from 'node:child_process';
import {createHash} from 'node:crypto';

const exe = process.argv[2];
assert(exe, 'Pass the compiled recovery-replay executable');
const captures = [
  ['USB3', 'drain-1798305458513'], ['USB4', 'recovery-1798309584491'],
  ['USB6', 'recovery-1798313306750'], ['WiFi8-three', 'pacing-1798345647270'],
  ['WiFi8-two', 'pacing-1798345036968'], ['normal', 'pacing-1797995081289'],
  ['stress', 'pacing-1797993505187'], ['USB5', 'pacing-1798292755859'],
  ['mobile', 'pacing-1798268699552']
];
const report = {
  units:'ms. CPU age starts at assembly, ends at present return. Summary arrays are median, mean, p99, max. Hitches strictly over 25 ms. Sum includes whole affected intervals.',
  assumptions:'No observed display queue hints. The historical scenarios feed artificial replies to the shared controller, hold all other timings fixed and remove omissions. Only synthetic scenarios model display refreshes. Development drain/recovery arms are evaluated as counterfactual inputs.',
  controllerSha256:createHash('sha256').update(readFileSync(new URL('../rust/crates/client/src/display_recovery.rs',import.meta.url))).digest('hex'),
  manifest:[], historical:[], synthetic:[], phases:[], sensitivity:[]
};
const ms = x => +(x/1000).toFixed(4);
function stats(a) {
  const b = a.slice().sort((x,y)=>x-y);
  const q = p => b[Math.ceil(p*b.length)-1];
  return [q(.5), b.reduce((s,v)=>s+v,0)/b.length, q(.99), b.at(-1)].map(ms);
}
function timing(frames) {
  const gaps=frames.slice(1).map((f,i)=>f.p-frames[i].p);
  assert(gaps.every(v=>v>=0));
  const long=gaps.filter(v=>v>25000);
  let run=0, maxRun=0, burst=0, maxBurst=0;
  for(const g of gaps) {
    run=g>25000?run+1:0; burst=g>25000?burst+g:0;
    maxRun=Math.max(run,maxRun); maxBurst=Math.max(burst,maxBurst);
  }
  return {n:frames.length, age:stats(frames.map(f=>f.p-f.a)), interval:stats(gaps),
    hitches:long.length, hitchSum:ms(long.reduce((s,v)=>s+v,0)), worstHitch:ms(Math.max(0,...long)),
    maxConsecutive:maxRun, longestBurst:ms(maxBurst),
    skips:frames.at(-1).id-frames[0].id+1-frames.length};
}
function paired(frames, drops) {
  const out=frames.filter((_,i)=>!drops.includes(i));
  const events=drops.map(i=>{
    const before=frames[i-1], omitted=frames[i], next=frames[i+1];
    return {index:i,frame:omitted.id,t:ms(omitted.s-frames[0].s),
      gaps:frames.slice(i+1,i+5).map((f,j)=>ms(f.p-(j?frames[i+j]:before).p)),
      newHitch:next && next.p-before.p>25000 && omitted.p-before.p<=25000 && next.p-omitted.p<=25000};
  });
  return {after:timing(out),events};
}
let batch=[];
function plan(output,label,frames,reply,details={}) {
  const result=output[label]={};
  const encoded=frames.map((f,i)=>[f.id,f.rtp,f.d,f.s,f.p,f.q,reply(f,i)].join(' '));
  batch.push({result,frames,wire:[frames.length,...encoded].join('\n'),...details});
}
function flush() {
  const input=batch.map(b=>b.wire).join('\n');
  const rows=execFileSync(exe,[],{input,encoding:'utf8',windowsHide:true}).trim().split(/\r?\n/);
  assert.equal(rows.length,batch.length);
  for(const [i,{result,frames,onset,phase}] of batch.entries()) {
    const [observations,high,episodes,skips,...drops]=rows[i].split(' ').map(Number);
    assert.equal(skips,drops.length);
    Object.assign(result,{observations,high,episodes,skips});
    if(skips) Object.assign(result,paired(frames,drops));
    if(skips && onset!=null) result.delay=ms(frames[drops[0]].s-frames[onset].p);
    if(phase!=null) {
      const corrected=queue(frames,phase,drops);
      const base=queue(frames,phase,[]);
      // On a single ideal FIFO episode the omission clears the hint.
      assert.equal(corrected.bits.filter(Boolean).length,high);
      Object.assign(result,{fifoBefore:timing(base.views),fifoAfter:timing(corrected.views),
        newestBefore:timing(base.newest),newestAfter:timing(corrected.newest),
        behindBefore:base.bits.filter(Boolean).length,firstHigh:base.bits.findIndex(Boolean)});
    }
  }
  batch=[];
}

// One local late selection, preserving actual CPU service costs. If the owner was
// still busy, the following selection must wait. Never reorder recorded frames.
function inject(frames,onset,us,mode='single') {
  let owner=0;
  return frames.map((f,i)=>{
    const shift=(i===onset || (mode==='sustained' && i>onset)) ? us : 0;
    const s=Math.max(f.s+shift,owner),p=s+(f.p-f.s);
    owner=p;
    return {...f,s,p,d:f.d+(mode==='decoder'?shift:0)};
  });
}
for(const [source,id] of captures) {
  const buf=readFileSync('dist/'+id+'/'+id.replace('-','_')+'.json');
  const d=JSON.parse(buf);
  report.manifest.push({source,id,version:d.version,sha256:createHash('sha256').update(buf).digest('hex')});
  assert.deepEqual(d.presented_columns.slice(0,6),['frame','assembled_us','decoded_us','selected_us','presented_us','acquire_us']);
  assert.deepEqual(d.network_columns.slice(0,2),['frame','rtp_timestamp']);
  for(const [index,r] of d.runs.entries()) {
    const {profile,runtime}=r.report;
    assert.equal(profile.fps,60);
    assert.equal(runtime.operation_mode,'handheld');
    const rtp=new Map(r.network_frames.map(f=>[f[0],f[1]]));
    const frames=r.presented.map(([id,a,d,s,p,q,,,menu])=>{
      assert(!menu && d<=s && s<=p);
      return {id,a,d,s,p,q,rtp:rtp.get(id)??-1};
    });
    const diagnostics=!!r.drain, onset=180;
    const row={source,index,preset:r.preset,arm:r.drain?.arm??null,diagnostics,
      triple:d.triple_buffer??null,bitrate:profile.bitrate_kbps,
      missingRtp:frames.filter(f=>f.rtp<0).length,base:timing(frames),runs:{}};
    report.historical.push(row);
    const runs=row.runs;
    plan(runs,'neutral',frames,()=>0);
    plan(runs,'always',frames,()=>1);
    plan(runs,'step',frames,(_,i)=>+(i>=onset));
    plan(runs,'isolated',frames,(_,i)=>+(i%150===30));
    const gap=frames.findIndex((f,i)=>i>=onset && f.p-frames[i-1].p>25000);
    plan(runs,'naturalLatched',frames,(_,i)=>+(gap>=0 && i>=gap));
    plan(runs,'naturalRebound',frames,(_,i)=>+(gap>=0 && i>gap));
    if(diagnostics) plan(runs,'gatedOff',frames,()=>-1);
    const injected=inject(frames,onset,12000);
    row.induced=timing(injected);
    plan(runs,'pulse',injected,(_,i)=>+(i===onset));
    plan(runs,'stuckAfterPulse',injected,(_,i)=>+(i>=onset),{onset});
    // Probe whether the controller is able to arm at five preselected times.
    for(const at of [180,480,780,1080,1380]) {
      if(frames.length<at+125) continue;
      const spike=inject(frames,at,12000);
      plan(runs,'rebound'+at,spike,(_,i)=>i>at?2:0,{onset:at});
    }
  }
  flush();
}

// Ideal 60 Hz source and panel, with no missed IDs. Only the late selection
// and its explicit downstream model change. The host RTP starts near wrap.
const steady=Array.from({length:1800},(_,i)=>{
  const a=1e6+Math.round(i*1e6/60);
  return {id:i+1,rtp:(0xffff0000+i*1500)>>>0,a,d:a+3300,s:a+3750,p:a+4000,q:140};
});
const onset=180, late=inject(steady,onset,12000);
const sticky=(_,i)=>+(i>=onset);
const positive=(_,i)=>i>=onset?2:0;
function synthetic(label,frames,signal) {
  const row={label,base:timing(frames)};
  report.synthetic.push(row);
  plan(row,'run',frames,signal,{onset});
}
synthetic('clean',steady,()=>0);
synthetic('highFromStartup',steady,()=>1);
synthetic('stepWithoutDelay',steady,sticky);
synthetic('singleHigh',late,(_,i)=>+(i===onset));
synthetic('lateDecode',inject(steady,onset,12000,'decoder'),sticky);
synthetic('oneLocalStallPlusStuckBit',late,sticky);
synthetic('shortBurst',late,(_,i)=>+(i>=onset && i<onset+100));
synthetic('persistentLag',inject(steady,onset,16667,'sustained'),positive);
synthetic('waitAndAcquire',inject(steady,onset,8000,'sustained').map((f,i)=>i<onset?f:{...f,q:8000}),positive);
synthetic('waitOnly',inject(steady,onset,8000,'sustained'),positive);
const ramp=steady.map((f,i)=>{
  const lag=Math.min(8000,Math.max(0,(i-onset+1)*2000));
  return {...f,s:f.s+lag,p:f.p+lag,q:f.q+lag};
});
synthetic('waitAndAcquireRamp',ramp,positive);
synthetic('waitOnlyRamp',ramp.map(f=>({...f,q:140})),positive);
synthetic('unmatchedRtp',late.map((f,i)=>({...f,rtp:i*750})),sticky);
synthetic('missingRtp',late.map((f,i)=>i===230?{...f,rtp:-1}:f),sticky);
synthetic('menuInterrupt',late,(_,i)=>i===220?-1:sticky(_,i));
synthetic('wrongWallCadence',late.map((f,i)=>({...f,a:f.a+i*400,d:f.d+i*400,s:f.s+i*400,p:f.p+i*400})),sticky);
const repeats=Array.from({length:4800},(_,i)=>{
  const f=steady[i%1800],offset=Math.floor(i/1800)*30e6;
  return {...f,a:f.a+offset,d:f.d+offset,s:f.s+offset,p:f.p+offset,id:i+1,rtp:i*1500};
});
synthetic('repeatUnderCooldown', [180,780,2580].reduce((f,i)=>inject(f,i,12000),repeats),
  (_,i)=>+[180,780,2580].some(at=>i>at && i<=at+140));
flush();

// Unbounded FIFO and newest-ready are alternative synthetic models. Queue
// availability is taken at CPU return, no GPU or scanout cost inferred.
// The same FIFO sensor is deliberately fed to the newest-ready null model
// to expose false positives if pending hints are uninformative about age.
function queue(frames,phase,drops) {
  let tail=-1;
  const bits=[],views=[],newest=new Map();
  for(const [i,f] of frames.entries()) {
    if(drops.includes(i)) continue;
    const due=Math.ceil((f.p*60-phase)/1e6);
    const tick=Math.max(due,tail+1);
    const at=t=>Math.round((t*1e6+phase)/60);
    bits.push(tail>=due);
    views.push({...f,p:at(tick)});
    newest.set(due,{...f,p:at(due)});
    tail=tick;
  }
  return {bits,views,newest:[...newest.values()]};
}
for(let i=0;i<100;i++){
  const phase=i*10000+5000;
  const {bits}=queue(late,phase,[]);
  const row={phaseMs:ms(phase/60)};
  report.phases.push(row);
  plan(row,'run',late,(_,i)=>bits[i]?2:0,{onset,phase});
  if(i%20===19) flush();
}
// A delayed return can miss a refresh without ever producing a >25 ms
// interval. The clean-to-late transition is varied independently of phase.
for(const pulseUs of [2000,4000,6000,8000,8400,9000,10000,12000,15000]) {
  const frames=inject(steady.slice(0,600),onset,pulseUs);
  const rows=[];
  for(let i=0;i<100;i++) {
    const phase=i*10000+5000;
    const {bits}=queue(frames,phase,[]);
    const row={}; rows.push(row);
    plan(row,'run',frames,(_,i)=>bits[i]?2:0,{onset,phase});
  }
  flush();
  const caught=rows.filter(x=>x.run.skips);
  report.sensitivity.push({pulseMs:ms(pulseUs),phases:rows.length,queued:rows.filter(x=>x.run.behindBefore).length,
    caught:caught.length,falsePositive:caught.filter(x=>!x.run.behindBefore).length});
}
console.log(JSON.stringify(report,null,2));
