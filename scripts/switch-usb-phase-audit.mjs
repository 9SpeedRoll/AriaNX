// Run from the repo root with Node 22+. Input clocks in us unless noted.
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
const read = (kind,id) => JSON.parse(readFileSync('dist/'+kind+'-'+id+'/'+kind+'_'+id+'.json'));
const T = 1e6/60;
const ms = t => Math.round(t)/1000;
const mean = x => x.reduce((s,t)=>s+t,0)/x.length;
function q(xs,p=.5) {
  const z = xs.slice().sort((a,b)=>a-b);
  const at = p*(z.length-1), i = Math.floor(at);
  return z[i]+(at-i)*((z[i+1]??z[i])-z[i]);
}
function stats(x) {
  return {n:x.length,mean:ms(mean(x)),p01:ms(q(x,.01)),p10:ms(q(x,.1)),
    median:ms(q(x)),p99:ms(q(x,.99)),min:ms(Math.min(...x)),max:ms(Math.max(...x))};
}
const index = rows => new Map(rows.map(r=>[r[0],r]));
const stable = gap => Math.abs(gap-16667)<=5000;
const clean = (a,b) => b[0]===a[0]+1 && !b[8] && stable(b[1]-a[1]) &&
  b[4]-a[4]>=8000 && b[4]-a[4]<=25000;
const tests = [read('drain','1798305458513'),read('recovery','1798309584491')];
const report = {clocks:[],runs:[],events:[],episodes:[]};

function analyze(t,v) {
  const presented=index(t.runs.flatMap(r=>r.presented));
  const all=t.runs.flatMap(r=>r.drain.gpu).filter(g=>g[2]===1);
  const samples=all.filter(g=>g[14]), cal=all.filter(g=>g[17]);
  // For these files a constant offset is consistent with all brackets.
  // Native submit follows S and native return precedes P on the owner.
  const lo=Math.max(...all.map(g=>g[11]/19.2-presented.get(g[1])[4]));
  const hi=Math.min(...all.map(g=>g[8]/19.2-presented.get(g[1])[3]));
  const gl=Math.max(...cal.map(g=>g[16]/19.2-g[17]/614.4));
  const gh=Math.min(...cal.map(g=>g[18]/19.2-g[17]/614.4));
  assert(lo<=hi && gl<=gh);
  const cpu=(lo+hi)/2, gpu=cpu-(gl+gh)/2;
  const first=samples[0], G=g=>g[14]/614.4-gpu;
  const grid=id=>G(first)+(id-first[1])*T;
  // Reference per capture, never compare absolute host and client epochs.
  // T3 uses the measured early schedule. T4 uses a hypothetical earlier one.
  const target=id=>grid(id)-(v===4?T:0);
  const band=g=>Math.round((G(g)-grid(g[1]))/T);
  const errors=samples.map(g=>G(g)-grid(g[1])-band(g)*T);
  assert(errors.every(x=>Math.abs(x)<110));
  report.clocks.push({v,samples:samples.length,cpuWidthUs:hi-lo,gpuWidthUs:gh-gl,
    residual:stats(errors),levels:[...new Set(samples.map(band))]});
  for(const [j,r] of t.runs.entries()) {
    const key=v+'.'+(j+1), ps=r.presented, d=index(r.decoded), n=index(r.network_frames);
    const p=index(ps), gs=r.drain.gpu.filter(z=>z[2]===1);
    const gmap=new Map(gs.map(g=>[g[1],g]));
    const rows=[];
    for(const x of ps) {
      const [id,h,dec,s,end]=x, g=gmap.get(id), net=n.get(id);
      if(!net || !g || !d.has(id) || end-ps[0][4]>=31e6) continue;
      const start=target(id), span=net[5]-net[3];
      rows.push({id,lead:start-h+span,span,work:dec-h,margin:start-dec,
        firstToH:h-net[5],rtpErr:(net[1]-r.network_frames[0][1])/.09-(id-r.network_frames[0][0])*T,
        sel:s-dec,prep:g[5],submitLead:start-(g[8]/19.2-cpu),
        fence:g[13]/19.2-cpu-start,age:end-h});
    }
    const vals=(field,z=rows)=>z.map(x=>x[field]);
    const block=z=>Object.fromEntries(['lead','span','work','margin','rtpErr'].map(k=>[k,ms(mean(vals(k,z)))]));
    const obs=gs.filter(g=>g[14] && presented.get(g[1])[4]-ps[0][4]<31e6);
    const chk=obs.map(g=>G(g)-presented.get(g[1])[2]-T);
    const unc=(hi-lo+gh-gl)/2;
    report.runs.push({key,preset:r.preset,arm:r.drain.arm,whole:block(rows),
      first300:block(rows.slice(0,300)),last300:block(rows.slice(-300)),
      details:Object.fromEntries(['lead','span','work','margin','firstToH','sel','age'].map(k=>[k,stats(vals(k))])),
      sampledOneEarlier:{...stats(chk),late:chk.filter(x=>x< -unc).length,uncertain:chk.filter(x=>Math.abs(x)<=unc).length},
      missAtOffsets:[0,1000,2000,4000,6000].map(slack=>rows.filter(x=>x.margin+slack<500).length),
      // A later source phase keeping the observed slot, with a 0.5 ms submit allowance.
      laterSource:v!==4?undefined:[0,4000,6000,8000,10000,12000].map(delay=>({
        delay:ms(delay),miss:rows.filter(x=>x.margin+T-delay<500).length})),
      lateSubmit:rows.filter(x=>x.submitLead<0 && x.fence<T)});
    if(v===3) for(const old of [7430,9860,13846,15016]) {
      if(!d.has(old)) continue;
      const z=p.get(old)??p.get(old+1), next=d.get(old+1);
      const s=old===15016?r.drain.event.selected_us:z[3];
      const h=d.get(old)[3],after=z,g=gmap.get(z[0]);
      report.events.push({old,selected:z[0],ageSec:(s-ps[0][4])/1e6,
        packetSpan:[old,old+1].map(id=>ms(n.get(id)[5]-n.get(id)[3])),
        handoffs:[ms(h-d.get(old-1)[3]),ms(next[3]-h)],
        decodeLead:ms(s-next[4]),nextGminusD:ms(target(old+1)-next[4]),
        depth:next[5],gap:ms(after[4]-p.get(old-1)[4]),
        next3:[1,2,3].map(i=>ms(p.get(z[0]+i)[4]-p.get(z[0]+i-1)[4])),
        nextDFromPrevious:ms(next[4]-p.get(old-1)[4]),
        subsequentSelect:ms(p.get(old+1)[3]-next[4]),
        priorGtoS:ms(s-target(old)),submitToEarlySlot:ms(target(z[0])-(g[8]/19.2-cpu))});
    }
    for(const g of gs.filter(g=>g[1]===11609 && v===3)) {
      report.lateExample={id:g[1],submitAfter:ms(g[8]/19.2-cpu-target(g[1])),
        fenceAfter:ms(g[13]/19.2-cpu-target(g[1])),sampled:!!g[14],
        neighbors:gs.filter(z=>z[14] && Math.abs(z[1]-g[1])<=6).map(z=>[z[1],ms(G(z)-target(z[1]))])};
    }
    const ranges=v===4?[[ps[0][0],ps.at(-1)[0]]]:j===2?[[12254,14022]]:
      j===3?[[14535,15015],[15618,16426]]:[];
    for(const [a,b] of ranges) {
      const set=rows.filter(x=>x.id>=a && x.id<=b);
      const episode={key,from:a,to:b,phase:block(set),headroom:stats(vals('margin',set))};
      opportunities(episode,r,a,b,v);
      report.episodes.push(episode);
    }
  }
}

// Reconstruct the diagnostics' past-only eligibility at the previous native
// return. Additional comparisons below hold decoder and owner clocks fixed.
function opportunities(ep,r,a,b,v) {
  const ps=r.presented, p=index(ps), d=index(r.decoded);
  const queue=r.drain.gpu.slice().sort((g,h)=>g[13]-h[13]);
  const byId=new Map(queue.filter(g=>g[2]===1).map(g=>[g[1],g]));
  let cursor=0,cal,last=-1,streak=0,anchors=[];
  const checks=[];
  for(let i=1;i<ps.length;i++) {
    const x=ps[i], [id,h,,s]=x, prev=ps[i-1];
    const cut=byId.get(prev[0])?.[11];
    while(cursor<queue.length && queue[cursor][13]<=cut) {
      const g=queue[cursor++];
      if(g[17]) cal=g[18]>=g[16] && g[18]-g[16]<=7680 ? g : undefined;
      if(g[2]!==1) {streak=0;anchors=[];continue;}
      if(!g[14]) continue;
      const prior=streak; streak=0;
      const z=p.get(g[1]);
      if(!cal || Math.abs(cal[16]-g[8])>38400000 || !z ||
         !ps.slice(Math.max(i-12,0),i).includes(z)) continue;
      const lower=Math.trunc(((g[14]-cal[17])+32*(cal[16]-g[8]))*10/6144)-1;
      const low=z[3]+lower;
      if(low-z[1]>=20000) streak=(g[1]>last && g[1]-last<=10?prior:0)+1;
      last=g[1];
      anchors.push(low-g[0]*T);
      if(anchors.length>3) anchors.shift();
    }
    if(id<a || id>b || id!==prev[0]+1 || i<15 || !d.has(id+1)) continue;
    const elapsed=prev[4]-ps[0][4];
    if(elapsed<5e6 || elapsed>30e6 || streak<3 || prev[0]-last<0 || prev[0]-last>10) continue;
    if(ps.slice(i-14,i).some((y,k)=>!clean(ps[i-15+k],y))) continue;
    const y=d.get(id+1), next=byId.get(prev[0])[0]+1;
    const est=q(anchors)+T*next;
    const c={id,s,before:prev[4],cost:x[4]-s,est,w:y[6],d:y[4],
      pair:stable(h-prev[1])&&stable(y[3]-h)};
    // Frozen timing diagnostic for the next experiment, using only the
    // previous 120 outputs to size the available margin (same submission phase).
    const hist=ps.slice(Math.max(0,i-120),i);
    if(hist.length===120 && hist.every((z,k)=>z[0]===id-120+k &&
       byId.get(z[0])?.[0]===next-120+k)) {
      const margin=hist.map((z,k)=>est-(120-k)*T-z[2]-T);
      c.room=q(margin,.10)>=5000 && q(margin,.01)>=2000;
    }
    checks.push(c);
  }
  const pairs=checks.filter(c=>c.pair);
  const possible=(c,shift=0)=>c.d-shift+250<=c.s ||
    (c.w-shift+250<=c.s && c.d-shift+250<=c.s+4000);
  const first=pairs.find(c=>possible(c));
  const shiftMs=[-10,-8,-6,-4,-2,0,2,4,6,8,10,12];
  ep.replay={armed:checks.length,first:checks[0]?.id,stable:pairs.length,
    nearestWorker:ms(Math.min(...pairs.map(x=>x.w-x.s))),
    nearestDecode:ms(Math.min(...pairs.map(x=>x.d-x.s))),
    closestFromPrior:ms(Math.min(...pairs.map(x=>x.d-x.before))),
    ready:pairs.filter(c=>c.d<=c.s).length,
    eligible:pairs.filter(c=>possible(c)).length,
    maxExistingHold:ms(Math.max(0,...pairs.filter(c=>possible(c)).map(c=>c.d+250-c.s))),
    nextDecodes:first && [1,2,3].map(k=>ms(d.get(first.id+1+k)[4]-d.get(first.id+k)[4])),
    nextTenMin:first && ms(Math.min(...Array.from({length:10},
      (_,k)=>first.est+(k+1)*T-d.get(first.id+2+k)[4]))),
    earliest:first&&[first.id,ms(first.d-first.s),ms(first.d-first.before)],
    earlierByMs:shiftMs.map(t=>[t,pairs.filter(c=>possible(c,t*1000)).length]),
    withRoom:checks.filter(c=>c.room).length};
  if(v===4) assert.equal(checks[0].id-1,r.drain.recovery.first_armed_after);
  // One probe, no re-arming, no future choice of the start. Freeze preexisting
  // selection times to inspect whether a ramp could open a pair. No claim
  // about subsequent scheduler behaviour or actual return intervals.
  ep.probes=[];
  for(const lag of [100,250,500]) for(const step of [500,1000,1500,2000]) {
    const start=checks.findIndex(c=>c.room);
    const result={lag,step,start:checks[start]?.id??null,reason:'no margin'};
    ep.probes.push(result);
    if(start<0) continue;
    let previous=checks[start].before;
    const gaps=[];
    for(let k=0;k<Math.ceil(8500/step);k++) {
      const c=checks[start+k];
      if(!c || c.id!==result.start+k || !c.room) {result.reason='unstable';break;}
      const delay=Math.min(8500,step*(k+1)), choice=c.s+delay;
      if(choice>c.est-2000 || choice-previous>21000) {result.reason='cap';break;}
      const end=choice+c.cost;
      gaps.push(end-previous);
      previous=end;
      result.reason='timeout';
      if(c.d+lag>choice) continue;
      if(!c.pair) {result.reason='irregular';break;}
      Object.assign(result,{reason:'pair',old:c.id,delay:ms(delay),remaining:ms(c.est-choice),
        gapMax:ms(Math.max(...gaps)),nextTenMin:ms(Math.min(...Array.from({length:10},
          (_,k)=>c.est+(k+1)*T-d.get(c.id+2+k)[4])))});
      break;
    }
  }
}
tests.forEach((t,i)=>analyze(t,i+3));
console.log(JSON.stringify(report,null,2));
