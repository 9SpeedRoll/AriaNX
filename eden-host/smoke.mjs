// Independent loopback client. Confirm media by decoding the actual UDP payloads.
import assert from 'node:assert/strict';
import {randomBytes, sign, verify, X509Certificate} from 'node:crypto';
import {once} from 'node:events';
import {spawn,execFileSync} from 'node:child_process';
import https from 'node:https';
import net from 'node:net';
import dgram from 'node:dgram';
import {host} from './host.mjs';
import {identity,hash,crypt} from './pair.mjs';
import {helper} from './stream.mjs';

const lab=await host({port:0,phase:60});
const home='http://localhost:'+lab.port, cid='0123456789ABCDEF',loop='127.0.0.1';
function get(path){return fetch(home+'/'+path+'?uniqueid='+cid).then(r=>r.text());}
function pair(args){return fetch(home+'/pair?uniqueid='+cid+'&'+args).then(r=>r.text());}
function field(text,tag){return text.match(new RegExp('<'+tag+'>([^<]+)</'+tag+'>'))?.[1];}
const client=identity(),salt=randomBytes(16),pin=String(randomBytes(2).readUInt16BE()%10000).padStart(4,'0');
const key=hash(salt,Buffer.from(pin)).subarray(0,16);
let ca,port;
function secure(path){
  return new Promise((resolve,reject)=>{
    const req=https.get({hostname:loop,port,path:'/'+path.replace('?','?uniqueid='+cid+'&'),
      ...client,ca,agent:false},res=>{
      let str='';res.on('data',c=>str+=c);res.on('end',()=>resolve(str));
    });
    req.on('error',reject);
  });
}
async function connect(){
  port=Number(field(await get('serverinfo'),'HttpsPort'));
  const first=pair('phrase=getservercert&salt='+salt.toString('hex')+'&clientcert='+Buffer.from(client.cert).toString('hex'));
  let panel;
  for(let i=0;i<30;i++){
    panel=await (await fetch(home+'/lab')).text();
    if(panel.includes('Enter the PIN'))break;
    await new Promise(r=>setTimeout(r,50));
  }
  const csrf=panel.match(/name="csrf" value="([^"]+)"/)[1];
  await fetch(home+'/lab',{method:'POST',headers:{Origin:home},body:new URLSearchParams({csrf,pin})});
  ca=Buffer.from(field(await first,'plaincert'),'hex');
  const nonce=randomBytes(16);
  const response=await pair('clientchallenge='+crypt(key,nonce,true).toString('hex'));
  const answer=crypt(key,Buffer.from(field(response,'challengeresponse'),'hex'),false);
  const secret=randomBytes(16),cert=new X509Certificate(client.cert);
  const digest=hash(answer.subarray(32),cert.raw.subarray(-256),secret);
  const proof=Buffer.from(field(await pair('serverchallengeresp='+crypt(key,digest,true).toString('hex')),'pairingsecret'),'hex');
  const server=new X509Certificate(ca);
  assert(verify('sha256',proof.subarray(0,16),server.publicKey,proof.subarray(16)));
  assert(answer.subarray(0,32).equals(hash(nonce,server.raw.subarray(-256),proof.subarray(0,16))));
  const ack=await pair('clientpairingsecret='+Buffer.concat([secret,sign('sha256',secret,client.key)]).toString('hex'));
  assert.equal(field(ack,'paired'),'1');
  assert.equal(field(await secure('pair?phrase=pairchallenge'),'paired'),'1');
  assert.equal(field(await secure('serverinfo?'),'PairStatus'),'1');
  assert((await secure('applist?')).includes('Resize then disconnect'));
}
async function stream(resume,repeat=false){
  const target=repeat?660:65;
  const launch=await secure(resume?'resume?':repeat?'launch?appid=13':'launch?appid=11');
  const url=new URL(field(launch,'sessionUrl0'));
  let seq=0;
  async function rtsp(cmd,target='/',payload=''){
    const s=net.connect(Number(url.port),loop);
    await once(s,'connect');
    let data='';s.on('data',c=>data+=c);
    s.write(cmd+' '+target+' RTSP/1.0\r\nCSeq: '+(++seq)+'\r\nContent-Length: '+payload.length+'\r\n\r\n'+payload);
    await once(s,'end');
    assert(data.startsWith('RTSP/1.0 200'));
    return data;
  }
  await rtsp('OPTIONS');
  assert((await rtsp('DESCRIBE')).includes('H264/90000'));
  const ports={};
  for (const type of ['audio','video','control']){
    ports[type]=Number((await rtsp('SETUP','streamid='+type+'/0/0')).match(/server_port=(\d+)/)[1]);
  }
  await rtsp('ANNOUNCE','streamid=control/13/0','v=0\r\na=x-nv-video[0].packetSize:1024\r\n');
  await rtsp('PLAY');
  const c=spawn(helper,[String(ports.control)],{windowsHide:true});
  const end=once(c,'exit');
  let status=''; c.stdout.on('data',d=>status+=d);
  const v=dgram.createSocket('udp4'),a=dgram.createSocket('udp4');
  const frames=[];let audio=0;
  a.on('message',()=>audio++);
  v.on('message',b=>{assert.equal(b[24],7);frames.push(b.subarray(40));});
  try {
    v.send('PING',ports.video,loop);a.send('PING',ports.audio,loop);
    const start=Date.now();
    while(Date.now()-start<(repeat?20000:6500) && (resume||repeat?frames.length<target:!status.includes('DISCONNECTED'))) {
      await new Promise(r=>setTimeout(r,25));
    }
    assert(status.includes('CONNECTED') && audio>0);
    if(!resume && !repeat){await end;assert.equal(frames.length,120);assert(status.includes('DISCONNECTED'));}
    else {assert(frames.length>=target);await secure('cancel?');}
    const sizes=execFileSync('ffprobe',['-v','error','-f','h264','-show_entries','frame=width,height','-of','csv=p=0','pipe:0'],
      {input:Buffer.concat(frames),encoding:'ascii'}).trim().split(/\s+/);
    assert.equal(sizes.length,frames.length);
    for(const [i,size] of sizes.entries()){
      const large=repeat ? Math.floor(i/60)%2===1 : resume || i>=60;
      assert.equal(size,large?'2048,1536':'1280,720','frame '+(i+1));
    }
    console.log('Decoded',sizes.length,'frames:',[...new Set(sizes)].join(' -> '));
  }finally{c.stdin.end();v.close();a.close();}
}
try{
  await connect();
  await stream(false);
  assert.equal(field(await secure('serverinfo?'),'currentgame'),'11');
  await stream(true);
  assert.equal(field(await secure('serverinfo?'),'currentgame'),'0');
  if(process.argv.includes('--resize-stress')) await stream(false,true);
  console.log('PASS pairing, launch, resize, ENet disconnect, resume and cancel');
}finally{lab.close();}

