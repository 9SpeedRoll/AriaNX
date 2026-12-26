# Per-window latency, pacing and submit-to-GPU summary of Switch diagnostic recordings.
# python -I scripts/switch-window-summary.py <recording.json> [...]
import json,sys,statistics as st,bisect
def q(x,p):
    x=sorted(x); h=p*(len(x)-1); i=int(h); return x[i]+((x[i+1]-x[i]) if i+1<len(x) else 0)*(h-i)
for path in sys.argv[1:]:
    a=json.load(open(path,'rb')); print(a['version'],{k:v for k,v in a.items() if k.endswith('columns')})
    cal=None
    for r in a['runs']:
        p=r['presented']; t=r['drain']; ids={x[0]:x for x in p}
        iv=[(b[4]-x[4])/1000 for x,b in zip(p,p[1:])]
        hp=[(x[4]-x[1])/1000 for x in p]; hd=[(x[2]-x[1])/1000 for x in p]; ds=[(x[3]-x[2])/1000 for x in p]
        sub=[];dg=[];gpuw=[];series=[]
        for g in t['gpu']:
            if g[17]>0: cal=(g[16],g[17],g[18])
            if g[2]==1 and g[14] and cal and g[1] in ids:
                s=(g[16] if False else cal[0])/19.2+(g[14]-cal[1])/614.4-g[8]/19.2
                x=ids[g[1]]; sub.append(s/1000); dg.append((x[3]-x[2]+s)/1000); gpuw.append((g[15]-g[14])/614400); series.append((x[4],(x[3]-x[2]+s)/1000))
        n=len(series)
        m=lambda v:f"{st.mean(v):.2f}/{q(v,.5):.2f}/{q(v,.99):.2f}"
        print(f"{t['arm']:7} n={len(p)} idgaps={sum(b[0]-x[0]!=1 for x,b in zip(p,p[1:]))} hitch>25={[round(v,1) for v in iv if v>25]}\n   H>P {m(hp)} | H>D {m(hd)} | D>S {m(ds)} | P iv {m(iv)}\n   submit>GPU {m(sub)} | D>GPU {m(dg)} p01={q(dg,.01):.2f} samples={n} | gpu work {m(gpuw)}\n   D>GPU by 5s: {[round(st.median([v for tt,v in series if k<=(tt-series[0][0])/5e6<k+1] or [0]),2) for k in range(7)]}")
