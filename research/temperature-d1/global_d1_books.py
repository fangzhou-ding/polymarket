import argparse
import concurrent.futures as futures
import datetime as dt
import gzip
import io
import json
import struct
import sys
import threading
import time
import urllib.error
import urllib.request as http
from collections import defaultdict
from decimal import Decimal
from pathlib import Path
from zoneinfo import ZoneInfo

import pyarrow as pa
import pyarrow.compute as pc
import pyarrow.parquet as pq
from global_d1_inventory import ROOT, ONE, inventory, resolved

ZONES = {}
for zone,cities in {
    'Europe/Amsterdam':'amsterdam', 'Europe/Istanbul':'ankara istanbul', 'America/New_York':'nyc atlanta miami',
    'America/Chicago':'austin chicago dallas houston', 'Asia/Shanghai':'beijing chengdu chongqing guangzhou qingdao shanghai shenzhen wuhan',
    'America/Argentina/Buenos_Aires':'buenos-aires','Asia/Seoul':'busan seoul','Africa/Johannesburg':'cape-town',
    'America/Denver':'denver','Europe/Helsinki':'helsinki','Asia/Hong_Kong':'hong-kong','Asia/Riyadh':'jeddah',
    'Asia/Karachi':'karachi','Asia/Kuala_Lumpur':'kuala-lumpur','Europe/London':'london','America/Los_Angeles':'los-angeles san-francisco seattle',
    'Asia/Kolkata':'lucknow','Europe/Madrid':'madrid','Asia/Manila':'manila','America/Mexico_City':'mexico-city','Europe/Rome':'milan',
    'Europe/Moscow':'moscow','Europe/Berlin':'munich','America/Panama':'panama-city','Europe/Paris':'paris','America/Sao_Paulo':'sao-paulo',
    'Asia/Singapore':'singapore','Asia/Taipei':'taipei','Asia/Jerusalem':'tel-aviv','Asia/Tokyo':'tokyo','America/Toronto':'toronto',
    'Europe/Warsaw':'warsaw','Pacific/Auckland':'wellington'}.items():
    ZONES.update(dict.fromkeys(cities.split(),zone))

HOUR=3600000
BOOKS=ROOT/'books'
BOOKS.mkdir(exist_ok=True)
ONE_PRICE=Decimal(1)
QUANTITY=Decimal(100)
gate=threading.Lock()
next_request=0.0
spacing=0.48


def fetch(url, headers=None):
    global next_request,spacing
    for attempt in range(6):
        with gate:
            time.sleep(max(0,next_request-time.monotonic()));next_request=time.monotonic()+spacing
        try:
            with http.urlopen(http.Request(url,headers={'User-Agent':'temperature-historical-research',**(headers or {})}),timeout=45) as res:
                return res.read()
        except urllib.error.HTTPError as exc:
            if exc.code==429:
                retry=exc.headers.get('Retry-After','');delay=int(retry) if retry.isdigit() else 45
                with gate:
                    spacing=max(spacing,1.05);next_request=max(next_request,time.monotonic()+delay)
            elif exc.code not in (503,502,504) or attempt==5:raise
        except OSError:
            if attempt==5:raise
            time.sleep(2+attempt)
    raise RuntimeError('archive rate limit, retry later')


def ms(value):
    return int(dt.datetime.fromisoformat(value.replace('Z','+00:00')).timestamp()*1000)


def index_markets():
    indices=defaultdict(dict)
    details={}
    for e in inventory():
        if not resolved(e):
            continue
        zone=ZoneInfo(ZONES[e['city']]);day=dt.date.fromisoformat(e['day'])
        midnight=lambda date: int(dt.datetime.combine(date,dt.time(),zone).timestamp()*1000)
        for m in e['markets']:
            begin=max(midnight(day-ONE),ms(m['created']));end=min(midnight(day),ms(m['closed']))
            cid=m['condition'];yes=int(m['yes']).to_bytes(32,'big');no=int(m['no']).to_bytes(32,'big')
            details[cid]=(e['kind'],e['city'],e['day'],m['band'],m['result'],begin,end)
            both=((yes,(cid,False,begin,end)),(no,(cid,True,begin,end)))
            for hour in range(begin//HOUR,(end-1)//HOUR+1):
                indices[hour].update(both)
    return indices,details


class Sparse(io.RawIOBase):
    def __init__(self,url,size):
        self.url,self.size,self.pos,self.blocks=url,size,0,[]
        self.pull(max(0,size-70000),size)
        tail=self.blocks[0][1];meta=struct.unpack('<I',tail[-8:-4])[0]+8
        if tail[-4:]!=b'PAR1':raise ValueError('not parquet')
        if meta>len(tail):self.pull(size-meta,size)
    def pull(self,start,end):
        data=fetch(self.url,headers={'Accept-Encoding':'identity','Range':f'bytes={start}-{end-1}'})
        if len(data)!=end-start:raise ValueError(f'bad range {len(data)} != {end-start}')
        self.blocks.append((start,data))
    def seekable(self):return True
    def readable(self):return True
    def tell(self):return self.pos
    def seek(self,offset,whence=0):
        self.pos=offset+(0 if whence==0 else self.pos if whence==1 else self.size);return self.pos
    def read(self,size=-1):
        start=self.pos;end=self.size if size<0 else min(self.size,start+size);self.pos=end
        if start==end:return b''
        for offset,data in reversed(self.blocks):
            if offset<=start and end<=offset+len(data):return data[start-offset:end-offset]
        self.pull(start,end);return self.blocks[-1][1]


def load_groups(folder,part,columns,select=None):
    source=Sparse(folder+part['file'],part['size']);reader=pq.ParquetFile(source)
    groups=[]
    for idx in range(reader.num_row_groups):
        group=reader.metadata.row_group(idx)
        if select is not None:
            if idx not in select:continue
        else:
            stats=group.column(0).statistics
            if not (stats.min<='book'<=stats.max):continue
        chunks=[group.column(j) for j in range(group.num_columns) if group.column(j).path_in_schema.split('.')[0] in columns]
        spans=[(col.dictionary_page_offset if col.has_dictionary_page else col.data_page_offset,col.total_compressed_size) for col in chunks]
        lo=min(x for x,n in spans);hi=max(x+n for x,n in spans);source.pull(lo,hi)
        groups.append((idx,reader.read_row_group(idx,columns=columns,use_threads=False)))
    return groups


def cheap_cost(levels,mirror):
    if not levels:return None
    asks=[(ONE_PRICE-lvl['price'] if mirror else lvl['price'],lvl['size']) for lvl in levels if lvl['size']>0 and 0<lvl['price']<1]
    if not asks or min(asks)[0]>=Decimal('.01'):return None
    remaining=QUANTITY;cost=Decimal(0)
    for price,size in sorted(asks):
        take=min(remaining,size);cost+=price*take;remaining-=take
        if cost>=1:return None
        if not remaining:return cost
    return None


def scan(hour,index):
    date=dt.datetime.fromtimestamp(hour*3600,dt.timezone.utc);stamp=date.strftime('%Y-%m-%dT%H');dest=BOOKS/(stamp+'.json.gz')
    if dest.exists():return
    folder=f'https://dl.pendulumflow.com/v3.1/{date:%Y-%m-%d/%H}/';manifest=json.loads(fetch(folder+stamp+'.manifest.json'))
    shards=[p for p in manifest['files'] if p.get('category')=='weather'];leans=[p for p in shards if p['role']=='lean']
    if not leans:raise ValueError('no weather shard')
    ids=pa.array(list(index),type=pa.binary());matches={};observed=set();snapshots=0
    for lean in leans:
        groups=load_groups(folder,lean,['asset_id','event_type','asks','bids','mirror_dropped','timestamp','recv_lag_ms','row_ordinal'])
        selected=[];mirrors=set()
        for idx,table in groups:
            filtered=table.filter(pc.and_(pc.is_in(table['asset_id'],value_set=ids),pc.equal(table['event_type'],'book')))
            rows=filtered.to_pylist();selected.extend(rows)
            if any(index[row['asset_id']][1] and row['mirror_dropped'] for row in rows):mirrors.add(idx)
        shifts={}
        if mirrors:
            prov=next(p for p in shards if p['role']=='provenance' and p.get('part')==lean.get('part') and p.get('sub_tag')==lean.get('sub_tag'))
            for idx,table in load_groups(folder,prov,['row_ordinal','twin_recv_delta_ns'],mirrors):
                shifts.update(zip(table['row_ordinal'].to_pylist(),table['twin_recv_delta_ns'].to_pylist()))
        for row in selected:
            cid,mirror,begin,end=index[row['asset_id']]
            if mirror and not row['mirror_dropped']:continue
            base=int(round(row['timestamp'].timestamp()*1000));received=base+row['recv_lag_ms']
            if mirror:received+=shifts[row['row_ordinal']]//1000000
            if not (begin<=base<end and begin<=received<end):continue
            observed.add(cid);snapshots+=1
            cost=cheap_cost(row['bids'] if mirror else row['asks'],mirror)
            if cost is not None and (cid not in matches or received<matches[cid][0]):matches[cid]=(received,str(cost),int(mirror))
    data=dict(matches=matches,observed=sorted(observed),snapshots=snapshots)
    tmp=dest.with_suffix('.tmp');tmp.write_bytes(gzip.compress(json.dumps(data).encode(),compresslevel=1));tmp.replace(dest)


if __name__=='__main__':
    parser=argparse.ArgumentParser();parser.add_argument('--workers',default=5,type=int);parser.add_argument('--limit',type=int);parser.add_argument('--sample',action='store_true');parser.add_argument('--week',action='store_true');opts=parser.parse_args()
    indices,details=index_markets();hours=sorted(indices,reverse=True)
    if opts.sample:
        focus=dt.date(2026,12,8).isoformat();focused={hour for hour,entries in indices.items() if any(details[x[0]][2]==focus for x in entries.values())}
        hours=sorted(focused,reverse=True)+[hour for hour in hours if hour not in focused and hour%24==9]
    if opts.week:
        hours=[hour for hour in hours if any('2026-12-02'<=details[x[0]][2]<='2026-12-08' for x in indices[hour].values())]
    if opts.limit:hours=hours[:opts.limit]
    print('hours',len(hours),'bands',len(details),flush=True);started=time.monotonic();errors=0
    with futures.ThreadPoolExecutor(opts.workers) as pool:
        jobs={pool.submit(scan,hour,indices[hour]):hour for hour in hours}
        for n,job in enumerate(futures.as_completed(jobs),1):
            try:job.result()
            except Exception as exc:
                errors+=1
                if errors<=10:print('error',jobs[job],repr(exc),flush=True)
            if n%100==0 or n==len(hours): print(n,'hours',errors,'errors',round(time.monotonic()-started,1),'sec',flush=True)
    if errors: raise SystemExit(f'{errors} missing snapshot hours; rerun before publishing')
