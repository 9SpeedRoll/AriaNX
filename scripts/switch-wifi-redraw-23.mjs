// node scripts/switch-wifi-redraw-23.mjs dist/a23test9/wifi_rotation_*.json
// GPU wait per half second, queue hints, stream activity and matched windows.
import {readFileSync} from 'node:fs';
const q=(a,f)=>{a=[...a].sort((x,y)=>x-y);if(!a.length)return NaN;const k=f*(a.length-1),i=Math.floor(k);return a[i]+(k-i)*((a[i+1]??a[i])-a[i]);};
const s=a=>a.length?[q(a,.5),a.reduce((x,y)=>x+y,0)/a.length,q(a,.99),Math.max(...a)].map(x=>x.toFixed(2)).join('/')+` n=${a.length}`:'-';
for(const file of process.argv.slice(2)){
  const d=JSON.parse(readFileSync(file)),r=d.runs[0],p=r.presented,n=r.network_frames,P=r.drain.probe;
  const g=r.drain.gpu,all=P.search.startup_gpu.concat(g);
  const cal=all.filter(v=>v[16]>0&&v[17]>0&&v[18]>=v[16]&&v[18]-v[16]<=3840);
  const wait=v=>{if(!v[14]||v[15]<=v[14])return null;
    const c=cal.reduce((x,y)=>Math.abs(x[16]-v[8])<Math.abs(y[16]-v[8])?x:y);
    return ((v[14]-c[17])/32+(c[16]+c[18])/2-v[8])/19200;};
  const fresh=new Map(g.filter(v=>v[2]===1).map(v=>[v[1],v]));
  const t0=p[0][4],pivot=P.stimuli[0]?.frame,pt=p.find(x=>x[0]>=pivot)?.[4];
  console.log(`\n== pass ${P.search.attempt} redraw=${P.search.wifi_redraw} phase=${P.phase} trigger ${((pt-t0)/1e6).toFixed(2)} s`);
  if(process.env.COLS)console.log(d.gpu_columns.join(),'|',d.network_columns.join(),'|',d.graphics_columns.join());
  const auto=r.auto_omissions??[];console.log('auto omissions',auto.length,JSON.stringify(auto).slice(0,200));
  let out=[];const net=new Map(n.map(x=>[x[0],x]));
  for(let t=t0;t<p.at(-1)[4];t+=5e5){
    const a=p.filter(x=>x[4]>=t&&x[4]<t+5e5),w=a.map(x=>fresh.get(x[0])).filter(Boolean).map(wait).filter(x=>x!=null);
    const kb=a.reduce((z,x)=>z+((net.get(x[0])?.[6]??0)*(net.get(x[0])?.[14]??0)),0)/1000;
    out.push(`${((t-t0)/1e6).toFixed(1)}:${w.length?q(w,.5).toFixed(1):'-'}(${(kb*8/500).toFixed(1)})`);
  }
  console.log('s:GPU wait ms(Mbps)',out.join(' '));
  for(const [name,lo,hi] of [['before',-5e6,0],['after',0,9e6]]){
    const a=p.filter(x=>x[4]>=pt+lo&&x[4]<pt+hi),w=[],age=[];
    for(const x of a){const v=fresh.get(x[0]),k=v&&wait(v);if(k==null)continue;w.push(k);age.push((x[4]-x[1])/1000-(v[11]-v[8])/19200+k);}
    const iv=a.slice(1).map((x,i)=>(x[4]-a[i][4])/1000);
    const hint=a.map(x=>r.graphics[p.indexOf(x)].at(-1));
    console.log(name,'queue hint yes/no/unknown',[1,0,-1].map(k=>hint.filter(x=>x===k).length).join('/'));
    console.log(name,'GPU wait',s(w),'| assembly to GPU',s(age),'| interval',s(iv),'>25ms',iv.filter(x=>x>25).length);
  }
}
