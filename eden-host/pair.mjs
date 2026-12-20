// GameStream v7 pairing, following the fork's pair_loopback fixture.
// Test identities are ephemeral. Never read or reuse Sunshine credentials.
import {execFileSync} from 'node:child_process';
import {createHash, createCipheriv, createDecipheriv, randomBytes, sign,
        timingSafeEqual, verify, X509Certificate} from 'node:crypto';

export function identity() {
  const pem=execFileSync(process.env.OPENSSL || 'C:/Program Files/Git/usr/bin/openssl.exe',
    ['req','-new','-x509','-newkey','rsa:2048','-nodes','-days','2','-sha256',
     '-subj','/CN=localhost','-addext','subjectAltName=DNS:localhost,IP:127.0.0.1',
     '-addext','basicConstraints=critical,CA:FALSE','-keyout','-','-out','-'],
    {encoding:'ascii',stdio:['ignore','pipe','ignore']});
  const cert=pem.match(/-----BEGIN CERTIFICATE-----[\s\S]+?-----END CERTIFICATE-----/)[0]+'\n';
  const key=pem.match(/-----BEGIN PRIVATE KEY-----[\s\S]+?-----END PRIVATE KEY-----/)[0]+'\n';
  return {key,cert};
}
export const hash=(...parts)=>createHash('sha256').update(Buffer.concat(parts)).digest();
export function crypt(key,data,encrypt) {
  const cipher=(encrypt?createCipheriv:createDecipheriv)('aes-128-ecb',key,null);
  cipher.setAutoPadding(false);
  return Buffer.concat([cipher.update(data),cipher.final()]);
}
function parse(q,k,n){
  const bytes=q.get(k);
  if(!bytes || bytes.length!==2*n || !/^[a-f0-9]+$/i.test(bytes)) throw Error('Invalid field');
  return Buffer.from(bytes,'hex');
}
export function exchange(server,q) {
  const pem=Buffer.from(q.get('clientcert')||'','hex');
  const client=new X509Certificate(pem);
  if (client.publicKey.asymmetricKeyType!=='rsa' ||
      client.publicKey.asymmetricKeyDetails.modulusLength!==2048 ||
      !client.verify(client.publicKey)) throw Error('Unsupported client certificate');
  const salt=parse(q,'salt',16);
  const secret=randomBytes(16), challenge=randomBytes(16);
  const signature=new X509Certificate(server.cert).raw.subarray(-256);
  const field=(name,data)=>'<'+name+'>'+data.toString('hex')+'</'+name+'>';
  let key,digest,stage=0;
  return {
    client, id:q.get('uniqueid'), until:Date.now()+90000,
    authorize(pin) {
      if(stage!==0 || !/^\d{4}$/.test(pin)) throw Error('PIN required');
      key=hash(salt,Buffer.from(pin)).subarray(0,16);
      stage=1;
      return field('plaincert',Buffer.from(server.cert));
    },
    step(q) {
      if(stage===1) {
        const nonce=crypt(key,parse(q,'clientchallenge',16),false);
        stage=2;
        const response=Buffer.concat([hash(nonce,signature,secret),challenge]);
        return field('challengeresponse',crypt(key,response,true));
      }
      if(stage===2) {
        digest=crypt(key,parse(q,'serverchallengeresp',32),false);
        stage=3;
        return field('pairingsecret',Buffer.concat([secret,sign('sha256',secret,server.key)]));
      }
      if(stage!==3) throw Error('Wrong pairing stage');
      const proof=parse(q,'clientpairingsecret',272);
      const value=proof.subarray(0,16);
      if(!verify('sha256',value,client.publicKey,proof.subarray(16)) ||
         !timingSafeEqual(digest,hash(challenge,client.raw.subarray(-256),value))) throw Error('Pairing failed');
      stage=4;
      return null;
    }
  };
}

