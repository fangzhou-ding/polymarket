import collections
import csv
import datetime as dt
import gzip
import json
from decimal import Decimal
from pathlib import Path
from zoneinfo import ZoneInfo

from global_d1_books import BOOKS,ROOT,ZONES,index_markets
from global_d1_inventory import inventory,resolved


def read(path):return json.loads(gzip.decompress(path.read_bytes()))


def local_time(ms,city):
    if ms is None:return ''
    return dt.datetime.fromtimestamp(ms/1000,ZoneInfo(ZONES[city])).isoformat(timespec='milliseconds')


def report():
    indices,details=index_markets();events=inventory();marks={};seen={'fixed':set(),'dec08':set(),'week':set(),'all':set()};signals={'fixed':{},'dec08':{},'week':{},'all':{}};hourcounts=collections.Counter();depth={};possible=set();depthseen=set()
    for path in (ROOT/'marks').glob('*.gz'):
        records=read(path);assert not records.keys()&marks.keys();marks.update(records)
    for path in BOOKS.glob('*.json.gz'):
        date=dt.datetime.strptime(path.name[:13],'%Y-%m-%dT%H').replace(tzinfo=dt.timezone.utc);data=read(path);is_fixed=date.hour==9 and '2026-10-10'<=date.date().isoformat()<='2026-12-08'
        for label,predicate in [('all',lambda cid:True),('fixed',lambda cid:is_fixed),('dec08',lambda cid:details[cid][2]=='2026-12-08'),('week',lambda cid:'2026-12-02'<=details[cid][2]<='2026-12-08')]:
            if label=='all':hourcounts[label]+=1
            if label=='fixed' and is_fixed:hourcounts[label]+=1
            elif label=='dec08' and any(details[entry[0]][2]=='2026-12-08' for entry in indices[int(date.timestamp()/3600)].values()):hourcounts[label]+=1
            elif label=='week' and any('2026-12-02'<=details[entry[0]][2]<='2026-12-08' for entry in indices[int(date.timestamp()/3600)].values()):hourcounts[label]+=1
            seen[label].update(cid for cid in data['observed'] if predicate(cid))
            for cid,entry in data['matches'].items():
                if predicate(cid) and (cid not in signals[label] or entry[0]<signals[label][cid][0]):signals[label][cid]=entry
    for path in (ROOT/'depth-dec08').glob('*.json.gz'):
        data=read(path);hourcounts['depth_dec08']+=1;possible.update(data['possible']);depthseen.update(data['seen'])
        for cid,entry in data['confirmed'].items():
            if cid not in depth or entry[0]<depth[cid][0]:depth[cid]=entry
    sales=signals['dec08'].copy()
    for cid,entry in depth.items():
        if cid not in sales or entry[0]<sales[cid][0]:sales[cid]=[*entry,0]
    eligible={e['slug'] for e in events if resolved(e)}
    summary=dict(city_count=len({e['city'] for e in events}),hour_counts=dict(hourcounts),total_events=len(events),settled_events=len(eligible),missing_settlement=[e['slug'] for e in events if not resolved(e)],kinds={})
    out=ROOT/'bands.csv'
    with out.open('w',encoding='utf-8-sig',newline='') as dest:
        writer=csv.writer(dest);writer.writerow('kind city date band condition_id won mark_points mark_low mark_first_local mark_first_price fixed_seen fixed_first_local fixed_cost_100 dec08_seen dec08_book_first_local dec08_book_cost_100 dec08_depth_certificate_local dec08_depth_certificate_cost_upper_100 dec08_observed_possible week_book_seen week_book_first_local week_book_cost_100 book_seen book_first_local book_cost_100'.split())
        for cid,(kind,city,day,band,won,begin,end) in sorted(details.items(),key=lambda pair:(pair[1][2],pair[1][0],pair[1][1],pair[0])):
            points,low,first,price=marks.get(cid,(None,None,None,None));fixed=signals['fixed'].get(cid,[None,None]);focus=signals['dec08'].get(cid,[None,None]);week=signals['week'].get(cid,[None,None]);full=signals['all'].get(cid,[None,None]);certificate=sales.get(cid,[None,None]);writer.writerow([kind,city,day,band,cid,won,points,low,local_time(first*1000 if first is not None else None,city),price,int(cid in seen['fixed']),local_time(fixed[0],city),fixed[1],int(cid in seen['dec08']) if day=='2026-12-08' else '',local_time(focus[0],city),focus[1],local_time(certificate[0],city),certificate[1],int(cid in possible or cid in sales) if day=='2026-12-08' else '',int(cid in seen['week']) if '2026-12-02'<=day<='2026-12-08' else '',local_time(week[0],city),week[1],int(cid in seen['all']),local_time(full[0],city),full[1]])
    for kind in ('highest','lowest','combined'):
        filt=lambda cid:kind=='combined' or details[cid][0]==kind
        ev=[e for e in events if (kind=='combined' or e['kind']==kind) and resolved(e)]
        row=dict(cities=len({e['city'] for e in ev}),events=len(ev),bands=sum(filt(cid) for cid in details),focus_events=sum(e['day']=='2026-12-08' for e in ev),focus_bands=sum(filt(cid) and item[2]=='2026-12-08' for cid,item in details.items()))
        row['week_events']=sum('2026-12-02'<=e['day']<='2026-12-08' for e in ev);row['week_bands']=sum(filt(cid) and '2026-12-02'<=item[2]<='2026-12-08' for cid,item in details.items())
        for label,observed,qualified in [('marks',{cid for cid,x in marks.items() if x[0]}, {cid:x for cid,x in marks.items() if x[2] is not None}),('all',seen['all'],signals['all']),('fixed',seen['fixed'],signals['fixed']),('week',seen['week'],signals['week']),('dec08',seen['dec08'],signals['dec08']),('dec08_depth',depthseen|seen['dec08'],sales),('dec08_possible',depthseen|seen['dec08'],dict.fromkeys(possible|sales.keys()))]:
            hits={cid for cid in qualified if filt(cid)};won={cid for cid in hits if details[cid][4]=='1'};observed={cid for cid in observed if filt(cid)};item=dict(observed_bands=len(observed),candidates=len(hits),winners=len(won),fraction=len(won)/len(hits) if hits else None)
            if label in ('all','fixed','dec08','week') and hits:
                cost=sum(Decimal(qualified[cid][1]) for cid in hits);edge=lambda cid:details[cid][3].lower().endswith(('or below','or higher','or lower','or above'));item.update(total_first_snapshot_cost=str(cost),avg_first_snapshot_cost=str(cost/len(hits)),redemption=100*len(won),theoretical_pnl=str(100*len(won)-cost),edge_candidates=sum(edge(cid) for cid in hits),edge_winners=sum(edge(cid) for cid in won),winner_examples=[(*details[cid][:4],local_time(qualified[cid][0],details[cid][1]),qualified[cid][1]) for cid in sorted(won)][:3]);
            row[label]=item
        summary['kinds'][kind]=row
    leads_path=ROOT.parent/'shanghai-d1-price-leads.csv';legacy={(r['day'],r['band']):r for r in csv.DictReader(leads_path.open(encoding='utf-8-sig'))};pairs=[(legacy[(item[2],item[3])],marks[cid]) for cid,item in details.items() if item[0]=='highest' and item[1]=='shanghai' and (item[2],item[3]) in legacy and cid in marks];summary['shanghai_check']=dict(compared=len(pairs),threshold_disagreements=sum((Decimal(r['low_mark'])<Decimal('.01'))!=(v[2] is not None) for r,v in pairs if r['low_mark']),signal_count=sum(v[2] is not None for r,v in pairs));summary['processed_marks']=len(marks)
    (ROOT/'summary.json').write_text(json.dumps(summary,ensure_ascii=False,indent=2),encoding='utf-8');print(json.dumps(summary,ensure_ascii=True))


if __name__=='__main__':report()
