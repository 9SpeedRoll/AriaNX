import http from 'node:http';
import https from 'node:https';
import {once} from 'node:events';
import {randomBytes} from 'node:crypto';
import {pathToFileURL} from 'node:url';
import {identity,exchange} from './pair.mjs';
import {apps,session} from './stream.mjs';
import {clip} from './media.mjs';

export async function host({port=48989,log=console.log,phase=600}={}) {
  const loop='127.0.0.1',ok='<paired>1</paired>',no='<paired>0</paired>';
  const clips={'1280x720':clip('1280x720','navy'),'2048x1536':clip('2048x1536','darkgreen')};
  const server=identity(), csrf=randomBytes(24).toString('hex');
  let pending,paired,secure,current,active=0,number=0;
  const history=[];
  function event(msg) {
    const line=new Date().toISOString()+' '+msg;
    history.push(line); if(history.length>14) history.shift();
    log(line);
  }
  function xml(res,body,code=200){
    const data='<root status_code="'+code+'">'+body+'</root>';
    res.writeHead(200,{'Connection':'close','Content-Type':'text/xml','Content-Length':Buffer.byteLength(data)});
    res.end(data);
  }
  function panel(req,res) {
    const origin='http://localhost:'+port;
    if(req.headers.host!=='localhost:'+port) return res.writeHead(403).end();
    res.setHeader('Cache-Control','no-store');
    res.setHeader('Content-Security-Policy',"default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'");
    res.setHeader('Referrer-Policy','no-referrer');
    if(req.method==='POST') {
      if(req.headers.origin!==origin || !(Number(req.headers['content-length'])<=256)) return res.writeHead(403).end();
      let body='';
      req.on('data',d=>{body+=d;if(body.length>256)req.destroy();});
      req.on('end',()=>{
        const form=new URLSearchParams(body);
        if(form.get('csrf')!==csrf) return res.writeHead(403).end();
        if(form.get('action')==='reset'){
          current?.close('reset'); active=0;
          event('Ready for a new launch');
        } else if(pending?.wait && Date.now()<pending.until && /^\d{4}$/.test(form.get('pin'))) {
          xml(pending.wait,ok+pending.authorize(form.get('pin')));
          pending.wait=null;
          event('PIN submitted locally');
        }
        res.writeHead(303,{Location:'/lab'}).end();
      });
      return;
    }
    res.setHeader('Content-Type','text/html; charset=utf-8');
    const status=pending?.wait?'Enter the PIN displayed by AriaNX.':paired?'Paired with AriaNX':'Waiting for AriaNX';
    res.end('<!doctype html><title>Eden streaming lab</title><style>body{max-width:720px;margin:5vh auto;background:#131a24;color:#edf5ff;font:17px system-ui;padding:18px}input,button{padding:10px;font:inherit;border-radius:5px}button{background:#94efd8;border:0;cursor:pointer}pre{font-size:13px;white-space:pre-wrap}a{color:#94efd8}</style>'+
      '<h1>Eden streaming lab</h1><p>In AriaNX choose Add Host and enter <b>localhost:'+port+'</b>. Select Pair.</p>'+
      '<h2>'+status+'</h2><form method="post" autocomplete="off"><input type="hidden" name="csrf" value="'+csrf+'">'+
      '<input name="pin" type="password" inputmode="numeric" placeholder="4-digit PIN" pattern="[0-9]{4}" maxlength="4" required> <button>Pair</button></form>'+
      '<p>Select Resize then disconnect. The blue picture is 720p. Green is 2048×1536. Select Resume after the disconnect.</p>'+
      '<a href="/lab">Refresh activity</a><pre>'+history.join('\n')+'</pre>'+
      '<form method="post"><input type="hidden" name="csrf" value="'+csrf+'"><button name="action" value="reset">End test session</button></form>');
  }
  function info(res,tls){
    xml(res,'<hostname>Eden Lab</hostname><appversion>7.1.431.-1</appversion><GsVersion>7.1.431.0</GsVersion>'+
      '<GfeVersion>3.23.0.74</GfeVersion><PairStatus>'+Number(tls)+'</PairStatus><currentgame>'+active+
      '</currentgame><state>SUNSHINE_SERVER_'+(active?'BUSY':'FREE')+'</state><ServerCodecModeSupport>1</ServerCodecModeSupport>'+
      '<HttpsPort>'+secure.address().port+'</HttpsPort>');
  }
  function clearPair() {
    if(pending?.wait && !pending.wait.writableEnded) xml(pending.wait,no);
    pending=null;
  }
  async function handle(req,res) {
    const url=new URL(req.url,'http://localhost');
    const q=url.searchParams, route=url.pathname, tls=Boolean(req.socket.encrypted);
    if(!tls && route==='/lab') return panel(req,res);
    if(req.method!=='GET') return res.writeHead(405).end();
    if(tls && (!paired || !req.socket.authorized || !req.socket.getPeerCertificate().raw?.equals(paired.client.raw) ||
       q.get('uniqueid')!==paired.id)) return xml(res,'',403);
    if(route==='/serverinfo') {event(tls?'Authenticated host status':'Host probe');return info(res,tls);}
    if(!tls){
      if(route==='/unpair'){
        if(pending?.id===q.get('uniqueid')) clearPair();
        return xml(res,no);
      }
      if(route!=='/pair') return xml(res,'',403);
      if(pending && Date.now()>pending.until) clearPair();
      if(q.get('phrase')==='getservercert'){
        if(active || pending?.wait) return xml(res,no);
        pending=exchange(server,q);
        pending.wait=res;
        const attempt=pending;
        res.on('close',()=>{if(pending===attempt && !res.writableEnded) pending=null;});
        setTimeout(()=>{if(pending===attempt) clearPair();},90000).unref();
        event('Pair requested');
        return;
      }
      if(!pending || pending.id!==q.get('uniqueid')) return xml(res,no);
      const field=pending.step(q);
      if(field!==null) return xml(res,ok+field);
      paired={id:pending.id,client:pending.client};
      pending=null;
      secure.setSecureContext({...server,ca:paired.client.toString()});
      event('Client proof verified');
      return xml(res,ok);
    }
    if(route==='/pair' && q.get('phrase')==='pairchallenge'){event('Pair confirmed over TLS');return xml(res,ok);}
    if(route==='/applist') return xml(res,[...apps].map(([id,name])=>'<App><ID>'+id+'</ID><AppTitle>'+name+'</AppTitle></App>').join(''));
    if(route==='/cancel'){current?.close('cancel');active=0;return xml(res,'<cancel>1</cancel>');}
    if(route==='/launch' || route==='/resume'){
      const resume=route==='/resume',id=resume?active:Number(q.get('appid'));
      if(!apps.has(id)) return xml(res,'',400);
      current?.close('replaced');
      const n=++number;
      event((resume?'Resume ':'Launch ')+apps.get(id));
      const next=await session({id,resume,clips,phase,log:event,ended:()=>{if(n===number) current=null;}});
      if(n!==number){next.close('superseded');return xml(res,'',409);}
      current=next;
      active=id;
      const tag=resume?'resume':'gamesession';
      return xml(res,'<'+tag+'>1</'+tag+'><sessionUrl0>rtsp://'+loop+':'+current.port+'/stream</sessionUrl0>');
    }
    xml(res,'',404);
  }
  function handler(req,res){
    handle(req,res).catch(()=>{
      event('Request failed');
      if(!res.headersSent) xml(res,no,400);
    });
  }
  secure=https.createServer({...server,requestCert:true,rejectUnauthorized:true},handler);
  secure.on('tlsClientError',()=>event('TLS handshake failed'));
  secure.listen(0,loop);await once(secure,'listening');
  const plain=http.createServer(handler);
  plain.listen(port,loop);
  try {await once(plain,'listening');} catch(e) {secure.close(); throw e;}
  port=plain.address().port;
  event('Eden Lab ready on localhost:'+port);
  return {port,close(){clearPair();current?.close();plain.close();secure.close();}};
}
if(process.argv[1] && import.meta.url===pathToFileURL(process.argv[1]).href) {
  const lab=await host();
  process.on('SIGINT',()=>lab.close());
}

