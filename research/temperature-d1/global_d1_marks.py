import concurrent.futures as futures
import datetime as dt
import gzip
import hashlib
import json
import time
from collections import defaultdict
from global_d1_books import index_markets, ROOT
from global_d1_inventory import fetch,inventory,resolved

MARKS=ROOT/'marks'
MARKS.mkdir(exist_ok=True)


def get_batch(batch):
    key=hashlib.sha256(','.join(item[0] for item in batch).encode()).hexdigest()[:20];path=MARKS/(key+'.json.gz')
    if path.exists():return
    start=int(min(item[2] for item in batch)//1000);end=int(max(item[3] for item in batch)//1000)
    body=dict(markets=[item[0] for item in batch],start_ts=start,end_ts=end-1,fidelity=1)
    history=json.loads(fetch('https://clob.polymarket.com/batch-prices-history',body))['history'];out={}
    for token,cid,begin,finish in batch:
        points=history.get(token,[]);valid=[(pt['t'],pt['p']) for pt in points if begin<=pt['t']*1000<finish and 0<pt['p']<=1];hits=[(ts,p) for ts,p in valid if p<0.01];out[cid]=(len(valid),min((p for ts,p in valid),default=None),*min(hits,default=(None,None)))
    temp=path.with_suffix('.tmp');temp.write_bytes(gzip.compress(json.dumps(out).encode(),compresslevel=1));temp.replace(path)


if __name__=='__main__':
    _,details=index_markets();groups=defaultdict(list)
    for e in inventory():
        if not resolved(e):continue
        for m in e['markets']:
            cid=m['condition'];begin,end=details[cid][-2:];
            if begin<end:groups[end].append((m['yes'],cid,begin,end))
    batches=[group[idx:idx+20] for key,group in sorted(groups.items()) for idx in range(0,len(group),20)]
    import argparse
    parser=argparse.ArgumentParser();parser.add_argument('--workers',type=int,default=8);parser.add_argument('--limit',type=int);args=parser.parse_args();batches=batches[:args.limit]
    print('batches',len(batches),flush=True);started=time.monotonic();errors=0
    with futures.ThreadPoolExecutor(args.workers) as pool:
        jobs=[pool.submit(get_batch,batch) for batch in batches]
        for n,job in enumerate(futures.as_completed(jobs),1):
            try:job.result()
            except Exception as exc:
                errors+=1
                if errors<=10:print('error',repr(exc),flush=True)
            if n%200==0 or n==len(jobs):print(n,errors,round(time.monotonic()-started,1),flush=True)
    if errors: raise SystemExit(f'{errors} price batches missing; rerun before publishing')
