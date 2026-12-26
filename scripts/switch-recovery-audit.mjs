// node scripts/switch-recovery-audit.mjs recovery_1798309584491.json
// Audit the no-intervention capture. Fail closed on a different design or a
// real intervention, which needs per-event windows rather than a null audit.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';

const a=JSON.parse(readFileSync(process.argv[2],'utf8'));
assert.equal(a.version,'2.0.0-alpha.20.test.4');
assert.deepEqual(a.runs.map(r=>r.drain.arm),['stock','extreme','ready','bounded']);
const map=rows=>new Map(rows.map(x=>[x[0],x]));
const T=1e6/60;
const anchor=a.runs[0].drain.gpu.find(g=>g[2]===1 && g[14]);
const rtp0=map(a.runs[0].network_frames).get(anchor[1])[1];
const h0=map(a.runs[0].presented).get(anchor[1])[1];
const mean=x=>x.reduce((a,b)=>a+b,0)/x.length;
const ms=x=>Math.round(x)/1000;
function dist(xs) {
  if(!xs.length) return null;
  const z=xs.slice().sort((a,b)=>a-b);
  const q=p=>{const t=p*(z.length-1),j=Math.floor(t);return z[j]+(z[j+1]-z[j]||0)*(t-j)};
  return {min:ms(z[0]),mean:ms(mean(z)),median:ms(q(.5)),p99:ms(q(.99)),max:ms(z.at(-1))};
}
function capture(r) {
  const {presented:ps,decoded,network_frames:net,drain:trial}=r;
  const {arm,recovery:gate,gpu}=trial;
  const p=map(ps),d=map(decoded),n=map(net),g=new Map(gpu.map(z=>[z[1],z]));
  assert.equal(trial.version,4);
  assert.equal(trial.event,null);
  assert.equal(trial.refill,null);
  assert.equal(trial.restore,null);
  assert.equal(trial.status,'observe');
  assert.equal(gate.budget_us,arm==='bounded'?4000:arm==='ready'?0:null);
  assert.equal(gate.min_decode_us,250);
  assert.equal(gate.attempt,null);
  assert.equal(gate.invalid,false);
  assert(!trial.gpu_dropped && !r.network_dropped_rows);
  assert(gpu.every(z=>z[2]===1 && z[19]===0));
  assert.equal(g.size,gpu.length);
  // Recording starts and stops independently on the two threads. Bounded
  // begins with one carry-in and ends with one decode beyond the last return.
  assert(ps.every((z,i)=>!z[8] && (!i||z[0]===ps[i-1][0]+1)));
  assert.deepEqual(ps.filter(z=>!d.has(z[0]) || !n.has(z[0])).map(z=>z[0]),
    arm==='bounded' ? [ps[0][0]] : []);
  assert.deepEqual(decoded.filter(z=>!p.has(z[0])).map(z=>z[0]),
    arm==='bounded' ? [ps.at(-1)[0]+1] : []);
  assert(decoded.every(z=>z[5]===0 && z[3]<=z[6] && z[6]<=z[4]));
  assert(ps.filter(z=>d.has(z[0])).every(z=>z[2]===d.get(z[0])[4]));
  assert.equal(ps.length,decoded.length);
  const samples=gpu.filter(z=>z[14]>0);
  const calibrations=gpu.filter(z=>z[17]>0);
  const bounds=(z,c)=>{
    const f=p.get(z[1]);
    const delta=t=>(z[14]-c[17])/614.4+(t-z[8])/19.2;
    const wait=delta((c[16]+c[18])/2);
    // Selection <= native submit <= native return <= fresh CPU return.
    const lo=f[3]+delta(c[16])-1,hi=f[4]-(z[11]-z[8])/19.2+delta(c[18])+1;
    assert(lo<=hi && z[15]>z[14] && c[18]-c[16]<=7680);
    const next=d.get(z[1]+1)?.[4];
    const grid=(z[14]-anchor[14])/614.4-(z[1]-anchor[1])*T;
    return {id:z[1],lo,hi,wait,next,grid,work:(z[15]-z[14])/614.4};
  };
  // Offline GPU statistics use the nearest calibration. No CPU/GPU epoch
  // assumption enters the frame-ID or RTP comparisons.
  const points=samples.map(z=>bounds(z,calibrations.reduce((c,q)=>
    Math.abs(c[16]-z[8])<=Math.abs(q[16]-z[8])?c:q)));
  const matched=ps.filter(x=>n.has(x[0]));
  const delta=(x,k)=>x[k]-p.get(x[0]-1)[k];
  const gap=x=>delta(x,4);
  const summary=rows=>({frames:rows.length,age:dist(rows.map(x=>x[4]-x[1])),
    interval:dist(rows.filter(x=>p.has(x[0]-1)).map(gap))});
  const spikes=matched.filter(x=>{
    const u=n.get(x[0]),v=n.get(x[0]-1);
    return v && (u[5]-v[5]>25000 || u[1]-v[1]>2250);
  });
  const steady=ps.slice(1).filter(x=>spikes.every(y=>Math.abs(y[4]-x[4])>500000));
  const hitches=ps.slice(1).filter(x=>gap(x)>25000).map(x=>{
    const id=x[0],u=n.get(id),v=n.get(id-1);
    return {id,atSeconds:(x[4]-ps[0][4])/1e6,rtp:ms((u[1]-v[1])/.09),
      firstPacket:ms(u[3]-v[3]),spanBefore:ms(v[5]-v[3]),spanNow:ms(u[5]-u[3]),
      assembly:ms(u[5]-v[5]),handoff:ms(delta(x,1)),decodeCost:ms(x[2]-x[1]),
      decodeToSelection:ms(x[3]-x[2]),gap:ms(gap(x)),
      following:[1,2,3].map(k=>ms(gap(p.get(id+k)))),
      nearbyGPU:points.filter(b=>Math.abs(id-b.id)<=6).map(b=>[b.id,ms(b.grid)])};
  });
  assert.equal(hitches.length,r.fresh.gaps_over_25ms);

  // Replay detector as in the Windows fixture. Only retirements already
  // observed by the preceding native return are allowed. Keep the latest
  // calibration available at that time. No future field affects the gate.
  const queue=gpu.slice().sort((a,b)=>a[13]-b[13]);
  let cursor=0,streak=0,last=-1,cal;
  const counts={setupEligible:0,window:0,high:0,armed:0,stablePair:0};
  const armed=[],stable=[],all=[],inFlight=[];
  for(let i=1;i<ps.length;i++) {
    const x=ps[i],id=x[0],prev=ps[i-1],cut=g.get(prev[0])?.[11];
    while(cursor<queue.length && queue[cursor][13]<=cut) {
      const z=queue[cursor++];
      if(z[17]) cal=z[16]>0 && z[18]>=z[16] && z[18]-z[16]<=7680 ? z : undefined;
      if(!z[14]) continue;
      const old=streak;
      streak=0;
      if(!cal || Math.abs(cal[16]-z[8])>38400000 || !ps.slice(i-12<0?0:i-12,i).some(y=>y[0]===z[1])) continue;
      const f=p.get(z[1]);
      if(f[1]<=0 || f[1]>f[2] || f[2]>f[3] || f[3]>f[4] ||
          z[8]<=0 || z[14]>=z[15] || z[13]<z[8]) continue;
      const dt=t=>Math.trunc(((z[14]-cal[17])+32*(t-z[8]))*10/6144);
      const lower=dt(cal[16])-1,upper=dt(cal[18])+1;
      if(upper<0 || lower>Math.trunc((z[13]-z[8])*10/192)) continue;
      const prior=z[1]>last && z[1]-last<=10 ? old : 0;
      if(f[3]-f[1]+lower>=20000) streak=Math.min(127,Math.max(prior,0)+1);
      else if(f[4]-f[1]+upper<19000) streak=Math.max(-128,Math.min(prior,0)-1);
      last=z[1];
    }
    const next=d.get(id+1);
    if(!next) continue;
    // Only the counts below the detector use successor timestamps. These
    // are retrospective tests of feasibility, not inputs to the policy.
    const candidate={id,start:next[6]-x[3],done:next[4]-x[3],
      fromPrevious:next[4]-prev[4],current:x[1]-prev[1],following:next[3]-x[1]};
    all.push(candidate);
    if(candidate.start<=0 && candidate.done>0) inFlight.push({...candidate,streak});
    const age=prev[4]-ps[0][4];
    if(streak<=-3 && prev[0]>=last && prev[0]-last<=10 &&
        age>=gate.setup_us && age<=gate.setup_us+1e6) counts.setupEligible++;
    if(age<5e6 || age>30e6) continue;
    counts.window++;
    if(streak<3 || prev[0]-last<0 || prev[0]-last>10) continue;
    counts.high++;
    if(i<15 || ps.slice(i-14,i).some(y=>gap(y)<8000 || gap(y)>25000 ||
        Math.abs(delta(y,1)-16667)>5000)) continue;
    counts.armed++;
    armed.push(candidate);
    if(Math.abs(candidate.current-16667)>5000 || Math.abs(candidate.following-16667)>5000)continue;
    counts.stablePair++;
    stable.push(candidate);
  }
  assert.equal(gate.first_armed_after,(armed[0]?.id-1)||null);
  function opportunity(rows) {
    return {n:rows.length,first:rows[0]?.id,
      shortestGapId:rows.reduce((a,b)=>a.fromPrevious<b.fromPrevious?a:b).id,
      workerAfterS:dist(rows.map(x=>x.start)),
      decodedAfterS:dist(rows.map(x=>x.done)),ready:rows.filter(x=>x.done<=0).length,
      within4:rows.filter(x=>x.done<=4000).length,
      priorReturnToNextDecode:dist(rows.map(x=>x.fromPrevious)),
      within25:rows.filter(x=>x.fromPrevious<=25000).length};
  }
  const source=x=>(n.get(x[0])[1]-rtp0)/.09;
  const segment=rows=>({
    HminusR:dist(rows.map(x=>x[1]-h0-source(x))).mean,
    PminusR:dist(rows.map(x=>x[4]-h0-source(x))).mean,
    age:summary(rows).age.mean,
  });
  const earlier=points.filter(b=>b.next<=b.lo).length;
  const later=points.filter(b=>b.next>b.hi).length;
  const at11668=points.find(b=>b.id===11668);
  return {arm,whole:summary(ps),control:summary(steady),excludedEvents:spikes.length,
    repaired:net.reduce((k,x)=>k+x[7],0),networkDrop:r.report.summary.network_drop_percent,
    phase:{matched:matched.length,first600:segment(matched.slice(0,600)),
      last600:segment(matched.slice(-600)),HminusR:dist(matched.map(x=>x[1]-h0-source(x))),
      PminusR:dist(matched.map(x=>x[4]-h0-source(x))),
      GminusR:dist(samples.filter(z=>n.has(z[1])).map(z=>(z[14]-anchor[14])/614.4-source(p.get(z[1]))))},
    gpu:{rows:gpu.length,n:points.length,calibrations:calibrations.length,
      frameRelative:dist(points.map(b=>b.grid)),work:dist(points.map(b=>b.work)),
      submitWait:dist(points.map(b=>b.wait)),nextDecodeBefore:earlier,nextDecodeAfter:later,
      ambiguousOrAbsent:points.length-earlier-later,
      at11668:at11668&&[ms(at11668.next-at11668.hi),ms(at11668.next-at11668.lo)]},
    counts,all:opportunity(all),armed:opportunity(armed),stable:opportunity(stable),inFlight,hitches};
}
console.log(JSON.stringify(a.runs.map(capture),null,2));
