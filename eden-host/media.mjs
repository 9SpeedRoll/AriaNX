import {execFileSync} from 'node:child_process';
import {createSocket} from 'node:dgram';
import {once} from 'node:events';

// One second of motion per GOP. SPS + PPS + IDR at each boundary.
export function clip(size, color) {
  const input = 'color=c='+color+':size='+size+':r=60[bg];color=c=white:s=96x96:r=60[box];[bg][box]overlay=x=80+12*n:y=280';
  const data = execFileSync('ffmpeg',['-nostdin','-v','error','-f','lavfi','-i',input,
    '-frames:v','60','-c:v','libx264','-threads','2','-preset','veryfast','-tune','zerolatency',
    '-pix_fmt','yuv420p','-x264-params','aud=1:scenecut=0:keyint=60:bframes=0:sliced-threads=0:ref=1',
    '-f','h264','pipe:1']);
  const units = [];
  let first;
  for (let i=0;i<data.length-3;i++) {
    if (data[i] || data[i+1] || data[i+2]!==1) continue;
    if (first!==undefined) units.push(data.subarray(first,data[i-1]===0 ? i-1:i));
    first=i+3;
  }
  units.push(data.subarray(first));
  const frames=[];
  for (const nal of units) {
    const type=nal[0]&31;
    if (type===9) frames.push([]);
    if ([7,8,5,1].includes(type)) frames.at(-1).push(Buffer.from([0,0,0,1]),nal);
  }
  if (frames.length!==60 || frames.some(f=>!f.length)) throw Error('Invalid generated GOP');
  return frames.map(f=>Buffer.concat(f));
}
export async function channel(){
  const s=createSocket('udp4');
  s.bind(0,'127.0.0.1');
  await once(s,'listening');
  s.on('message',(m,p)=>{
    if (p.address==='127.0.0.1' && m.toString()==='PING' && !s.peer) s.peer=p;
  });
  return s;
}
function rtp(n, video, seq, ts) {
  const b=Buffer.alloc(n);
  b[0]=video?144:128; b[1]=video?96:97;
  b.writeUInt16BE(seq&65535,2); b.writeUInt32BE(ts>>>0,4); b.writeUInt32BE(1,8);
  return b;
}
export function audio(s,seq) {
  const p=rtp(15,false,seq,seq*240);
  p.set([236,255,254],12);
  s.send(p,s.peer.port,s.peer.address);
}
export function video(s,frame,unit,idr,packetSize,fps=60) {
  const b=Buffer.concat([Buffer.from([1,0,0,idr?2:1,0,0,0,0]),unit]);
  const cap=packetSize-16;
  const count=Math.ceil(b.length/cap);
  if (count>255 || cap<256) throw Error('Unsupported RTP size');
  for(let i=0;i<count;i++){
    const part=b.subarray(i*cap,(i+1)*cap);
    const seq=s.seq=(s.seq||0)+1;
    const p=rtp(32+part.length,true,seq,frame*90000/fps);
    p.writeUInt32LE((seq<<8)>>>0,16);
    p.writeUInt32LE(frame,20);
    p[24]=1|(i===0?4:0)|(i===count-1?2:0);
    p[26]=16;
    p.writeUInt32LE(((count<<22)|(i<<12))>>>0,28);
    p.set(part,32);
    s.send(p,s.peer.port,s.peer.address);
  }
}

