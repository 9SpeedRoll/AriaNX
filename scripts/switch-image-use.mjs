// node scripts/switch-image-use.mjs <pacing_*.json>
// Per mode: swapchain images in use, wait before the GPU starts, redraws and hitches.
import {readFileSync} from 'node:fs';
const q=(a,f)=>{if(!a.length)return NaN;a=[...a].sort((x,y)=>x-y);const k=f*(a.length-1),i=Math.floor(k);return a[i]+(k-i)*((a[i+1]??a[i])-a[i]);};
const s=a=>a.length?[q(a,.5),a.reduce((x,y)=>x+y,0)/a.length,q(a,.99),q(a,1)].map(x=>x.toFixed(2)).join('/'):'-';
const d=JSON.parse(readFileSync(process.argv[2]));
console.log(d.version,'route',d.route_sample,JSON.stringify(d.runs[0].report.profile),JSON.stringify(d.queue_settings));
for(const r of d.runs){
  const p=r.presented,g=r.gpu,n=new Map(r.network_frames.map(x=>[x[0],x]));
  const cal=g.filter(v=>v[16]>0&&v[17]>0&&v[18]>=v[16]&&v[18]-v[16]<=3840);
  const wait=v=>{if(!v[14]||v[15]<=v[14]||!cal.length)return null;
    const c=cal.reduce((x,y)=>Math.abs(x[16]-v[8])<Math.abs(y[16]-v[8])?x:y);
    return ((v[14]-c[17])/32+(c[16]+c[18])/2-v[8])/19200;};
  const fresh=g.filter(v=>v[2]===1),t0=p[0][4];
  console.log(`\n== ${r.preset} fresh=${r.fresh.count} fps=${r.fresh.fps.toFixed(2)} images ${[0,1,2].map(k=>fresh.filter(v=>v[4]===k).length)} kinds ${JSON.stringify(g.reduce((o,v)=>(o[v[2]]=(o[v[2]]??0)+1,o),{}))} dropped ${r.gpu_dropped_rows}/${r.gpu_fifo_dropped_rows}/${r.presented_dropped_rows} omissions ${r.auto_omissions.length}`);
  // Share of submissions whose image differs from the previous two.
  const three=fresh.slice(2).filter((v,i)=>new Set([v[4],fresh[i][4],fresh[i+1][4]]).size===3).length;
  console.log('three-image cycling',(100*three/(fresh.length-2)).toFixed(1)+'%','renderers',r.presentation_modes.map(m=>m.display?.renderer_id+':'+m.display?.buffer_count).join());
  const w=fresh.map(v=>[v[1],wait(v)]).filter(x=>x[1]!=null),W=new Map(w),F=new Map(fresh.map(v=>[v[1],v]));
  console.log('GPU wait med/mean/p99/max',s(w.map(x=>x[1])),'n',w.length,'over 2 ms',w.filter(x=>x[1]>2).length,'over 10 ms',w.filter(x=>x[1]>10).length);
  console.log('GPU draw',s(fresh.filter(v=>v[14]>0&&v[15]>v[14]).map(v=>(v[15]-v[14])/614400)));
  const age=[];for(const x of p){const v=F.get(x[0]),k=W.get(x[0]);if(v&&k!=null)age.push((x[4]-x[1])/1000-(v[11]-v[8])/19200+k);}
  const gap=p.slice(1).map((x,i)=>(x[4]-p[i][4])/1000);
  console.log('assembly to GPU start',s(age),'| assembly to return',s(p.map(x=>(x[4]-x[1])/1000)));
  console.log('interval',s(gap),'>25ms',gap.filter(x=>x>25).length,'>50ms',gap.filter(x=>x>50).length,'missing IDs',p.at(-1)[0]-p[0][0]+1-p.length,'queue hint yes',r.graphics.filter(x=>x.at(-1)===1).length,'menu frames',p.filter(x=>x[8]).length,'uploads',r.graphics.filter(x=>x[1]>0).length);
  const bins=[];for(let t=t0;t<p.at(-1)[4];t+=2e6){const a=p.filter(x=>x[4]>=t&&x[4]<t+2e6),k=a.map(x=>W.get(x[0])).filter(x=>x!=null),im=new Set(a.map(x=>F.get(x[0])?.[4]).filter(x=>x!=null));bins.push(`${((t-t0)/1e6)}:${k.length?q(k,.5).toFixed(1):'-'}/${im.size}`);}
  console.log('s:median wait/images',bins.join(' '));
  gap.forEach((x,i)=>{if(x<=25)return;const f=p[i+1],b=p[i],a=n.get(f[0]),c=n.get(b[0]);
    console.log('hitch',((f[4]-t0)/1e6).toFixed(1)+'s',f[0],x.toFixed(1),'IDs skipped',f[0]-b[0]-1,'packet gap/span',a&&c?[(a[3]-c[3])/1000,(a[4]-a[3])/1000].map(v=>v.toFixed(1)).join('/'):null,'assembled/decoded/selected gap',[1,2,3].map(j=>((f[j]-b[j])/1000).toFixed(1)).join('/'),'later waits',p.slice(i+1,i+40).map(y=>W.get(y[0])).filter(v=>v!=null).map(v=>v.toFixed(1)).join(','));});
}
