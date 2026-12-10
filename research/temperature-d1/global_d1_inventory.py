import collections
import concurrent.futures as futures
import datetime as dt
import gzip
import json
import re
import time
import urllib.parse as parse
import urllib.request as http
from pathlib import Path

ROOT = Path(__file__).resolve().parent / 'global-d1-60d'
ROOT.mkdir(exist_ok=True)
START, END = dt.date(2026, 10, 11), dt.date(2026, 12, 9)
ONE = dt.timedelta(days=1)


def fetch(url, body=None, headers=None):
    for attempt in range(4):
        try:
            req = http.Request(url, data=json.dumps(body).encode() if body else None, headers={'User-Agent':'temperature-market-research', 'Accept-Encoding':'gzip', 'Content-Type':'application/json', **(headers or {})})
            with http.urlopen(req, timeout=45) as res:
                data = res.read()
                return gzip.decompress(data) if res.headers.get('Content-Encoding') == 'gzip' else data
        except Exception:
            if attempt == 3:
                raise
            time.sleep(0.5 + attempt)


def day_events(day):
    dest = ROOT / f'gamma-{day}.json'
    if dest.exists():
        return
    records = []
    offset = 0
    while True:
        query = parse.urlencode(dict(tag_id=84, limit=100, order='id', ascending='true', offset=offset, end_date_min=day.isoformat()+'T00:00:00Z', end_date_max=(day+ONE).isoformat()+'T00:00:00Z'))
        page = json.loads(fetch('https://gamma-api.polymarket.com/events?'+query))
        for event in page:
            match = re.fullmatch(r'(highest|lowest)-temperature-in-(.+?)-on-([a-z]+-\d+-\d{4})', event['slug'])
            if not match:
                records.append(dict(other=event['slug']))
                continue
            date = dt.datetime.strptime(match[3], '%B-%d-%Y').date().isoformat()
            markets = []
            for market in event['markets']:
                yes = json.loads(market['outcomes']).index('Yes')
                markets.append(dict(condition=market['conditionId'], yes=json.loads(market['clobTokenIds'])[yes],no=json.loads(market['clobTokenIds'])[1-yes], band=market['groupItemTitle'], created=market['createdAt'], closed=market.get('closedTime'), settled=bool(market.get('closed') and (market.get('resolutionStatus') or market.get('umaResolutionStatus') or '').lower() in ('resolved','finalized')), result=json.loads(market['outcomePrices'])[yes]))
            records.append(dict(slug=event['slug'], day=date, event_date=event.get('eventDate'), city=match[2], kind=match[1], markets=markets, closed=event['closed']))
        if len(page)<100:
            break
        offset += len(page)
    dest.write_text(json.dumps(records), encoding='utf-8')


def inventory():
    events = {}
    for path in sorted(ROOT.glob('gamma-*.json')):
        for event in json.loads(path.read_text(encoding='utf-8')):
            if 'slug' in event and START.isoformat() <= event['day'] <= END.isoformat():
                events[event['slug']] = event
    return list(events.values())


def resolved(event):
    return bool(event['closed'] and all(m['settled'] and m['result'] in ('0','1') for m in event['markets']) and sum(m['result']=='1' for m in event['markets'])==1)


if __name__=='__main__':
    with futures.ThreadPoolExecutor(10) as pool:
        list(pool.map(day_events, [START+offset*ONE for offset in range(-1,(END-START).days+2)]))
    events=inventory()
    print(collections.Counter((e['kind'],resolved(e)) for e in events),sorted({e['city'] for e in events}),flush=True)
