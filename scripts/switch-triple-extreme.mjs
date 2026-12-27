// Offline 60Hz replay of Extreme vs recorded Low on the same three-image stream.
// From repo root: node scripts/switch-triple-extreme.mjs [optional-phase-table.csv]
// No console, network, DLLs, npm packages or host settings required.
import {readFileSync, writeFileSync} from 'node:fs';
import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';

const T = 1e6/60; // microseconds
const index = rows => new Map(rows.map(z => [z[0],z]));
const mean = xs => xs.reduce((a,b)=>a+b,0)/xs.length;
const round = x => Math.round(x*1000)/1000;
const ms = x => round(x/1000);
const diff = xs => xs.slice(1).map((x,i)=>x-xs[i]);
const count = (xs,pred) => xs.reduce((n,x,i)=>n+Number(pred(x,i)),0);
function percentile(xs,p) {
  const z=xs.slice().sort((a,b)=>a-b), u=p*(z.length-1), j=Math.floor(u);
  return z[j]+(z[j+1]-z[j]||0)*(u-j);
}
const median = xs => percentile(xs,.5);
const stats = (xs,scale=ms) => ({
  mean:scale(mean(xs)), median:scale(median(xs)), p99:scale(percentile(xs,.99)),
  min:scale(Math.min(...xs)), max:scale(Math.max(...xs))
});
function load(kind,id) {
  const path='dist/'+kind+'-'+id+'/'+kind+'_'+id+'.json';
  const raw=readFileSync(path);
  return {...JSON.parse(raw),hash:createHash('sha256').update(raw).digest('hex')};
}

const usb=load('recovery','1798313306750');
const reference=load('drain','1798305458513');
assert(usb.triple_buffer && usb.runs.length===4);
const native=usb.runs.flatMap(r=>r.drain.gpu);
const owner=index(usb.runs.flatMap(r=>r.presented));
assert.equal(owner.size,8423);
const cal=native.filter(g=>g[17]);
const gpuMin=Math.max(...cal.map(g=>g[16]/19.2-g[17]/614.4));
const gpuMax=Math.min(...cal.map(g=>g[18]/19.2-g[17]/614.4));
const cpuMin=Math.max(...native.map(g=>g[11]/19.2-owner.get(g[1])[4]));
const cpuMax=Math.min(...native.map(g=>g[8]/19.2-owner.get(g[1])[3]));
assert(gpuMin<=gpuMax && cpuMin<=cpuMax);
const cpuOffset=(cpuMin+cpuMax)/2, gpuOffset=(gpuMin+gpuMax)/2;
const cpu=t=>t/19.2-cpuOffset;
const gpu=t=>t/614.4+gpuOffset-cpuOffset;
const samples=native.filter(z=>z[14]>0 && z[15]>z[14]);
const work=samples.map(z=>gpu(z[15])-gpu(z[14]));
const submitWait=samples.map(z=>gpu(z[14])-cpu(z[8]));
const service=samples.map(z=>gpu(z[15])-cpu(z[8]));
const expectedService=median(service);
assert(native.every(z=>z[2]===1 && !z[19]));
const setup=native.filter(g=>cpu(g[7])>owner.get(g[1])[2]);
const frameCount=owner.size;

// Use the free-running, already-prepared path to estimate publication/wakeup.
// Do not transfer any two-image display blocking to the triple-buffer replay.
const wake=reference.runs.filter(r=>r.preset==='Extreme').flatMap(r=>{
  const p=index(r.presented);
  return r.drain.gpu.filter(g=>g[2]===1 && g[5]>0 && p.get(g[1])[6]<50)
    .map(g=>p.get(g[1])[3]-p.get(g[1])[2]);
});
const typical=median(wake);
const runs=usb.runs.map(r=>{
  assert.equal(r.preset,'Low Latency');
  assert(!r.drain.recovery.attempt && !r.drain.steering?.requested_error_ns);
  assert(!r.drain.gpu_dropped && !r.network_dropped_rows);
  const ps=r.presented, n=index(r.network_frames), gMap=new Map(r.drain.gpu.map(g=>[g[1],g]));
  assert.equal(gMap.size,r.drain.gpu.length);
  const commonSubmit=median(r.drain.gpu.map((g,i)=>cpu(g[8])-ps[i][3]));
  const data=ps.map(([id,h,d,s,p,,,,menu],i)=>{
    assert(!menu && h<=d && d<=s && s<=p && (!i || id===ps[i-1][0]+1));
    assert(r.graphics[i][12]===1 && !r.graphics[i][13]);
    const z=gMap.get(id);
    if(!z) assert.equal(i,ps.length-1);
    const q=z?cpu(z[8]):s+commonSubmit;
    const duration=z?.[14]?gpu(z[15])-q:expectedService;
    const acq=z?cpu(z[7]):-Infinity;
    const rtp=n.get(id)?.[1];
    if(!rtp) assert(i===0 || i===ps.length-1);
    return {id,h,d,s,p,q,duration,acq,rtp,ready:q+duration};
  });
  assert(diff(data.map(z=>z.ready)).every(x=>x>0));
  return {arm:r.drain.arm,data};
});

function replay(run,opts={}) {
  let lastG=-Infinity;
  const data=run.data.map((z,i)=>{
    // Prior RCAS target must have retired. Four measured acquisition tails
    // (after decode) remain in the conservative path. Never reuse P as G.
    const wakeUs=opts.empirical?wake[(113*i+opts.offset)%wake.length]:(opts.delay??typical);
    const s=Math.max(z.d+wakeUs, opts.free?-Infinity:z.acq+20, lastG+50);
    const submit=s+z.q-z.s;
    const ready=submit+(opts.service??z.duration);
    const p=s+z.p-z.s;
    lastG=ready;
    return {...z,ext:s,extP:p,extReady:ready};
  });
  // Otherwise a latest-ready queue would have to collapse decoded IDs.
  assert(data.slice(1).every((x,i)=>x.d>data[i].ext));
  assert(diff(data.map(z=>z.extReady)).every(x=>x>0));
  return {...run,data};
}
function timing(rs,ex) {
  const at=z=>ex?z.extP:z.p, end=z=>ex?z.extReady:z.ready;
  const rows=rs.flatMap(r=>r.data);
  const gaps=rs.flatMap(r=>diff(r.data.map(at)));
  const gpuGaps=rs.flatMap(r=>diff(r.data.map(end)));
  return {frames:rows.length,seconds:round(gaps.reduce((s,t)=>s+t,0)/1e6),
    age:stats(rows.map(z=>at(z)-z.h)), selectionWait:stats(rows.map(z=>(ex?z.ext:z.s)-z.d)),
    gap:stats(gaps),over25:count(gaps,x=>x>25000),over20:count(gaps,x=>x>20000),
    gpuAge:stats(rows.map(z=>end(z)-z.h)), gpuGap:stats(gpuGaps),
    gpuOver25:count(gpuGaps,x=>x>25000)};
}
const origin=runs[0].data[0].h;
// All arms use one phase in the same client epoch. Separate warm-ups are
// not filled with guessed pictures. Exclude edge slots and incomplete IDs.
function phase(rs,phi,period,fifo=false) {
  let slots=0,newer=0,older=0,matched=0,advanced=0,cross=0,compared=0;
  let lowRepeats=0,extRepeats=0,lowSkipped=0,extSkipped=0,lowMax=0,extMax=0;
  let sourceGain=0,idGain=0,alone=0,unseen=0,overflow=0;
  const firstReady=t=>Math.ceil((t-origin-phi)/period);
  for(const {data:xs} of rs) {
    let l0=-Infinity,e0=-Infinity,li=0,ei=0,lh=0,eh=0;
    const n=xs.length, L=new Int32Array(n), E=new Int32Array(n);
    for(let i=0;i<n;i++) {
      const a=firstReady(xs[i].ready), b=firstReady(xs[i].extReady);
      L[i]=l0=fifo?Math.max(l0+1,a):a;
      E[i]=e0=fifo?Math.max(e0+1,b):b;
      if(i>=2 && i<n-2) {cross+=+(b<a);compared++;}
      if(l0-a>1 || e0-b>1) overflow++;
    }
    const from=Math.max(L[1],E[1])+1, until=Math.min(L[n-2],E[n-2]);
    for(let i=1;i<n-1;i++) {
      if(L[i]<from||E[i]<from||L[i]>=until||E[i]>=until) continue;
      if(L[i]<L[i+1] && E[i]<E[i+1]) {matched++;advanced+=+(E[i]<L[i]);}
      else if(E[i]===E[i+1] && L[i]<L[i+1]) unseen++;
    }
    for(let k=from-1;k<until;k++) {
      const prevL=li,prevE=ei;
      while(li+1<n && L[li+1]<=k) li++;
      while(ei+1<n && E[ei+1]<=k) ei++;
      if(k<from) continue;
      slots++;
      idGain+=ei-li;
      sourceGain+=(xs[ei].rtp-xs[li].rtp)/.09;
      newer+=+(ei>li); older+=+(ei<li);
      lowSkipped+=Math.max(0,li-prevL-1);
      extSkipped+=Math.max(0,ei-prevE-1);
      if(li===prevL){lowRepeats++;lh++;}else lh=0;
      if(ei===prevE){extRepeats++;eh++;if(li!==prevL)alone++;}else eh=0;
      lowMax=Math.max(lowMax,lh);extMax=Math.max(extMax,eh);
    }
  }
  assert(Number.isFinite(sourceGain));
  return {phaseMs:round(phi/1000),slots,newerPct:100*newer/slots,olderPct:100*older/slots,
    matched,earlierMatchedPct:100*advanced/matched,eligibleEarlierPct:100*cross/compared,
    savedByIdMs:idGain*period/slots/1000,savedByRtpMs:sourceGain/slots/1000,
    lowRepeats,extRepeats,extOnlyRepeats:alone,lowSkipped,extSkipped,lowMax,extMax,
    lowRepeatPct:100*lowRepeats/slots,extRepeatPct:100*extRepeats/slots,unseen,overflow};
}
function sweep(rs,n=2000,hz=60,fifo=false) {
  const period=1e6/hz;
  return Array.from({length:n},(_,i)=>phase(rs,(i+.5)*period/n,period,fifo));
}
function summarize(xs) {
  const agg=Object.fromEntries(Object.keys(xs[0]).slice(1).map(k=>[k,stats(xs.map(x=>x[k]),round)]));
  const where=test=>xs.filter(test).length;
  const large=xs.filter(x=>x.savedByRtpMs>=8.33);
  const calm=xs.filter(x=>x.extRepeatPct<=1);
  return {phases:xs.length,...agg,noGain:where(x=>x.newerPct===0),
    lessOnePct:where(x=>x.newerPct<1),noExtraRepeat:where(x=>x.extRepeats<=x.lowRepeats),
    atLeast833:large.length,atLeast1333:where(x=>x.savedByRtpMs>=13.33),
    largeMinAdded:large.length?Math.min(...large.map(x=>x.extRepeats-x.lowRepeats)):null,
    calmMaxGain:calm.length?round(Math.max(...calm.map(x=>x.savedByRtpMs))):null};
}

function hitches(rs) {
  return rs.flatMap(r=>r.data.flatMap((z,i,all)=>{
    if(!i) return [];
    const prev=all[i-1],low=z.p-prev.p,ext=z.extP-prev.extP;
    if(Math.max(low,ext)<=25000) return [];
    const after=all.slice(i,i+4);
    return [{arm:r.arm,id:z.id,rtp:ms((z.rtp-prev.rtp)/.09),
      handoff:ms(z.h-prev.h),decode:ms(z.d-prev.d),
      lowMs:diff([prev,...after].map(x=>x.p)).map(ms),
      extremeMs:diff([prev,...after].map(x=>x.extP)).map(ms)}];
  }));
}
function compact(table) {
  const s=summarize(table);
  return [s.newerPct.mean,s.newerPct.median,s.newerPct.max,
    s.savedByRtpMs.mean,s.lowRepeatPct.mean,s.extRepeatPct.mean];
}
function controls() {
  const make=(lead,constant=0)=>[{data:Array.from({length:300},(_,i)=>{
    const ready=origin+i*T+10000+constant;
    return {id:i,rtp:i*1500,ready,extReady:ready-lead};
  })}];
  const same=summarize(sweep(make(0),120));
  assert.equal(same.newerPct.max,0);
  assert.equal(same.extRepeats.max,0);
  const early=summarize(sweep(make(6000),1000));
  assert(Math.abs(early.newerPct.mean-36)<.11);
  assert.equal(early.extRepeats.max,0);
  assert.equal(early.lowRepeats.max,0);
  const jitter=make(0);
  jitter[0].data[15].extReady+=12000;
  const stall=phase(jitter,2000,T);
  assert.equal(stall.extRepeats,1);
  assert.equal(stall.extSkipped,1);
  assert.equal(stall.extMax,1);
  assert.equal(stall.lowRepeats,0);
  return {constantSix:early.newerPct.mean,matchedNull:true,oneLate:true};
}
function arrivals(ns) {
  return ns.slice(1).map((z,i)=>{
    const prev=ns[i];
    assert.equal(z[0],prev[0]+1);
    return {t:(z[5]-ns[0][5])/1e6, id:z[0], packets:z[6],
      rtp:(z[1]-prev[1])/.09, first:z[3]-prev[3], assembly:z[5]-prev[5]};
  });
}
function cadence(xs) {
  return {intervals:xs.length,light:count(xs,z=>z.packets<4),
    rtp25:count(xs,z=>z.rtp>25000),first25:count(xs,z=>z.first>25000),
    assembly25:count(xs,z=>z.assembly>25000),
    both25:count(xs,z=>z.assembly>25000 && z.rtp>25000),
    assembly8:count(xs,z=>z.assembly<8000),
    rtp:stats(xs.map(z=>z.rtp)),assembly:stats(xs.map(z=>z.assembly))};
}
// Challenge the immediate-selection assumption against the separate Extreme
// session. This file has no clock link to the other recordings or display.
function standalone() {
  const x=load('benchmark','1798344262'), b=x.stats, ns=x.network_frames;
  assert.equal(b.cadence.pacing,'Extreme');
  assert.deepEqual(x.network_columns.slice(0,7),usb.network_columns.slice(0,7));
  assert.equal(x.network_dropped_rows,0);
  const rows=arrivals(ns);
  const windows=[[0,20],[20,50],[50,55],[55,Infinity]].map(([from,to])=>
    ({from,...cadence(rows.filter(z=>z.t>=from && z.t<to))}));
  // Null model only. Treat local assembly as handoff, one serial decoder,
  // fixed mean decode/render, one free GPU and no compositor backpressure.
  // No extrapolation from the resulting timings to visible hitches.
  let d=-Infinity,g=-Infinity;
  const attempts=ns.map(z=>{
    d=Math.max(d,z[5])+1000*b.decode_ms.mean;
    const s=Math.max(d+typical,g+50);
    const p=s+1000*b.render_ms.mean;
    g=p+1000*b.gpu_render_ms.mean;
    return {d,s,p,proxyAge:p-z[5]};
  });
  const missed=count(attempts,(z,i)=>i>0 && z.d<=attempts[i-1].s);
  assert.equal(missed,0);
  return {sha256:x.hash,frames:ns.length,first:ns[0][0],last:ns.at(-1)[0],
    repairs:count(ns,z=>z[7]>0),worst:rows.reduce((a,z)=>a.assembly>=z.assembly?a:z),
    measured:b,buffer:x.triple_buffer??null,network:cadence(rows),windows,
    baselineNetwork:cadence(usb.runs.flatMap(r=>arrivals(r.network_frames))),
    freeModel:{missed,proxyAge:stats(attempts.map(z=>z.proxyAge)),
      wait:stats(attempts.map(z=>z.s-z.d))}};
}
const paired=runs.map(r=>replay(r));
const table=sweep(paired);
const byArm=paired.map(r=>({arm:r.arm,low:timing([r],false),extreme:timing([r],true),
  model:compact(sweep([r],1000))}));
const sensitivity={};
for(const [label,opts] of Object.entries({
  immediate:{delay:0,free:true},empirical:{empirical:true,offset:19},
  tenth:{delay:100},quarter:{delay:250},half:{delay:500},
  constantGpu:{service:expectedService},fasterGpu:{service:expectedService-100},
  slowerGpu:{service:expectedService+100}
})) {
  const alt=runs.map(r=>replay(r,opts));
  const timingEx=timing(alt,true);
  sensitivity[label]={model:compact(sweep(alt,500)),hitch:timingEx.over25,p99:timingEx.gap.p99};
}
const out={controls:controls(),sha256:usb.hash,referenceHash:reference.hash,standalone:standalone(),
  capture:{frames:frameCount,native:native.length,cal:cal.length,samples:samples.length,
    gpuOffsetUs:[gpuMin,gpuMax],cpuOffsetUs:[cpuMin,cpuMax],
    gpuQueue:stats(submitWait),work:stats(work),service:stats(service),
    cpuSubmit:stats(samples.map(z=>cpu(z[9])-cpu(z[8]))),
    gpuStartAfterPresentReturn:stats(samples.map(z=>gpu(z[14])-cpu(z[11]))),
    afterDecode:setup.length,waitN:wake.length,wake:stats(wake),
    earlier:stats(paired.flatMap(r=>r.data.map(z=>z.ready-z.extReady)))},
  low:timing(paired,false),extreme:timing(paired,true),hitches:hitches(paired),
  byArm,summary:summarize(table),sensitivity,
  hz5994:summarize(sweep(paired,500,59.94)),
  fifo:summarize(sweep(paired,500,60,true)),
  smoothest:table.filter(z=>z.extRepeatPct<=1).sort((a,b)=>b.savedByRtpMs-a.savedByRtpMs)[0],
  bestGain:table.slice().sort((a,b)=>b.savedByRtpMs-a.savedByRtpMs)[0]};
assert(Math.abs(out.summary.eligibleEarlierPct.mean-100*out.capture.earlier.mean/(T/1000))<.03);
if(process.argv[2]) {
  const keys=Object.keys(table[0]);
  writeFileSync(process.argv[2],[keys.join(','),...table.map(row=>keys.map(k=>round(row[k])).join(','))].join('\n')+'\n');
}
console.log(JSON.stringify(out,null,2));
