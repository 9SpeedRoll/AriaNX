import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';
const id=process.argv[2] || '1798362826823';
const d=JSON.parse(readFileSync(id.endsWith('.json') ? id : `dist/backlog-${id}/backlog_${id}.json`));
const r=d.runs[0], p=r.presented, g=r.drain.gpu;
const {search,...probe}=r.drain.probe;
const {startup_gpu:startup=[],...meta}=search??{};
console.log(d.version,d.route_sample,r.preset,r.report.profile,meta,probe);
if(startup.length){
  const first=startup[0], ref=meta.vsync_tick;
  const phase=t=>ref?(((t-ref)/19.2)%(1e6/60)).toFixed(1):'unanchored';
  const cal=startup.find(x=>x[16]>0&&x[17]>0&&x[18]>=x[16]&&x[18]-x[16]<=3840);
  const wait=x=>x[14]&&cal&&Math.abs(x[8]-cal[16])<=38400000?
    (((x[14]-cal[17])/32+(cal[16]+cal[18])/2-x[8])/19200).toFixed(3):null;
  console.log('startup',startup.length,'first ID/frame/kind',first.slice(0,3),
    'dropped',startup.at(-1)[19],'images',startup.map(x=>x[4]).join(''),
    'submit/present phase us relative to event wake',phase(first[8]),phase(first[10]),
    'first GPU wait ms',wait(first),'sampled waits ms',startup.map(wait).filter(Boolean));
}
const transition=r.drain.probe.search?.transition;
if(transition)console.log('new renderer',r.presentation_modes[0]?.display?.renderer_id,
  'reset intervals us',transition.slice(1).map((v,i)=>v[1]-transition[i][1]),
  'missed IDs',transition.slice(1).map((v,i)=>v[0]-transition[i][0]-1));
const valid=g.filter(x=>x[16] && x[17] && x[18]>=x[16] && x[18]-x[16]<=3840);
const marks=g.filter(x=>x[2]===1 && x[14]>0 && x[15]>x[14]).map(x=>{
  const c=valid.reduce((a,b)=>Math.abs(a[16]-x[8])<Math.abs(b[16]-x[8])?a:b);
  assert(Math.abs(c[16]-x[8])<=38400000);
  return [x[1],((x[14]-c[17])/32+(c[16]+c[18])/2-x[8])/19.2,(x[15]-x[14])/614.4];
});
function stats(a){
  if(!a.length)return '-';
  a.sort((a,b)=>a-b);
  const q=f=>{const i=(a.length-1)*f,j=Math.floor(i);return a[j]+(i-j)*((a[j+1]??a[j])-a[j])};
  return [q(.5),a.reduce((x,y)=>x+y,0)/a.length,q(.99),a.at(-1)].map(x=>(x/1000).toFixed(4)).join('/');
}
const gap=p.map((x,i)=>i?x[4]-p[i-1][4]:0);
const submitLead=new Map(g.filter(x=>x[2]===1).map(x=>[x[1],(x[11]-x[8])/19.2]));
const ageAtReturn=new Map(p.map(x=>[x[0],x[4]-x[1]]));
console.log('display',r.presentation_modes[0]?.display,'first/last',p[0][0],p.at(-1)[0]);
const net=new Map(r.network_frames.map(x=>[x[0],x]));
console.log('frame, fresh gap us, assembly gap us, first packet gap us, packet span us, RTP delta, next four gaps');
p.forEach(([f],i)=>{
  if(gap[i]<=25000)return;
  const x=net.get(f),b=net.get(f-1);
  console.log(f,gap[i],p[i][1]-p[i-1][1],x&&b?x[3]-b[3]:null,x?x[4]-x[3]:null,x&&b?x[1]-b[1]:null,gap.slice(i+1,i+5));
});
console.log('missed',p.at(-1)[0]-p[0][0]+1-p.length,'behind',r.graphics.filter(x=>x[14]===1).length,'extra draws',g.filter(x=>x[2]!==1).map(x=>[x[1],x[2]]));
function window(label,lo,hi){
  const inside=f=>f>=lo&&f<hi;
  const rows=p.filter(x=>inside(x[0])), m=marks.filter(x=>inside(x[0]));
  // Align native Present end to the client return. Excludes scanout.
  console.log(label,'approx assembly to GPU start',stats(m.filter(([f])=>ageAtReturn.has(f)).map(([f,w])=>ageAtReturn.get(f)-submitLead.get(f)+w)));
  const intervals=gap.filter((_,i)=>i && inside(p[i][0]));
  console.log(label,rows.length,m.length,'GPU wait',stats(m.map(x=>x[1])),'draw',stats(m.map(x=>x[2])),'age',stats(rows.map(x=>x[4]-x[1])),'interval',stats(intervals),'hitches',intervals.filter(x=>x>25000).length,'images',[0,1,2].map(i=>g.filter(x=>x[2]===1&&inside(x[1])&&x[4]===i).length));
}
window('all',0,Infinity);
console.log('acquire',stats(p.map(x=>x[5])),'fence',stats(p.map(x=>x[6])));
let start=p[0][0],label='baseline';
for(const e of r.drain.probe.events){
  // A drain consumes a frame ID without a presentation. Attribute the
  // transition interval to the first fresh return following the omission.
  const i=p.findIndex(x=>x[0]>=e.frame);
  if(i<0)break;
  window(label,start,e.frame);
  console.log(e.action,'at',e.frame,gap.slice(i,i+5));
  start=p[i][0]+1;
  label='after '+e.action;
}
window(label,start,Infinity);
if(label==='after second_drain'){
  const end=p.at(-1)[0];
  window('final 300 IDs',end-299,Infinity);
  const due=r.drain.probe.events.at(-1).selected_us+10000000;
  const times=new Map(p.map(x=>[x[0],x[3]]));
  const checks=p.filter(x=>x[3]>=due&&x[3]<=due+2000000).map(x=>marks.filter(([f])=>f>start&&times.get(f)<x[3]).slice(-12).filter(([,w])=>w<=4000).length);
  console.log('max fast marks in trailing 12 at selection (offline)',Math.max(...checks));
}
