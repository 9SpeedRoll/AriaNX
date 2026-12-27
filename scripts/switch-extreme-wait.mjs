// node scripts/switch-extreme-wait.mjs [extra Compare all 4 JSON ...]
// All intervals use microseconds internally. No changes to Switch or client.
import {readFileSync} from 'node:fs';
import assert from 'node:assert/strict';
const T=1e6/60;
const read=path=>JSON.parse(readFileSync(path,'utf8'));
const load=(kind,id)=>read('dist/'+kind+'-'+id+'/'+kind+'_'+id+'.json');
const avg=xs=>xs.reduce((a,b)=>a+b,0)/xs.length;
const rnd=x=>Math.round(x*1000)/1000;
const ms=x=>rnd(x/1000);
const diff=xs=>xs.slice(1).map((x,i)=>x-xs[i]);
const count=(a,p)=>a.reduce((s,x,i)=>s+Number(p(x,i)),0);
function stats(xs,scale=ms) {
  if(!xs.length) return null;
  const v=xs.slice().sort((a,b)=>a-b);
  const q=p=>{const x=p*(v.length-1),i=Math.floor(x);return scale(v[i]+(x-i)*((v[i+1]??v[i])-v[i]));};
  return {mean:scale(avg(xs)),median:q(.5),p99:q(.99),min:q(0),max:q(1)};
}
const index=rows=>new Map(rows.map(z=>[z[0],z]));
const overlap=(a,b,s,t)=>Math.max(0,Math.min(b,t)-Math.max(a,s));
const width=(xs,p=.95)=>{
  const a=xs.map(t=>t%T).sort((a,b)=>a-b),k=Math.ceil(p*a.length)-1;
  return ms(Math.min(...a.map((x,i)=>a[(i+k)%a.length]+(i+k>=a.length?T:0)-x)));
};
// Native rows attach the retire fence to the submission being retired.
// Intersect actual blocking spans with [decode,selection], regardless of row.
function native(run) {
  const ps=index(run.presented);
  const all=run.drain?.gpu??run.gpu, g=all.filter(z=>z[2]===1 && ps.has(z[1]));
  const lo=Math.max(...g.map(z=>z[11]/19.2-ps.get(z[1])[4]));
  const hi=Math.min(...g.map(z=>z[8]/19.2-ps.get(z[1])[3]));
  assert(hi>=lo);
  function at(offset) {
    const cpu=t=>t/19.2-offset;
    const spans=all.flatMap(z=>[[z[6],z[7],0],[z[12],z[13],1]])
      .filter(([a,b])=>a>0 && b>a).map(([a,b,k])=>[cpu(a),cpu(b),k]).sort((a,b)=>a[0]-b[0]);
    for(let j=1;j<spans.length;j++) assert(spans[j][0]>=spans[j-1][1]);
    let ptr=0;
    const rows=g.map(z=>{
      const [,,d,s]=ps.get(z[1]);
      while(ptr<spans.length && spans[ptr][1]<=d)ptr++;
      const split=[0,0];
      for(let i=ptr;i<spans.length && spans[i][0]<s;i++) {
        const [a,b,k]=spans[i];
        split[k]+=overlap(a,b,d,s);
      }
      return [s-d,...split,s-d-split[0]-split[1]];
    });
    const [wait,acquire,fence,other]=[0,1,2,3].map(i=>avg(rows.map(z=>z[i])));
    return {wait:ms(wait),acquire:ms(acquire),fence:ms(fence),other:ms(other),
      coveredPct:rnd(100*(1-other/wait))};
  }
  return {matched:g.length,boundUs:rnd(hi-lo),...at((lo+hi)/2),bounds:[at(lo),at(hi)],
    preAcquiredPct:rnd(100*count(g,z=>z[5]>0)/g.length)};
}
function summary(rows) {
  if(!rows.length)return null;
  const gaps=diff(rows.map(z=>z[4]));
  const waits=rows.map(z=>z[3]-z[2]);
  const above=(k,t)=>count(rows,z=>z[k]>t);
  return {n:rows.length,from:rows[0][0],to:rows.at(-1)[0],skipped:rows.at(-1)[0]-rows[0][0]+1-rows.length,
    wait:stats(waits),age:stats(rows.map(z=>z[4]-z[1])),interval:stats(gaps),
    over25:count(gaps,x=>x>25000),under100us:count(waits,x=>x<100),over2ms:count(waits,x=>x>2000),
    acq:stats(rows.map(z=>z[5])),fence:stats(rows.map(z=>z[6])),presentCall:stats(rows.map(z=>z[7])),
    phaseWidth95:[2,3,4].map(i=>width(rows.map(z=>z[i]))),
    // Durations alone can bound but cannot identify overlap with the wait.
    beyondAcquireFence:ms(avg(rows.map(z=>Math.max(0,z[3]-z[2]-z[5]-z[6])))),
    longAcq:above(5,2000),longFence:above(6,2000),menu:above(8,0)};
}
function describe(r) {
  const p=r.presented,t0=p[0][3],ns=r.network_frames||[];
  const blocks=[];
  for(let t=0;t<p.at(-1)[3]-t0;t+=5e6){
    const z=p.filter(a=>a[3]-t0>=t&&a[3]-t0<t+5e6);
    if(z.length<2) continue;
    const u=summary(z);
    blocks.push([t/1e6,u.n,u.wait.mean,u.acq.mean,u.fence.mean,u.phaseWidth95[1],u.over25,u.skipped]);
  }
  const net=ns.slice(1).map((z,i)=>[(z[1]-ns[i][1])/.09,z[3]-ns[i][3],z[5]-ns[i][5]]);
  return {preset:r.preset,arm:r.drain?.arm,sampled:r.report.stats.queue_wait_ms,frames:summary(p),blocks,
    native:(r.drain?.gpu?.length||r.gpu?.length)?native(r):undefined,
    over25Network:[0,1,2].map(k=>count(net,z=>z[k]>25000)),
    light:count(ns,z=>z[6]<4),graphics:r.graphics?.[0]?.slice(8),counter:r.report.stats.cadence};
}
// Test 8 comparison provides duration columns but no native start/end stamps.
// Compare two independently constructed predictors to per-frame observed waits.
function imageCheck(r) {
  const d=index(r.decoded),p=r.presented,epoch=p[0][3];
  const z=p.filter(x=>d.get(x[0])?.[6]>0).map(x=>{
    const [id,h,decoded,selected,returned,acq,fence]=x;
    const worker=decoded-d.get(id)[6];
    const wait=selected-decoded;
    const left=Math.max(0,acq-worker);
    const byClock=epoch+Math.ceil((decoded-epoch)/T)*T-decoded;
    return {worker,wait,left,cpu:returned-selected,acq,fence,err:Math.abs(wait-left),clockErr:Math.abs(wait-byClock)};
  });
  const quick=z.filter(q=>q.acq<1000);
  return {matched:z.length,worker:stats(z.map(q=>q.worker)),postSelection:stats(z.map(q=>q.cpu)),
    predicted:stats(z.map(q=>q.left)),error:stats(z.map(q=>q.err)),
    within100:count(z,q=>q.err<=100),ticks:stats(z.slice(1).map(q=>q.clockErr)),
    within200:count(z.slice(1),q=>q.clockErr<=200),quick:quick.length,
    quickWait:stats(quick.map(q=>q.wait)),graphics:[...new Set(r.graphics.map(g=>g.slice(8).join('/')))]};
}
function events(r) {
  const n=index(r.network_frames),p=r.presented;
  const lastBlocked=p.findLastIndex(z=>z[5]>1000);
  const gaps=p.flatMap((z,i)=>{
    if(!i||z[4]-p[i-1][4]<=25000)return [];
    const y=p[i-1],a=n.get(z[0]),b=n.get(y[0]);
    if(!a||!b)return [{id:z[0]}];
    return [{id:z[0],rtp:ms((a[1]-b[1])/.09),first:ms(a[3]-b[3]),assembly:ms(a[5]-b[5]),
      reads:ms(a[10]-b[10]),decode:ms(z[2]-y[2]),wait:ms(z[3]-z[2]),acquire:ms(z[5]),
      returns:diff(p.slice(i-1,i+4).map(x=>x[4])).map(ms)}];
  });
  const spare=p.slice(lastBlocked+1);
  return {gaps,repaired:count(r.network_frames,z=>z[7]>0),
    before:lastBlocked>0?summary(p.slice(0,lastBlocked+1)):null,
    after:spare.length>1?summary(spare):null};
}
function extra(path) {
  const x=read(path);
  return {path,version:x.version,triple:x.triple_buffer,profile:x.runs[0].report.profile,
    extreme:imageCheck(x.runs.find(r=>r.preset==='Extreme')),
    runs:x.runs.map(r=>({...describe(r),events:events(r)}))};
}
const old=load('pacing','1798285703409').runs[0];
const usb3=load('drain','1798305458513').runs[0];
const usb4=load('recovery','1798309584491').runs.find(z=>z.preset==='Extreme');
const usb6=load('recovery','1798313306750').runs[0];
const b=load('benchmark','1798344262');
const cut=old.presented.findIndex((z,i)=>i && z[0]-old.presented[i-1][0]>1);
const jump={before:summary(old.presented.slice(0,cut)),after:summary(old.presented.slice(cut+1)),
  around:old.presented.slice(cut-2,cut+4),decoded:old.decoded.filter(z=>Math.abs(z[0]-2321)<=1)};
function phaseMean(rows,k,ref) {
  const angles=rows.map(z=>(z[k]-ref)*2*Math.PI/T);
  const x=avg(angles.map(Math.cos)),y=avg(angles.map(Math.sin));
  return {ms:ms(Math.atan2(y,x)*T/(2*Math.PI)),concentration:rnd(Math.hypot(x,y))};
}
const local=load('pacing','1798287402392').runs[0];
assert.equal(local.preset,'Extreme');
const localNet=index(local.network_frames);
const switchback={
  total:summary(local.presented),
  longIntervals:local.presented.flatMap((z,i,p)=>!i||z[4]-p[i-1][4]<=25000?[]:
    [{id:z[0],gaps:diff(p.slice(i-1,i+4).map(x=>x[4])).map(ms)}]),
  windows:[[7335,8109],[8110,8884],[8885,9110],[9111,9142]].map(([from,to])=>{
    const p=local.presented.filter(z=>z[0]>=from&&z[0]<=to);
    return {...summary(p),phases:[2,3].map(i=>phaseMean(p,i,local.presented[0][3]))};
  }),
  edges:local.presented.flatMap((z,i)=>{
    if(![8110,8883,8884,8885].includes(z[0]))return [];
    const prev=local.presented[i-1],n=localNet.get(z[0]),m=localNet.get(prev[0]);
    return [{id:z[0],rtp:ms((n[1]-m[1])/.09),first:ms(n[3]-m[3]),assembly:ms(n[5]-m[5]),
      decode:ms(z[2]-prev[2]),wait:ms(z[3]-z[2]),returned:ms(z[4]-prev[4])}];
  })
};
// A counterfactual queue, not a deko3d implementation. Releasing a slot
// every tick is optional. Depth means pending tickets, not hardware images.
const asDecode=(ns,service)=>{
  let last=-Infinity;
  return ns.map(z=>last=Math.max(last,z[5])+service);
};
function replay(d,phase,depth,seed,work) {
  const tickets=[],rows=[];
  const tick=k=>d[0]+phase+k*T;
  for(let i=0;i<seed;i++)tickets.push(i);
  let end=-Infinity;
  for(let i=0;i<d.length;i++){
    const n=tickets.length;
    const gate=depth && n>=depth?tick(tickets[n-depth]):-Infinity;
    const s=Math.max(d[i]+33,gate);
    while(i+1<d.length && d[i+1]<=s)i++;
    end=Math.max(s,end)+work;
    const first=Math.ceil((end-d[0]-phase)/T);
    tickets.push(n?Math.max(first,tickets[n-1]+1):first);
    rows.push({id:i,s,w:s-d[i]});
  }
  return rows;
}
function sweep(d,work,depth,N=500) {
  const trials=[];
  for(let m=0;m<N;m++) {
    const phase=(m+.5)*T/N;
    const a=replay(d,phase,depth,0,work);
    const full=replay(d,phase,depth,depth,work);
    const lookup=new Map(a.map(z=>[z.id,z.s]));
    const lookup2=new Map(full.map(z=>[z.id,z.s]));
    const changed=full.findLast(r=>lookup.get(r.id)!==r.s);
    const omitted=a.findLast(r=>lookup2.get(r.id)!==r.s);
    const last=Math.max(changed?.s??-Infinity,omitted?.s??-Infinity);
    const waits=a.map(z=>z.w);
    const slots=diff(a.map(z=>z.s));
    // Approximate the exporter by sampling the running mean every 250ms.
    let w=0,j=0;
    const smoothed=[];
    for(let t=d[0]+250000;t<=d.at(-1);t+=250000) {
      while(j<a.length && a[j].s<=t){w=w ? .8*w+.2*a[j].w : a[j].w;j++;}
      smoothed.push(w);
    }
    trials.push({wait:avg(waits),snapshot:avg(smoothed),skip:d.length-a.length,
      gap25:count(slots,x=>x>25000),lastChangeSec:Number.isFinite(last)?(last-d[0])/1e6:0,
      fullWait:avg(full.map(z=>z.w)),fullSkip:d.length-full.length});
  }
  return {...Object.fromEntries(Object.keys(trials[0]).map(k=>[k,stats(trials.map(z=>z[k]),
    ['wait','snapshot','fullWait'].includes(k)?ms:rnd)])),
    nearBoth:count(trials,z=>Math.abs(z.snapshot/1000-b.stats.queue_wait_ms.mean)<.25
      && Math.abs(z.skip-b.stats.queue_skipped_frames)<=3)};
}
const proxy=asDecode(b.network_frames,b.stats.decode_ms.mean*1000);
const cost=(b.stats.render_ms.mean+b.stats.gpu_render_ms.mean)*1000;
const even=Array.from({length:1800},(_,i)=>i*T);
const toy={};
for(let depth of [0,1,2]){
  toy[depth]={actualCadence:sweep(proxy,cost,depth),constant60:sweep(even,cost,depth,100)};
}
assert.equal(toy[0].actualCadence.wait.mean,.033);
assert.equal(toy[0].actualCadence.skip.max,0);
const rtp=asDecode(b.network_frames.map(z=>[,,,,,z[1]/.09]),b.stats.decode_ms.mean*1000);
const first=asDecode(b.network_frames.map(z=>[,,,,,z[3]]),b.stats.decode_ms.mean*1000);
const checks={
  rtp:sweep(rtp,cost,2,200),first:sweep(first,cost,2,200),
  slow:sweep(proxy,cost+1000,2,200),fast:sweep(proxy,cost-500,2,200),
  steadyUSB:sweep(usb6.presented.map(z=>z[2]),3661,2,200),
  usb4:sweep(usb4.presented.map(z=>z[2]),3661,1,200)
};
// Test the simplified model on the same uninterrupted IDs in Test 16.
// Learn the gate phase only from the first five seconds. Start blocked.
const stretch=local.presented.filter(z=>z[0]<=9110);
assert.equal(summary(stretch).skipped,0);
const phi=stretch[0][3]+1000*phaseMean(stretch.slice(0,300),3,stretch[0][3]).ms-stretch[0][2];
switchback.replayed=[1,2].map(depth=>{
  const a=replay(stretch.map(x=>x[2]),phi,depth,depth,3661);
  return {depth,skips:stretch.length-a.length,phaseUs:phi,
    wait:switchback.windows.slice(0,3).map(({from,to})=>ms(avg(a.filter(z=>
      stretch[z.id][0]>=from&&stretch[z.id][0]<=to).map(z=>z.w)))),
    heldOutMAE:ms(avg(a.filter(z=>z.id>=300).map(z=>Math.abs(stretch[z.id][3]-z.s))))};
});
const data={test3:describe(usb3),test4:describe(usb4),test6:describe(usb6),jump,switchback,standalone:{
  stats:b.stats.queue_wait_ms,skips:b.stats.queue_skipped_frames,cost,models:toy,checks},
  extra:process.argv.slice(2).map(extra)};
console.log(JSON.stringify(data,null,2));
