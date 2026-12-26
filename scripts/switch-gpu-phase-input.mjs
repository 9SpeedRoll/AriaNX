// Emit a clock-preserving 30s moving-input trace per measured arm.
// Every row enters the same modeled 60 Hz Low scheduler.
import {readFileSync,writeFileSync,mkdirSync} from 'node:fs';
import assert from 'node:assert/strict';
const lines=[];
// Compile the device observer into a std-only harness. Drop only serde
// attributes. Keep the actual decision code and its visibility.
mkdirSync('dist/usb-phase-3-4',{recursive:true});
const steering=readFileSync('rust/crates/client/src/controls/drain/steering.rs','utf8');
writeFileSync('dist/usb-phase-3-4/steering.rs',steering.replace(/^\s*#\[(?:derive\(serde::Serialize\)|serde\(skip\))\]/gm,''));
for (const [version,kind,id] of [[3,'drain','1798305458513'],[4,'recovery','1798309584491']]) {
  const a=JSON.parse(readFileSync('dist/'+kind+'-'+id+'/'+kind+'_'+id+'.json'));
  assert.equal(a.runs.length,4);
  for(const [j,r] of a.runs.entries()) {
    const net=new Map(r.network_frames.map(z=>[z[0],z]));
    const d=r.decoded.filter(z=>net.has(z[0])).slice(0,1800);
    assert.equal(d.length,1800);
    const r0=net.get(d[0][0])[1];
    for(const [i,[frame,,,h,end,,start]] of d.entries()) {
      assert(frame===d[0][0]+i && end>start && start>=h);
      lines.push([version*10+j+1,frame,h-d[0][3],start-h,end-start,net.get(frame)[1]-r0].join(' '));
    }
  }
}
console.log(lines.join('\n'));
