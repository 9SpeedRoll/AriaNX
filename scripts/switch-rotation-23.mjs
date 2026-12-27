// node scripts/switch-rotation-23.mjs dist/a23test6/rotation_<timestamp>.json
import {readFileSync} from 'node:fs';
import assert from 'node:assert/strict';
const data=JSON.parse(readFileSync(process.argv[2]));
const r=data.runs[0], d=r.drain, q=d.probe, p=r.presented;
assert(q.search.rotation && d.gpu.length && p.length);
const a=q.search.startup_gpu, g=a.concat(d.gpu);
console.log(data.version,data.route_sample,r.report.profile,r.presentation_modes,q.phase);
console.log('startup rows',a.length,'trial rows',d.gpu.length,'dropped',d.gpu_dropped);
const cal=g.filter(v=>v[16]>0&&v[17]>0&&v[18]>=v[16]&&v[18]-v[16]<=3840);
const wait=v=>{
  if(!v[14]||v[15]<=v[14]||!cal.length)return null;
  const c=cal.reduce((x,y)=>Math.abs(x[16]-v[8])<Math.abs(y[16]-v[8])?x:y);
  if(Math.abs(c[16]-v[8])>38400000)return null;
  return ((v[14]-c[17])/32+(c[16]+c[18])/2-v[8])/19200;
};
function stats(a){
  if(!a.length)return '-';
  a.sort((x,y)=>x-y);
  const pct=f=>{const k=f*(a.length-1),i=Math.floor(k);return a[i]+(k-i)*((a[i+1]??a[i])-a[i]);};
  return [pct(.5),a.reduce((x,y)=>x+y,0)/a.length,pct(.99),a.at(-1)].map(x=>x.toFixed(3)).join('/');
}
const menu=x=>x[2]===6||x[2]===7;
if(q.search.silent){
  const uploads=r.graphics.filter(x=>x[1]>=0).length;
  const extras=g.filter(x=>![1,8].includes(x[2])).length;
  const redraw=g.findIndex(x=>x[2]===8);
  const skip=(q.stimuli??[]).find(e=>e.action.startsWith('Gap'));
  console.log('silent trial: uploads or clears',uploads,'other draw kinds',extras,
    'first retained frame',g[redraw]?.[1]??'none','first planned omission',skip?.frame??'none');
  if(uploads||extras||p.some(x=>x[8]))console.warn('unexpected overlay activity: inspect before attribution');
  if(skip&&(redraw<0||g[redraw][1]>=skip.frame))console.warn('missing pre-omission redraw');
}
const boundaries=new Set([0,a.length,g.length]);
const at=i=>[i,g[i]?.[1],((g[i]?.[8]-g[0][8])/19200000).toFixed(3)];
for(const e of q.stimuli??[]){
  const i=g.findIndex(x=>x[1]>=e.frame&&[1,6].includes(x[2]));
  console.log(e,'first following submit',at(i));
  if(e.redraw_frame!=null){
    const j=g.findIndex(x=>x[1]===e.redraw_frame&&x[2]===8);
    if(j>0&&i===j+1){
      console.log('retained/fresh slots',g[j][4],g[i][4],'gap before redraw ms',
        (g[j][8]-g[j-1][8])/19200,'pair spacing ms',(g[i][8]-g[j][8])/19200);
      boundaries.add(j);
    }else console.warn('expected redraw pair missing',j,i);
  }
  if(i>=0)boundaries.add(i);
}
for(let i=1;i<g.length;i++){
  if(menu(g[i])!==menu(g[i-1])){boundaries.add(i);console.log('menu',menu(g[i]),at(i));}
  if(g[i][0]!==g[i-1][0]+1||g[i][19]!==g[i-1][19])console.warn('trace discontinuity',at(i));
}
// Require 60 consecutive cyclic draws. Count brief appearances separately.
let run=0;
for(let i=0;i<=g.length;i++){
  if(i<g.length&&(!run||g[i][0]===g[i-1][0]+1&&g[i][4]!==g[i-1][4]&&(run<2||g[i][4]!==g[i-2][4]))){run++;continue;}
  if(run>=60)console.log('sustained three-image rotation',at(i-run),at(i-1),run);
  run=i<g.length&&g[i][0]===g[i-1][0]+1&&g[i][4]!==g[i-1][4]?2:1;
}
const third=g.findIndex(x=>x[4]===2);
console.log('first slot 2',third<0?'never':at(third));
if(third>0){
  const start=g[third][8];
  const before=g.slice(0,third);
  const firstMenu=g.findIndex(menu);
  boundaries.add(third);
  console.log('prior retained',before.filter(x=>[2,7,8].includes(x[2])).length,
    'prior gaps under 1ms',before.filter((x,i)=>i&&(x[8]-before[i-1][8])<19200).length);
  const pre=firstMenu>=0&&firstMenu<third?
    [['last 5s before menu',g.slice(0,firstMenu).filter(x=>g[firstMenu][8]-x[8]<=96000000)],
    ['menu before slot 2',g.slice(firstMenu,third)]]:
    [['last 5s before slot 2',before.filter(x=>start-x[8]<=96000000)]];
  for(const [label,b] of [...pre,['first 5s after',g.slice(third).filter(x=>x[8]-start<=96000000)],
    ['all after',g.slice(third)]]){
    const w=b.map(wait).filter(x=>x!==null);
    console.log(label,b.length,w.length,stats(w),w.length<=6?w:[]);
  }
  for(let i=third-3;i<=Math.min(g.length-1,third+3);i++){
    if(i<=0)continue;
    const x=g[i];
    console.log('frame/kind/slot, submit gap, time to acquire from prior return, GPU wait',x[1],x[2],x[4],
      (x[8]-g[i-1][8])/19200,(x[6]-g[i-1][11])/19200,wait(x));
  }
}
const edges=[...boundaries].sort((a,b)=>a-b);
for(let j=1;j<edges.length;j++){
  const i=edges[j-1], b=g.slice(i,edges[j]);
  if(!b.length)continue;
  console.log(at(i),'images',[0,1,2].map(k=>b.filter(x=>x[4]===k).length),
    'GPU wait',stats(b.map(wait).filter(x=>x!==null)),
    'submit gaps',stats(b.map((x,k)=>i+k&&x[0]===g[i+k-1][0]+1?(x[8]-g[i+k-1][8])/19200:null).filter(x=>x!==null)));
}
const gaps=p.slice(1).map((x,i)=>(x[4]-p[i][4])/1000);
const fresh=new Map(d.gpu.filter(x=>x[2]===1||x[2]===6).map(x=>[x[1],x]));
const split=[0,...(q.stimuli??[]).map(e=>p.findIndex(x=>x[0]>=e.frame)).filter(i=>i>0),p.length];
for(let j=1;j<split.length;j++){
  const start=split[j-1],end=split[j],rows=p.slice(start,end);
  if(!rows.length)continue;
  const gpuAge=[], waits=[];
  for(const x of rows){
    const v=fresh.get(x[0]), w=v?wait(v):null;
    if(w==null)continue;
    waits.push(w);
    gpuAge.push((x[4]-x[1])/1000-(v[11]-v[8])/19200+w);
  }
  console.log('window',rows[0][0],rows.at(-1)[0],'samples',waits.length,
    'GPU wait',stats(waits),'approx assembly to GPU',stats(gpuAge),
    'age',stats(rows.map(x=>(x[4]-x[1])/1000)),'internal intervals',stats(gaps.slice(start,end-1)),
    'transition',gaps[start-1],'positive uploads',r.graphics.slice(start,end).filter(x=>x[1]>0).length,
    'first upload pixels',r.graphics[start][1]);
}
for(const flag of ['menu','induced','other']){
  const idx=gaps.map((_,i)=>i).filter(i=>{
    const m=p[i][8]||p[i+1][8];
    const induced=(q.stimuli??[]).some(e=>e.frame>p[i][0]&&e.frame<=p[i+1][0]);
    return (m?'menu':induced?'induced':'other')===flag;
  });
  console.log(flag,idx.length,idx.filter(i=>gaps[i]>25).length,'interval',stats(idx.map(i=>gaps[i])),
    'age',stats(idx.map(i=>(p[i+1][4]-p[i+1][1])/1000)));
}
console.log('assembly to return',stats(p.map(x=>(x[4]-x[1])/1000)),
  'fresh gaps',stats(gaps.slice()),'missing IDs',p.at(-1)[0]-p[0][0]+1-p.length);
const packets=new Map(r.network_frames.map(x=>[x[0],x]));
gaps.forEach((gap,i)=>{
  if(gap<=25)return;
  const f=p[i+1],b=p[i],n=packets.get(f[0]),prev=packets.get(b[0]);
  console.log('hitch',f[0],gap,'following',gaps.slice(i+1,i+5),
    'first packet gap / packet span ms',n&&prev?[(n[3]-prev[3])/1000,(n[4]-n[3])/1000]:null,
    'assembly / decode / selection gaps ms',[1,2,3].map(j=>(f[j]-b[j])/1000));
});
// Relative only. Compare elapsed times from matching frame IDs to cancel
// unknown clock offsets. Long windows can still include residual clock drift.
const pivot=q.stimuli?.find(e=>e.action==='Redraw only')?.frame;
if(pivot!=null){
  const ref=p.find(x=>x[0]===pivot-1),base=packets.get(pivot-1);
  if(ref&&base)for(const [lo,hi] of [[-300,0],[0,300],[300,Infinity]]){
    const rows=p.filter(x=>x[0]-pivot>=lo&&x[0]-pivot<hi&&packets.has(x[0]));
    if(!rows.length)continue;
    const rel=k=>rows.map(x=>(x[4]-ref[4])/1000-(packets.get(x[0])[k]-base[k])/(k===1?90:1000));
    console.log('relative to frame',pivot-1,'window',lo,hi,'return minus RTP',stats(rel(1)),
      'return minus first packet',stats(rel(3)));
  }
}
