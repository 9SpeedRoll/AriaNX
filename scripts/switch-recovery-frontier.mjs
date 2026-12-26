import {readFileSync} from 'node:fs';
// Run with Node 22+ from the repository root. All times in microseconds.
// Deterministic sensitivity model. No emulated panel, threads, or hardware fences.
const T = 1e6 / 60;
const files = ["1798305458513","1798292755859","1798287402392","1797995081289","1797993505187","1798268699552"];
const cases = [["USB3a",0,2,12254,14022],["USB3b",0,3,14535,15015],["USB3c",0,3,15618,16426],["USB5",1,1,10815,12277],["local",2,1],["WiFi",3,1],["stress",4,1],["mobile",5,1],["sparse",1,3,15249,15300]];
const profiles = [['Low'],['Extreme'],['Ready',0,0],['2.5',2500,1000],['3',3000,500],
  ['3.5',3500,250],['3.75',3750,250],['4',4000,250],['4-no-min',4000,0],['Forced']];
const mean = a => a.reduce((x,y)=>x+y,0) / a.length;
function pct(a, p = .99) {
  if (!a.length) return NaN;
  const b = a.slice().sort((x,y)=>x-y), n = (b.length-1)*p, i = Math.floor(n);
  return b[i]+(n-i)*((b[i+1]??b[i])-b[i]);
}
function frames(run, lo = 0, hi = Infinity) {
  const network = new Map(run.network_frames.map(x=>[x[0],x[1]]));
  let last, full=0, steady=0, error=0, min=0, max=0;
  return run.decoded.filter(x=>x[0]>=lo&&x[0]<=hi).map(x=>{
    const [id,,,h,d,,w] = x;
    const rtp = network.get(id);
    // Delivery history as of this publication only. No later delivery informs selection.
    const step = rtp-last?.rtp;
    full = step>=1455 && step<=1545 && h-last.h<100000 ? full+1 : 0;
    if (step>=1470 && step<=1530 && h-last.h<100000) {
      error += (h-last.h)*9-step*100;
      min=Math.min(min,error); max=Math.max(max,error);
      steady = max-min<=27000 ? steady+1 : 0;
    } else steady=0;
    if(!steady) error=min=max=0;
    if(last && last.d>d) throw Error('Nonmonotonic decoder');
    return last={id,h,d,w,rtp,full,steady};
  });
}
function keep(a,b,s) {
  const age=s-a.h, old=age>18000, wait=s-b.d;
  if(age>24000 || (old && b.steady>=120)) return false;
  return !(b.full>=4 && b.h-a.h>=4000 &&
    (wait>=5000 || (old && b.full>=12 && wait>=4000)));
}
// One queue per scenario. The next publication or worker start becomes visible
// only after crossing its timestamp. Future arrivals can affect a hold's outcome
// but never decide whether to start it.
function simulate(xs, [mode,cap,min], phase, injected, lag, syntheticWorker=true, history=15, tolerance=5000) {
  const extreme=mode==='Extreme', parked=mode==='Forced';
  let first=0, end=0, next=0, sampleAt=0, lastID=-1, prevP=0, streak=0;
  let sampleID=-1, clean=0, lastH=0, attempt, skipped=0;
  const out=[], retire=[], anchor=xs[0].h+phase;
  let slot=anchor+(injected?T:0), completed=slot-T+3500;
  while (first<xs.length) {
    const a=xs[first];
    const available=a.d+lag;
    const floor=extreme ? 0 : next;
    let s=Math.max(floor,completed,available);
    const empty=available>Math.max(floor,completed);
    const before=s;
    // Low's occupied tick advances from its prior deadline. An empty wake rebases.
    next = empty || !next || s-next>=T ? s+T : next+T;
    while(end<xs.length && xs[end].d+lag<=s) end++;
    const depth=end-first, pair=depth===2;
    let pick = !extreme && pair && keep(a,xs[first+1],s) ? first : end-1;
    // Only consume prior samples whose simulated fence has already retired.
    while(retire.length && retire[0].done<=prevP) {
      const z=retire.shift();
      streak=z.age>=20000 ? streak+1 : 0;
      sampleID=z.id;
    }
    const ok=!attempt && streak>=3 && clean>=history && lastID-sampleID<=10 &&
      a.id===lastID+1 && pick===first;
    if(ok && parked) {
      // Deliberately consume a whole due selection, as in Test 3.
      attempt={before,index:out.length,old:a.id,kind:'forced',wait:0};
      first++; skipped++; clean=0;
      continue;
    }
    if(ok && cap!==undefined && first+1<xs.length) {
      const b=xs[first+1];
      const start=b.w ?? (syntheticWorker ? Math.max(a.d,b.h+50) : Infinity);
      // In the diagnostic, these handoffs are known when both frames are
      // ready or when the worker is already processing the second packet.
      const regular=()=>legacy || (Math.abs(a.h-lastH-16667)<=5000 && Math.abs(b.h-a.h-16667)<=5000);
      if(pair && b.id===a.id+1 && regular()) {
        pick++;
        attempt={before,index:out.length,old:a.id,kind:'ready',wait:0};
      } else if(depth===1 && cap && start<=s && s<b.d && s-start>=min && b.id===a.id+1 && regular()) {
        const released=b.d+lag;
        s=Math.min(s+cap,released);
        const success=released<=s;
        if(success) { pick++; end++; }
        attempt={before,index:out.length,old:a.id,kind:success?'wait':'timeout',wait:s-before};
      }
    }
    const b=xs[pick];
    skipped+=pick-first;
    first=pick+1;
    const p=s+320;
    // A release permits work to start. A late submission can still draw in the
    // current period, but a whole idle refresh moves the next release forward.
    const submit=s+100;
    if(submit-slot>=T) slot+=Math.floor((submit-slot)/T)*T;
    const g=Math.max(submit,slot);
    completed=g+3500;
    slot+=T;
    if(!extreme) {
      const prep=Math.min(before,Math.max(floor,b.w??b.h));
      next=Math.max(next-Math.min(4000,Math.max(0,prep-b.d-5000)),s+.75*T);
    }
    const gap=prevP?p-prevP:0;
    if(lastID+1!==b.id || gap<8000 || gap>25000 || Math.abs(b.h-lastH-16667)>tolerance) {
      clean=1;
      if(lastID+1!==b.id) {streak=0;retire.length=0;}
    } else clean++;
    if(s>=sampleAt) {
      retire.push({id:b.id,done:completed,age:g-100-b.h-40});
      sampleAt=s+100000;
    }
    out.push({id:b.id,g,p,s,h:b.h,age:p-b.h,gap});
    prevP=p;lastH=b.h;lastID=b.id;
  }
  return {out,attempt,skipped};
}
// Compare the injected slot to the same frame on an unperturbed reference.
// Missed IDs do not serve as evidence of recovery. Require three matched
// pictures back on time. Count the rest of each episode if this never happens.
function score(x,reference) {
  const base=new Map(reference.out.map(y=>[y.id,y.g]));
  const {out,attempt}=x, start=out[0].p, stop=out.at(-1).p;
  let good=0, first, late=0, elapsed=0;
  for(const [j,b] of out.entries()) {
    if(!base.has(b.id)) {good=0;continue;}
    const dt=(out[j+1]?.p??b.p)-b.p;
    const behind=b.g-base.get(b.id)>T/2;
    if(behind) {late+=dt;good=0;}
    else if(++good===3) first??=out[j-2].p;
    elapsed+=dt;
  }
  const edge=attempt?out.slice(attempt.index,attempt.index+4).map(b=>b.gap):[];
  const at=attempt?.index, prev=out[at-1];
  const stale=prev && base.has(prev.id) && prev.g-base.get(prev.id)<=T/2;
  return {first:(first??stop)-start,unresolved:first===undefined,late,elapsed,
    edge,stale,attempt,x};
}
function summary(name,mode,results) {
  const all=results.flatMap(z=>z.x.out), gaps=all.filter(y=>y.gap).map(y=>y.gap);
  const ages=all.map(y=>y.age), edges=results.flatMap(z=>z.edge);
  const count=f=>results.filter(f).length;
  const ms=x=>Number.isFinite(x)?(x/1000).toFixed(2):'-';
  const pair=a=>[ms(mean(a)),ms(pct(a))].join('/');
  return [name,mode,results.length,ms(mean(results.map(z=>z.first))),
    count(z=>z.unresolved),(100*mean(results.map(z=>z.late))/mean(results.map(z=>z.elapsed))).toFixed(1),
    pair(ages),pair(gaps),gaps.filter(x=>x>25000).length,results.reduce((n,z)=>n+z.x.skipped,0),
    count(z=>z.attempt),count(z=>z.attempt?.kind==='timeout'),count(z=>z.stale),
    count(z=>z.unseeded),ms(mean(results.filter(z=>z.attempt).map(z=>z.attempt.wait))),
    ms(pct(results.flatMap(z=>z.edge.slice(0,1)),1)),ms(pct(results.flatMap(z=>z.edge.slice(1)),1)),
    edges.filter(x=>x>25000).length,all.length].join(',');
}
function sweep(read, print, lag=100, syntheticWorker=true, history=15, tolerance=5000) {
  print('scenario,mode,trials,meanCappedRecoveryMs,unresolved,behindPct,ageMean/P99,gapMean/P99,hitches,skips,attempts,timeouts,alignedBeforeAttempt,unseededAttempts,meanHoldMs,maxEdgeMs,maxNext3Ms,hitchesEdge4,returns');
  const usb=profiles.map(()=>[]);
  for (const [label,i,r,lo,hi] of cases) {
    const xs=frames(read(i,r),lo,hi);
    const runs=profiles.map(()=>[]);
    // Synthetic restarts every five seconds. Identical input and starting
    // phases for all modes. Restrict the sparse case to a single segment.
    const segments=[];
    if(label==='sparse') segments.push(xs);
    else for(let j=0;j+300<=xs.length;j+=300) segments.push(xs.slice(j,j+300));
    for(const seg of segments) for(let phase=8000;phase<=16000;phase+=1000) {
      const baseLow=simulate(seg,profiles[0],phase,false,lag,syntheticWorker,history,tolerance);
      const baseExtreme=simulate(seg,profiles[1],phase,false,lag,syntheticWorker,history,tolerance);
      for(const [j,p] of profiles.entries()) {
        const trial=simulate(seg,p,phase,true,lag,syntheticWorker,history,tolerance);
        const z=score(trial,j===1?baseExtreme:baseLow);
        z.unseeded=j>1 && simulate(seg,p,phase,false,lag,syntheticWorker,history,tolerance).attempt;
        runs[j].push(z);
        if(label.startsWith("USB")) usb[j].push(z);
      }
    }
    for(const [j,p] of profiles.entries()) print(summary(label,p[0],runs[j]));
  }
  for (const [j,p] of profiles.entries()) print(summary("USBpooled",p[0],usb[j]));
}

// Time alignment for a separate model check only. The phase uses retrospective
// measurements, never supplied to a live detector or to the multi-phase sweep.
function validate(read,print,lag,history,tolerance) {
  function stats(ages,gaps) {
    const pair = xs => [mean(xs),pct(xs)].map(v=>(v/1000).toFixed(3)).join('/');
    return [pair(ages),pair(gaps)];
  }
  for (const [label,i,r,lo,hi] of cases.slice(0,3)) {
    const raw=read(i,r), xs=frames(raw,lo,hi);
    const ps=raw.presented.filter(x=>x[0]>=lo && x[0]<=hi);
    const at=new Map(ps.map(x=>[x[0],x[3]]));
    const observed=raw.drain.gpu.filter(x=>x[2]===1&&x[14]&&at.has(x[1]));
    const phase=pct(observed.map(x=>at.get(x[1])+100+(x[14]-x[8]*32)/614.4
      -(x[1]-lo+1)*T-xs[0].h),.5);
    print([label,'observed',phase.toFixed(1),...stats(ps.map(x=>x[4]-x[1]),
      ps.slice(1).map((x,j)=>x[4]-ps[j][4]))].join(','));
    for (const j of [0,2,7,9]) {
      const {attempt,out,skipped}=simulate(xs,profiles[j],phase,true,lag,true,history,tolerance);
      if(out.length+skipped!==xs.length) throw Error('content accounting');
      const edge=attempt?out.slice(attempt.index,attempt.index+4).map(x=>(x.gap/1000).toFixed(2)):[];
      print([label,profiles[j][0],phase.toFixed(1),...stats(out.map(x=>x.age),
        out.slice(1).map(x=>x.gap)),attempt?.old??'-',...edge].join(','));
    }
  }
}
// Fixed input checks. Frame 1060's worker is in flight when the preceding
// picture is selected. Change only its completion time to force a timeout.
function controls() {
  const assert=(ok,msg)=>{if(!ok) throw Error(msg);};
  const seq = Array.from({length:180},(_,i)=>{
    const h=1000000+T*i-(i===60?3400:0);
    return {id:1000+i,h,w:h+50,d:h+3400,full:i,steady:0};
  });
  const check=(input, profile=7, late=true)=>simulate(input,profiles[profile],11000,late,100);
  const success=check(seq),fail=check(seq.map(x=>x.id===1060?{...x,d:x.d+6000}:x));
  assert(!check(seq,7,false).attempt,'already current');
  assert(!check(seq,2).attempt,'ready-only must not defer');
  assert(success.attempt?.kind==='wait'&&success.attempt.old===1059,'missed the successor');
  assert(fail.attempt?.kind==='timeout'&&fail.attempt.old===success.attempt.old,'future leak');
  assert(fail.out[fail.attempt.index].id===1059 && fail.attempt.wait===4000,'timeout lost fallback');
  assert(success.skipped===1 && fail.skipped===0,'duplicate omission');
  assert(!check(seq.map(x=>({...x,w:x.d}))).attempt,'missing in-flight evidence');
  for(const trial of [success,fail,check(seq,9)]) {
    assert(trial.out.length+trial.skipped===seq.length,'content accounting');
  }
}
const read = (i, r) => {
  const type = i ? 'pacing' : 'drain', id = files[i];
  return JSON.parse(readFileSync(`dist/${type}-${id}/${type}_${id}.json`, 'utf8')).runs[r];
};
const legacy=process.argv.includes('--history-only');
const [lag=100, history=15, tolerance=5000, worker=1]=process.argv.slice(2)
  .filter(x=>!x.startsWith('--')).map(Number);
controls();
if (process.argv.includes('--check')) validate(read,console.log,lag,history,tolerance);
else sweep(read,console.log,lag,Boolean(worker),history,tolerance);
