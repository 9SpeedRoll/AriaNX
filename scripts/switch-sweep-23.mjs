// Run with node scripts/switch-sweep-23.mjs dist/a23test5 1798366215788
import fs from 'node:fs';
import assert from 'node:assert/strict';
const [dir,id]=process.argv.slice(2);
const period=1000/60;
const mod=t=>((t%period)+period)%period;
function stats(xs) {
  const a=xs.slice().sort((a,b)=>a-b);
  const q=f=>{const i=f*(a.length-1),j=Math.floor(i);return a[j]+(i-j)*((a[j+1]??a[j])-a[j])};
  return [q(.5),a.reduce((x,y)=>x+y,0)/a.length,q(.99),a.at(-1)].map(t=>t.toFixed(3)).join('/');
}
const groups={},resets=[],skips=[],drains=[],phases=[],errors=[];
let total=0, missing=0, behind=0;
for(let n=1;n<=14;n++){
  const files=fs.readdirSync(dir).filter(x=>x.startsWith('backlog_search_'+id+'_'+n+'_')&&x.endsWith('.json'));
  assert.equal(files.length,1);
  const d=JSON.parse(fs.readFileSync(dir+'/'+files[0]));
  const r=d.runs[0], p=r.presented, g=r.drain.gpu, probe=r.drain.probe, s=probe.search, a=s.startup_gpu;
  assert.equal(s.attempt,n);
  assert.equal(a.length,120);
  assert.equal(a[0][0],1);
  assert.equal(r.presentation_modes.length,1);
  const display=r.presentation_modes[0].display;
  assert.equal(display.renderer_id,n);
  assert(display.triple_buffer&&display.buffer_count===3&&display.swap_interval===0);
  assert([...a,...g].every(x=>!x[19]));
  assert(a.every((x,i)=>x[4]===i%2));
  const images=new Set(g.map(x=>x[4])).size;
  assert(g.every((x,i)=>x[4]===(g[0][4]+i)%images));
  const tr=s.transition;
  if(tr){
    resets.push((tr[1][1]-tr[0][1])/1000);
    skips.push(tr.at(-1)[0]-tr[0][0]-5);
    assert.equal(tr[1][0],a[0][1]);
  }
  const valid=x=>x[16]>0&&x[17]>0&&x[18]>=x[16]&&x[18]-x[16]<=3840;
  const cal=a.find(valid);
  const submit=x=>(cal[17]/32+x[8]-(cal[16]+cal[18])/2)/19200;
  // Empirical GPU start grid only. No claim that this is physical vsync.
  const starts=a.slice(1).filter(x=>x[14]).map(x=>mod(x[14]/614400)).sort((x,y)=>x-y);
  const ref=starts[Math.floor(starts.length/2)],phase=mod(submit(a[0])-ref);
  if(n>1) errors.push(...starts.map(x=>Math.min(mod(x-ref),mod(ref-x))));
  if(n>2) phases.push(phase);
  const event=probe.events.find(e=>e.action==='drain');
  const mark=new Map();
  const cals=g.filter(valid);
  for(const x of g.filter(x=>x[14]&&x[15]>x[14])){
    const c=cals.reduce((l,b)=>Math.abs(l[16]-x[8])<Math.abs(b[16]-x[8])?l:b);
    assert(Math.abs(c[16]-x[8])<=38400000);
    const wait=((x[14]-c[17])/32+(c[16]+c[18])/2-x[8])/19200;
    mark.set(x[1],[wait,wait-(x[11]-x[8])/19200]);
  }
  total+=g.length;
  behind+=r.graphics.filter(x=>x[14]===1).length;
  missing+=p.at(-1)[0]-p[0][0]+1-p.length;
  const ws=[[],[]];
  for(const [i,x] of p.entries()){
    const after=event&&x[0]>event.frame;
    const gap=i?(x[4]-p[i-1][4])/1000:0;
    if(event&&x[0]===event.frame+1){drains.push(gap);continue;}
    const key=images===3?'three':!event?'two, no drain':after?'after':'before';
    const group=groups[key]??={age:[],gap:[],gpu:[],wait:[]};
    const age=(x[4]-x[1])/1000;
    group.age.push(age);
    if(i)group.gap.push(gap);
    const m=mark.get(x[0]);
    if(m){group.wait.push(m[0]);group.gpu.push(age+m[1]);ws[after?1:0].push(m[0]);}
  }
  console.log(n,s.offset_us,s.vsync_tick,phase.toFixed(2),[0,1,2,3].map(i=>(submit(a[i])-submit(a[0])).toFixed(2)).join('/'),images,ws.map(w=>w.length?stats(w).split('/')[1]:'-').join(' -> '),probe.phase);
}
phases.sort((a,b)=>a-b);
console.log({total,missing,behind,grid:stats(errors),maxHole:Math.max(...phases.map((x,i)=>mod(phases[(i+1)%phases.length]-x))),resets:stats(resets),skips:skips.reduce((a,b)=>a+b),drains:stats(drains),count:drains.length});
for(const [key,g] of Object.entries(groups)) console.log(key,g.age.length,g.gap.filter(x=>x>25).length,Object.fromEntries(Object.entries(g).map(([k,a])=>[k,stats(a)])));
