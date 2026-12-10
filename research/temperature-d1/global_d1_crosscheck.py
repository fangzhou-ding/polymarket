import collections
import concurrent.futures as futures
import json
import urllib.parse
from global_d1_inventory import ROOT, START, END, ONE, fetch, inventory


def tag_page(item):
    tag,day=item
    args=dict(tag_id=tag,limit=100,order='id',ascending='true',end_date_min=day.isoformat()+'T00:00:00Z',end_date_max=(day+ONE).isoformat()+'T00:00:00Z')
    page=json.loads(fetch('https://gamma-api.polymarket.com/events?'+urllib.parse.urlencode(args)))
    return len(page),[e['slug'] for e in page if START.isoformat()<=(e.get('eventDate') or '')<=END.isoformat()]


if __name__=='__main__':
    events=inventory();summary={}
    with futures.ThreadPoolExecutor(6) as pool:
        for tag,kind in [('104596','highest'),('104597','lowest')]:
            found=set();pages=list(pool.map(tag_page,[(tag,START+delta*ONE) for delta in range(-1,(END-START).days+2)]));assert all(n<100 for n,slugs in pages);found.update(slug for n,slugs in pages for slug in slugs)
            expected={e['slug'] for e in events if e['kind']==kind};summary[kind]=dict(weather_slug_count=len(expected),tag_slug_count=len(found),tag_only=sorted(found-expected),weather_only=sorted(expected-found))
    (ROOT/'universe-check.json').write_text(json.dumps(summary,indent=2),encoding='utf-8');print(summary)
