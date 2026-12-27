// Supply the two local benchmark captures under dist/ before running this replay.
import {readFileSync} from 'node:fs';
import {execFileSync} from 'node:child_process';
import assert from 'node:assert/strict';
const stats = a=>{
  a.sort((a,b)=>a-b);
  let quant=p=>{let i=p*(a.length-1),j=Math.floor(i);return a[j]+(i-j)*((a[j+1]??a[j])-a[j])};
  return [quant(.5),a.reduce((a,b)=>a+b,0)/a.length,quant(.99),a.at(-1)].map(x=>(x/1000).toFixed(3)).join('/');
};
for(const id of [1798360485,1798360579]){
  const d=JSON.parse(readFileSync('dist/benchmark-'+id+'/benchmark_'+id+'.json'));
  assert.equal(d.version,'2.0.0-alpha.23');
  assert.equal(d.graphics_columns[14],'consumer_running_behind');
  assert.equal(d.buffer_count,3);
  assert(d.graphics.every(x=>x[0]===1));
  const p=d.presented.filter(x=>!x[8]), r=new Map(d.network_frames.map(f=>[f[0],f[1]]));
  const g=new Map(d.gpu.filter(f=>f[2]===1).map(f=>[f[1],f]));
  assert.equal(p.length,d.presented.indexOf(p.at(-1))-d.presented.indexOf(p[0])+1);
  const flags=d.graphics.map(x=>x[d.graphics_columns.indexOf('consumer_running_behind')]);
  console.log(id,d.queue_settings.auto_display_queue_recovery,d.elapsed_ms,flags.length,flags.filter(x=>x===0).length,d.auto_omissions);
  function summary(p) {
    const diff=i=>p.slice(1).map((x,j)=>x[i]-p[j][i]),gap=diff(4),h=gap.filter(x=>x>25000);
    const sum=a=>a.reduce((x,y)=>x+y,0);
    const out=[p.length,sum(gap)/1e6,stats(p.map(x=>x[4]-x[1])),stats(gap),h.length,sum(h)/1000,sum(diff(0).map(x=>x-1))];
    console.log(...out);
  }
  summary(p); summary(p.slice(0,2600));
  for(const [key,fn] of Object.entries({decode:x=>x[2]-x[1],wait:x=>x[3]-x[2],submit:x=>x[4]-x[3],acquire:x=>x[5],fence:x=>x[6],present:x=>x[7]})) console.log(key,stats(p.map(fn)));
  const timed=p.map(x=>g.get(x[0])).filter(x=>x?.[14]>0);
  // Calibration rows and sampled GPU work use different cadences.
  const cal=d.gpu.filter(x=>x[16]&&x[17]&&x[18]);
  const nearest=x=>cal.reduce((a,b)=>Math.abs(b[16]-x[8])<Math.abs(a[16]-x[8])?b:a);
  const start=x=>{const c=nearest(x);return (x[14]-c[17])/32+(c[16]+c[18])/2};
  const lead=x=>(start(x)-x[8])/19.2;
  const map=new Map(p.map(x=>[x[0],x]));
  const rows=p.map(x=>g.get(x[0])).filter(Boolean);
  const report=(label,values)=>console.log(label,stats(values));
  console.log('calibration count, ratio, worst bracket us',cal.length,(cal.at(-1)[17]-cal[0][17])/(cal.at(-1)[16]-cal[0][16]),Math.max(...cal.map(x=>x[18]-x[16]))/19.2);
  console.log('image use', [0,1,2].map(j=>rows.filter(x=>x[4]===j).length),'timed',timed.length,'over 25 ms',timed.filter(x=>lead(x)>25000).length);
  report('submit to GPU marker',timed.map(lead));
  console.log('range ms',Math.min(...timed.map(lead))/1000,Math.max(...timed.map(lead))/1000);
  console.log('all fresh images', [0,1,2].map(j=>d.gpu.filter(x=>x[2]===1&&x[4]===j).length));
  report('GPU duration',timed.map(x=>(x[15]-x[14])/614.4));
  report('handoff to GPU marker estimate',timed.map(x=>{const f=map.get(x[1]);return f[4]-f[1]+(start(x)-x[11])/19.2}));
  report('submit to retirement return',rows.map(x=>(x[13]-x[8])/19.2));
  report('calibration offset',cal.map(x=>((x[16]+x[18])/2-x[17]/32)/19.2));
  const slow=p.filter(x=>x[6]>=6000);
  console.log('fences >=6ms',slow.length,'per 120 samples max jointly blocked',
    Math.max(...p.map((_,i)=>p.slice(i,i+120).filter(x=>x[3]-x[2]>=8000&&x[5]>=6000).length)));
  console.log('dropped',Object.entries(d).filter(([k,v])=>k.includes('dropped')&&v));
  console.log('hitch exclusion groups',d.presented.slice(1).reduce((a,x,i)=>{
    let b=d.presented[i];if(x[4]-b[4]>25000)a[b[8]+x[8]]++;return a;
  },[0,0,0]));
  for(let i=0;i<p.length;i+=600){
    const w=p.slice(i,i+600);console.log(i/60,stats(w.map(x=>x[4]-x[1])),stats(w.map(x=>x[6])),w.filter(x=>x[6]>=6000).length);
  }
  console.log('hitch time, id diff, assembly gap, decode gap, gap, next, fence');
  p.forEach((x,i)=>{if(i&&x[4]-p[i-1][4]>25000) console.log(Math.round((x[4]-p[0][4])/1e6),...[0,1,2,4].map(j=>x[j]-p[i-1][j]),p[i+1]?.[4]-x[4],x[6]);});
  if(!process.argv[2])continue;
  // Separate trials. Hold all later arrivals fixed and serialize CPU returns.
  // The persistent hint is deliberately synthetic and clears after one omission.
  const batch=[],cases=[];
  for(const us of [0,12000,15000])for(const hint of ['clear','one','persistent']){
    for(let j=180;j<p.length-130;j+=60){
      let prev=0;
      const frames=p.map(([n,a,d,s,t,q],i)=>{
        const shift=Math.max(0,prev-s,i===j?us:0);
        prev=t+shift;
        return [n,r.get(n)??-1,d,s+shift,prev,q,hint==='persistent'&&i>j?2:+(hint==='one'&&i===j+1)].join(' ');
      });
      batch.push([frames.length,...frames].join('\n'));cases.push([us,hint,j]);
    }
  }
  const runs=execFileSync(process.argv[2],[],{input:batch.join('\n'),encoding:'utf8',windowsHide:true}).trim().split(/\r?\n/);
  assert.equal(runs.length,cases.length);
  const counts={};
  runs.forEach((row,i)=>{
    const [us,hint,j]=cases[i],c=counts[us+' '+hint]??=[0,0,0];
    const [, , ,n,k]=row.split(' ').map(Number);c[0]++;c[1]+=n;if(n&&k-j>=120&&k-j<=125)c[2]++;
  });
  console.log('runs, omissions, omissions ~2s after stimulus',counts);
}
