import net from 'node:net';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {createInterface} from 'node:readline';
import {fileURLToPath} from 'node:url';
import {channel,audio,video} from './media.mjs';

export const helper=fileURLToPath(new URL('./build/control.exe',import.meta.url));
const sdp='v=0\r\ns=Eden Lab\r\nt=0 0\r\nm=video 0 RTP/AVP 96\r\na=rtpmap:96 H264/90000\r\nm=audio 0 RTP/AVP 97\r\na=rtpmap:97 opus/48000/2\r\n';
export const apps=new Map([[11,'Resize then disconnect'],[12,'Steady 720p'],[13,'Resize only'],[14,'Disconnect at 720p'],[15,'Steady 2048x1536']]);
export async function session({id,resume,clips,log,ended,phase=600}) {
  const control=spawn(helper,[],{windowsHide:true,stdio:['pipe','pipe','ignore']});
  const lines=createInterface({input:control.stdout});
  let connected=false,playing=false,closed=false,timer,start,frame=0,seq=0;
  let fps=60, packetSize=1024, lastSize, rtsp,a,v,port;
  function close(reason='stop') {
    if (closed) return;
    closed=true;
    clearTimeout(timer); clearTimeout(expiry);
    rtsp?.close(); a?.close(); v?.close(); control.stdin.end();
    log('ended '+reason+' frames='+frame);
    ended();
  }
  const expiry=setTimeout(()=>close('startup timeout'),45000);
  control.stdin.on('error',()=>{});
  control.on('exit',()=>close('control closed'));
  control.on('error',()=>close('control unavailable'));
  try {
    const [line]=await Promise.race([once(lines,'line'),once(control,'exit').then(()=>['failed'])]);
    if(!/^PORT [1-9]\d*$/.test(line)) throw Error('ENet unavailable');
    port=Number(line.split(' ')[1]);
    lines.on('line',line=>{
      if(line==='CONNECTED') { connected=true; log('ENet connected'); }
      if(line==='DISCONNECTED') close('disconnected');
    });
    a=await channel(); v=await channel();
    for(const s of [a,v]) s.on('error',()=>close('UDP unavailable'));
    const ports={audio:a.address().port,video:v.address().port,control:port};
    rtsp=net.createServer(socket=>{
      let data=Buffer.alloc(0),done=false;
      socket.on('error',()=>{}); socket.setTimeout(5000,()=>socket.destroy());
      socket.on('data',chunk=>{
        if(done) return;
        data=Buffer.concat([data,chunk]);
        if (data.length>65536) return socket.destroy();
        const pos=data.indexOf('\r\n\r\n');
        if(pos===-1) return;
        const header=data.subarray(0,pos).toString('ascii');
        const len=Number(header.match(/^Content-Length:\s*(\d+)/im)?.[1]||0);
        if (data.length<pos+4+len) return;
        done=true;
        const [method,target]=header.split(' ');
        const seqNo=header.match(/^CSeq:\s*(\d+)/im)?.[1];
        if(!seqNo || !['OPTIONS','DESCRIBE','SETUP','ANNOUNCE','PLAY'].includes(method)) return socket.destroy();
        let extra='',body='';
        if(method==='DESCRIBE') {
          body=sdp;
          extra='Content-Type: application/sdp\r\nContent-Length: '+body.length+'\r\n';
        }
        if(method==='SETUP'){
          const type=target?.match(/streamid=(audio|video|control)/)?.[1];
          if(!type) return socket.destroy();
          extra='Session: 123456;timeout=90\r\nTransport: unicast;server_port='+ports[type]+'\r\n';
        }
        if(method==='ANNOUNCE'){
          const desc=data.subarray(pos+4).toString('ascii');
          const size=Number(desc.match(/packetSize:\s*(\d+)/i)?.[1]);
          if(size>=512 && size<=1500) packetSize=size;
          const hz=Number(desc.match(/maxFPS:\s*(\d+)/i)?.[1]);
          if(hz===30 || hz===60) fps=hz;
        }
        if(method==='PLAY') playing=true;
        log('RTSP '+method);
        socket.end('RTSP/1.0 200 OK\r\nCSeq: '+seqNo+'\r\n'+extra+'\r\n'+body);
      });
    });
    rtsp.listen(0,'127.0.0.1');
    await once(rtsp,'listening');
    rtsp.on('error',()=>close('RTSP unavailable'));
  } catch(e) {close('setup failed'); throw e;}
  function tick(){
    if(closed) return;
    if(!connected || !playing || !v.peer || !a.peer) {
      timer=setTimeout(tick,10);
      return;
    }
    const now=performance.now();
    if(start===undefined) {
      start=now; clearTimeout(expiry); log('H.264 media started fps='+fps);
    }
    // Don't send a large catch-up burst after a Windows scheduling stall.
    if(now-start-frame*1000/fps>100) { start=now-frame*1000/fps; seq=Math.round(frame*200/fps); }
    const t=now-start;
    while(seq*5<=t) audio(a,++seq);
    if(frame*1000/fps<=t) {
      const large=id===15 || (id===11 && (resume || frame>=phase)) ||
                  (id===13 && Math.floor(frame/phase)%2===1);
      const size=large?'2048x1536':'1280x720';
      if(size!==lastSize){log('source '+size+' frame='+(frame+1)); lastSize=size;}
      const index=frame%60;
      video(v,frame+1,clips[size][index],index===0,packetSize,fps);
      frame++;
      if(!resume && ((id===11 && frame===phase*2) || (id===14 && frame===phase))) {
        log('scripted disconnect, select Resume');
        control.stdin.write('D');
        timer=setTimeout(()=>close('disconnect timeout'),2000);
        return;
      }
      if(frame>=fps*300) return close('time limit');
    }
    timer=setTimeout(tick,Math.max(1,Math.min(seq*5,frame*1000/fps)-t));
  }
  tick();
  return {port:rtsp.address().port,close};
}

