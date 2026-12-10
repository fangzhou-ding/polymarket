"""Audit Shanghai D-1 YES quotes from PendulumFlow v3.1 and score them with Gamma."""

import argparse
import concurrent.futures
import csv
import datetime as dt
import hashlib
import json
import tempfile
import time
import urllib.request
from decimal import Decimal
from pathlib import Path

import pyarrow as pa
import pyarrow.compute as pc
import pyarrow.parquet as pq


LIMIT = Decimal('0.001')
ZONE = dt.timezone(dt.timedelta(hours=8))
ARCHIVE = 'https://dl.pendulumflow.com/v3.1'


def download(url, body=None):
    for attempt in range(3):
        try:
            request = urllib.request.Request(url, data=None if body is None else json.dumps(body).encode(),
                                             headers={'Content-Type':'application/json','User-Agent':'Shanghai-weather-analysis'})
            with urllib.request.urlopen(request, timeout=50) as response:
                return response.read()
        except OSError:
            if attempt == 2:
                raise
            time.sleep(1 + attempt)


def signal(event, row):
    if event == 'book':
        asks = row['asks'] or []
        best = min((level['price'] for level in asks if level['size'] > 0), default=None)
        size = sum(level['size'] for level in asks if level['price'] == LIMIT)
        return best, size
    size = row['size'] if row['side'] == 'SELL' and row['price'] == LIMIT else None
    return row['best_ask'], size


def scan_marks(day, morning=False):
    start = dt.datetime.combine(day if morning else day-dt.timedelta(days=1), dt.time(), ZONE)
    begin = int(start.timestamp())
    end = begin + (43200 if morning else 86400)
    slug = f'highest-temperature-in-shanghai-on-{day:%B}-{day.day}-{day.year}'.lower()
    markets = json.loads(download('https://gamma-api.polymarket.com/events/slug/'+slug))['markets']
    tokens = {json.loads(market['clobTokenIds'])[json.loads(market['outcomes']).index('Yes')]:market for market in markets}
    history = json.loads(download('https://clob.polymarket.com/batch-prices-history',
                                 {'markets':list(tokens),'start_ts':begin,'end_ts':end-1,'fidelity':1}))['history']
    rows = []
    for token, market in tokens.items():
        created = dt.datetime.fromisoformat(market['createdAt'].replace('Z','+00:00')).timestamp()
        closed = dt.datetime.fromisoformat(market['closedTime'].replace('Z','+00:00')).timestamp()
        points = [(p['t'], Decimal(str(p['p']))) for p in history.get(token,[]) if max(begin,created)<=p['t']<min(end,closed) and p['p']>0]
        low = sorted(stamp for stamp,price in points if price<=LIMIT)
        rows.append(dict(day=day.isoformat(),band=market['groupItemTitle'],samples=len(points),
                         low_mark=min((price for _,price in points),default=None),
                         first_target=dt.datetime.fromtimestamp(low[0],ZONE).isoformat() if low else None,
                         hours=','.join(str(hour) for hour in sorted({dt.datetime.fromtimestamp(stamp,ZONE).hour for stamp in low}))))
    winners = settled_ids(markets)
    for row,market in zip(rows,tokens.values()):
        row['won'] = market['conditionId'] in winners
    return rows


def scan_file(source, instruments, results, start, end):
    parquet = pq.ParquetFile(source)
    ids = pa.array(list(instruments), type=pa.binary())
    specs = {'book':['asks'], 'price_change':['price','side','size','best_ask'], 'best_bid_ask':['best_ask']}
    for index in range(parquet.num_row_groups):
        group = parquet.metadata.row_group(index)
        keys = {group.column(col).path_in_schema: group.column(col).statistics for col in range(group.num_columns)}
        types = keys['event_type']
        kinds = [kind for kind in specs if types.min <= kind <= types.max]
        if not kinds or not any(keys['market'].min <= cid <= keys['market'].max for cid in instruments):
            continue
        markets = parquet.read_row_group(index, columns=['market'])['market']
        selected = pc.indices_nonzero(pc.is_in(markets.cast(pa.binary()), value_set=ids))
        if not len(selected):
            continue
        columns = {'market','asset_id','event_type','timestamp','recv_lag_ms'}
        for kind in kinds:
            columns.update(specs[kind])
        table = parquet.read_row_group(index, columns=list(columns), use_threads=False).take(selected)
        for row in table.to_pylist():
            instrument = instruments[row['market']]
            if row['asset_id'] != instrument['yes'] or row['event_type'] not in specs:
                continue
            stamp = row['timestamp']
            received = stamp + dt.timedelta(milliseconds=row['recv_lag_ms'])
            if not (start <= received < end and start <= stamp < end and instrument['created'] <= received < instrument['close']):
                continue
            result = results[row['market']]
            result['messages'] += 1
            if row['event_type'] == 'best_bid_ask':
                best, size = row['best_ask'], None
            else:
                best, size = signal(row['event_type'],row)
            if best != LIMIT:
                continue
            result['target_ask'] = True
            if size is None:
                continue
            for minimum in (100,1000):
                key = f'time_{minimum}'
                if size >= minimum and (not result[key] or received < result[key]):
                    result[key] = received
                    result[f'depth_{minimum}'] = size


def audit(day, hour, same_day=False):
    start = dt.datetime.combine(day if same_day else day-dt.timedelta(days=1), dt.time(hour), ZONE).astimezone(dt.timezone.utc)
    end = start+dt.timedelta(hours=1)
    slug = f'highest-temperature-in-shanghai-on-{day:%B}-{day.day}-{day.year}'.lower()
    markets = json.loads(download('https://gamma-api.polymarket.com/events/slug/'+slug))['markets']
    instruments, results = {}, {}
    for market in markets:
        cid = bytes.fromhex(market['conditionId'][2:])
        yes = json.loads(market['outcomes']).index('Yes')
        instruments[cid] = {'yes':int(json.loads(market['clobTokenIds'])[yes]).to_bytes(32,'big'),
                            'created':dt.datetime.fromisoformat(market['createdAt'].replace('Z','+00:00')),
                            'close':dt.datetime.fromisoformat(market['closedTime'].replace('Z','+00:00'))}
        results[cid] = dict(day=day.isoformat(),band=market['groupItemTitle'],condition_id=market['conditionId'],
                            messages=0,target_ask=False,time_100=None,depth_100=None,time_1000=None,depth_1000=None)
    stamp = start.strftime('%Y-%m-%dT%H')
    url = f'{ARCHIVE}/{start:%Y-%m-%d/%H}/'
    manifest = json.loads(download(url+stamp+'.manifest.json'))
    shards = [part for part in manifest['files'] if part['category']=='weather' and part['role']=='lean']
    if not shards:
        raise ValueError('missing weather shard')
    for part in shards:
        cached = Path('runtime')/part['file']
        data = cached.read_bytes() if cached.is_file() else download(url+part['file'])
        if hashlib.sha256(data).hexdigest() != part['sha256']:
            raise ValueError('archive checksum mismatch')
        with tempfile.TemporaryFile() as source:
            source.write(data)
            del data
            source.seek(0)
            scan_file(source,instruments,results,start,end)
    winners = settled_ids(markets)
    for result in results.values():
        result['won'] = result['condition_id'] in winners
        result['generation'] = manifest['generation']
        for key in ('time_100','time_1000'):
            if result[key]:
                result[key] = result[key].astimezone(ZONE).isoformat(timespec='milliseconds')
    return list(results.values())


def settled_ids(markets):
    winners = set()
    for market in markets:
        yes = json.loads(market['outcomes']).index('Yes')
        prices = json.loads(market['outcomePrices'])
        status = market.get('resolutionStatus') or market.get('umaResolutionStatus')
        if not market['closed'] or str(status).lower() not in ('resolved','finalized') or prices[yes] not in ('1','0'):
            raise ValueError('unverified settlement')
        if prices[yes] == '1':
            winners.add(market['conditionId'])
    if len(winners)!=1:
        raise ValueError('expected one winning band')
    return winners


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--end', type=dt.date.fromisoformat, required=True)
    parser.add_argument('--days',type=int,default=14)
    parser.add_argument('--hour',type=int,choices=range(24),default=13)
    parser.add_argument('--workers',type=int,default=4)
    parser.add_argument('--mode',choices=['book','marks'],default='book')
    parser.add_argument('--same-day',action='store_true',help='Book: use market day. Marks: market day midnight to noon instead of D-1.')
    parser.add_argument('--out',type=Path,required=True)
    args = parser.parse_args()
    days = [args.end-dt.timedelta(days=offset) for offset in range(args.days)]
    failed = []
    with args.out.open('w',encoding='utf-8-sig',newline='') as dest, concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as pool:
        tasks = {(pool.submit(audit,day,args.hour,args.same_day) if args.mode=='book' else pool.submit(scan_marks,day,args.same_day)):day for day in days}
        writer = None
        for future in concurrent.futures.as_completed(tasks):
            day = tasks[future]
            try:
                rows = future.result()
            except Exception as exc:
                print(day,'missing',repr(exc),flush=True)
                failed.append(day)
                continue
            if writer is None:
                writer = csv.DictWriter(dest,fieldnames=rows[0].keys())
                writer.writeheader()
            writer.writerows(rows)
            dest.flush()
            print(day,'bands',len(rows),'observed',sum(bool(r.get('messages',r.get('samples'))) for r in rows), flush=True)
    if failed:
        raise SystemExit(f'missing days: {failed}')


if __name__ == '__main__':
    main()
