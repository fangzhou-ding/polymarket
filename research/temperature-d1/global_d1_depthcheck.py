import argparse
import collections
import concurrent.futures as futures
import datetime as dt
import gzip
import hashlib
import http.client
import json
import time
from decimal import Decimal

import pyarrow as pa
import pyarrow.compute as pc
import pyarrow.parquet as pq
from global_d1_books import ROOT, BOOKS, index_markets, fetch, HOUR

FOCUS='2026-12-08'
DEPTH=ROOT/'depth-dec08'
DEPTH.mkdir(exist_ok=True)
CENT=Decimal('.01')
NEAR_ONE=Decimal('.99')


def fetch_verified_part(url,size):
    data=bytearray();step=6*1024*1024;failures=0
    while len(data)<size:
        begin=len(data);end=min(size,begin+step)
        try:
            piece=fetch(url,headers={'Range':f'bytes={begin}-{end-1}','Accept-Encoding':'identity'});assert len(piece)==end-begin
        except http.client.IncompleteRead as exc:
            piece=exc.partial;failures+=1
            if failures>12:raise
        data.extend(piece)
    return bytes(data)


def scan_depth(hour,registry):
    date=dt.datetime.fromtimestamp(hour*3600,dt.timezone.utc);stamp=date.strftime('%Y-%m-%dT%H');dest=DEPTH/(stamp+'.json.gz')
    if dest.exists():return
    folder=f'https://dl.pendulumflow.com/v3.1/{date:%Y-%m-%d/%H}/';manifest=json.loads(fetch(folder+stamp+'.manifest.json'))
    parts=[p for p in manifest['files'] if p.get('category')=='weather' and p['role']=='lean'];assert parts
    ids=pa.array(list(registry),type=pa.binary());possible=set();confirmed={};known_book=set();seen=set()
    for part in parts:
        local=ROOT.parent/part['file'];raw=local.read_bytes() if local.exists() else fetch_verified_part(folder+part['file'],part['size']);assert hashlib.sha256(raw).hexdigest()==part['sha256']
        source=pq.ParquetFile(pa.BufferReader(raw))
        for ix in range(source.num_row_groups):
            group=source.metadata.row_group(ix);stat=group.column(0).statistics;kinds=[k for k in ['book','best_bid_ask','price_change'] if stat.min<=k<=stat.max]
            if not kinds:continue
            cols=['event_type','asset_id','timestamp','recv_lag_ms','mirror_dropped'];
            if 'book' in kinds:cols+=['bids','asks']
            if 'best_bid_ask' in kinds or 'price_change' in kinds:cols+=['best_bid','best_ask']
            if 'price_change' in kinds:cols+=['side','size','price']
            for batch in source.iter_batches(batch_size=131072,row_groups=[ix],columns=cols,use_threads=False):
                table=pa.Table.from_batches([batch]);table=table.filter(pc.is_in(table['asset_id'],value_set=ids))
                if not len(table):continue
                seen.update(table['asset_id'].unique().to_pylist())
                if 'book' in kinds:
                    for row in table.filter(pc.equal(table['event_type'],'book')).to_pylist():
                        cid,mirror,begin,end=registry[row['asset_id']];stamp_ms=int(round(row['timestamp'].timestamp()*1000));
                        if not begin-10000<=stamp_ms<end+10000 or (mirror and not row['mirror_dropped']):continue
                        levels=row['bids'] if mirror else row['asks'];
                        if any(0<(1-l['price'] if mirror else l['price'])<CENT and l['size']>0 for l in (levels or [])):possible.add(cid)
                if not ('price_change' in kinds or 'best_bid_ask' in kinds):continue
                bid,ask=table['best_bid'],table['best_ask'];focus=pc.or_kleene(pc.and_(pc.greater(bid,NEAR_ONE),pc.less(bid,1)),pc.and_(pc.greater(ask,0),pc.less(ask,CENT)))
                if 'price_change' in kinds:
                    low=pc.and_(pc.equal(table['side'],'SELL'),pc.and_(pc.greater(table['price'],0),pc.less(table['price'],CENT)))
                    high=pc.and_(pc.equal(table['side'],'BUY'),pc.and_(pc.greater(table['price'],NEAR_ONE),pc.less(table['price'],1)))
                    focus=pc.or_kleene(focus,pc.and_(pc.or_(low,high),pc.greater(table['size'],0)))
                table=table.filter(focus)
                if not len(table):continue
                yes_ids=pa.array([j for j in table['asset_id'].unique().to_pylist() if not registry[j][1]],type=pa.binary());is_yes=pc.is_in(table['asset_id'],value_set=yes_ids);is_twin=pc.and_(pc.invert(is_yes),table['mirror_dropped'])
                ask_low=pc.and_(pc.greater(table['best_ask'],0),pc.less(table['best_ask'],CENT));bid_high=pc.and_(pc.greater(table['best_bid'],NEAR_ONE),pc.less(table['best_bid'],1));signal=pc.or_kleene(pc.and_(is_yes,ask_low),pc.and_(is_twin,bid_high))
                if 'price_change' in kinds:
                    price=table['price'];volume=table['size'];side=table['side'];low=pc.and_(pc.equal(side,'SELL'),pc.and_(pc.greater(price,0),pc.less(price,CENT)));high=pc.and_(pc.equal(side,'BUY'),pc.and_(pc.greater(price,NEAR_ONE),pc.less(price,1)))
                    signal=pc.or_kleene(signal,pc.and_(pc.or_(pc.and_(is_yes,low),pc.and_(is_twin,high)),pc.greater(volume,0)))
                    proven=pc.and_(pc.and_(is_yes,low),pc.and_(pc.greater_equal(volume,100),pc.and_(pc.greater(table['best_ask'],0),pc.less_equal(table['best_ask'],price))))
                    proof=table.filter(proven).select(['asset_id','timestamp','recv_lag_ms','price']);
                    if len(proof):
                        proof=proof.append_column('received',pc.add(proof['timestamp'].cast(pa.int64()),proof['recv_lag_ms']));proof=proof.append_column('report',proof['timestamp'].cast(pa.int64()));
                        for key in proof['asset_id'].unique().to_pylist():
                            cid,mirror,begin,end=registry[key];
                            if cid in confirmed:continue
                            valid=pc.and_(pc.equal(proof['asset_id'],key),pc.and_(pc.and_(pc.greater_equal(proof['received'],begin),pc.less(proof['received'],end)),pc.and_(pc.greater_equal(proof['report'],begin),pc.less(proof['report'],end))));rows=proof.filter(valid)
                            if len(rows):
                                ix0=pc.index(rows['received'],pc.min(rows['received'])).as_py();confirmed[cid]=(rows['received'][ix0].as_py(),str(rows['price'][ix0].as_py()*100))
                potential=table.filter(signal)
                if len(potential):
                    agg=potential.group_by('asset_id',use_threads=False).aggregate([('timestamp','min'),('timestamp','max')]);
                    for row in agg.to_pylist():
                        cid,mirror,begin,end=registry[row['asset_id']];lo=int(row['timestamp_min'].timestamp()*1000);hi=int(row['timestamp_max'].timestamp()*1000)
                        if hi>=begin-10000 and lo<end+10000:possible.add(cid)
    tmp=dest.with_suffix('.tmp');tmp.write_bytes(gzip.compress(json.dumps(dict(possible=sorted(possible),confirmed=confirmed,seen=sorted({registry[x][0] for x in seen}))).encode()));tmp.replace(dest)


if __name__=='__main__':
    indices,details=index_markets();hours={h:{key:v for key,v in group.items() if details[v[0]][2]==FOCUS} for h,group in indices.items()};hours={h:g for h,g in hours.items() if g};started=time.monotonic();print('hours',len(hours),flush=True)
    import global_d1_books as books
    books.spacing=1.2
    failures=0
    with futures.ThreadPoolExecutor(4) as pool:
        jobs={pool.submit(scan_depth,h,g):h for h,g in sorted(hours.items())}
        for n,job in enumerate(futures.as_completed(jobs),1):
            try:job.result()
            except Exception as exc:
                failures+=1;print('failed',jobs[job],repr(exc),flush=True)
            if n%5==0:print(n,'hours',round(time.monotonic()-started,1),flush=True)
    if failures: raise SystemExit(f'{failures} depth-check hours missing; rerun before publishing')
