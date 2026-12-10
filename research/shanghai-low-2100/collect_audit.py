"""Archive cutoff-time inputs independently of settlement labels, for the Shanghai daily low."""
import concurrent.futures
import datetime as dt
import json
from pathlib import Path
import tempfile
import threading
import time
import urllib.request
import urllib.error
import urllib.parse
import xml.etree.ElementTree as ET
import zipfile

ROOT = Path(__file__).resolve().parent
RAW = ROOT.parents[1] / "reports" / "shanghai-low-2100" / "inputs"
UTC = dt.timezone.utc
SH = dt.timezone(dt.timedelta(hours=8))
DAY = dt.timedelta(days=1)
LAST = dt.date(2026,12,9)
OPEN_METEO = threading.Semaphore(2)


def read(url, body=None):
    headers = {"User-Agent":"temperature-market-research", "Content-Type":"application/json"}
    req = urllib.request.Request(url, data=json.dumps(body).encode() if body else None, headers=headers)
    for i in range(3):
        try:
            with urllib.request.urlopen(req,timeout=24) as response:
                return response.read()
        except OSError:
            if i == 2: raise
            time.sleep(2**i)


def stamp(v):
    return dt.datetime.fromisoformat(v.replace("Z","+00:00"))


def inventory():
    events = {}
    with zipfile.ZipFile(ROOT / "evidence.zip") as archive:
        closed_ids = set()
        for offset in (0, 100, 200):
            page = json.loads(archive.read(f"gamma-{offset}.json"))
            closed_page = json.loads(archive.read(f"closed-{offset}.json"))
            closed_ids.update(event["id"] for event in closed_page)
            for event in page:
                if event["seriesSlug"] != "shanghai-daily-lowest-temperature":
                    raise ValueError(f"Unexpected series in event {event['id']}")
                day = dt.datetime.strptime(event["slug"].split("-on-")[-1], "%B-%d-%Y").date()
                if day <= LAST:
                    if day in events:
                        raise ValueError(f"Duplicate event on {day}")
                    events[day] = event
    if len(events) != 233 or {e["id"] for e in events.values()} != closed_ids:
        raise ValueError("Archived Gamma pages do not agree on the 233 historical events")
    return events


def fc(day,cycle,cut):
    run=dt.datetime.combine(day-DAY,dt.time(cycle),UTC)
    key=f"gfs.{run:%Y%m%d}/{cycle:02}/atmos/gfs.t{cycle:02}z.pgrb2.0p25.f"
    meta="https://noaa-gfs-bdp-pds.s3.amazonaws.com/?"+urllib.parse.urlencode({"list-type":2,"prefix":key,"max-keys":90})
    files={n.findtext("{*}Key"):n.findtext("{*}LastModified") for n in ET.fromstring(read(meta)).findall("{*}Contents")}
    day0=dt.datetime.combine(day,dt.time(),SH).astimezone(UTC)
    times=[day0+dt.timedelta(hours=i) for i in range(24)]
    hours=[int((t-run).total_seconds()//3600) for t in times]
    available=[files.get(key+f"{h:03}") for h in hours]
    entry=dict(run=run.isoformat(),noaa_index=meta,files=available)
    if any(t is None or stamp(t)>cut for t in available):
        return entry
    params=dict(latitude=31.146,longitude=121.8,hourly="temperature_2m",models="gfs_global",run=run.strftime("%Y-%m-%dT%H:%M"),forecast_days=3,timezone="GMT")
    url="https://single-runs-api.open-meteo.com/v1/forecast?"+urllib.parse.urlencode(params)
    try:
        with OPEN_METEO:
            data=json.loads(read(url))
    except urllib.error.HTTPError as error:
        if error.code != 400:
            raise
        reason=json.loads(error.read()).get("reason","")
        if "requested model run is not available" not in reason.lower():
            raise
        entry.update(url=url,unavailable=reason)
        return entry
    h=data["hourly"]
    assert h["time"][0]==params["run"] and data["utc_offset_seconds"]==0
    bytime=dict(zip(h["time"],h["temperature_2m"],strict=True))
    vals=[bytime.get(t.strftime("%Y-%m-%dT%H:%M")) for t in times]
    entry.update(url=url,temps=vals)
    return entry


def market(bands,cut):
    end=int(cut.timestamp())
    url="https://clob.polymarket.com/batch-prices-history"
    body=dict(markets=[t["token"] for t in bands],start_ts=end-310,end_ts=end,fidelity=1)
    data=json.loads(read(url,body))["history"]
    out={}
    for b in bands:
        points=[(x["t"],x["p"]) for x in data.get(b["token"],[]) if end-300<=x["t"]<=end and 0<=x["p"]<=1]
        out[b["token"]]=max(points, default=None)
    return dict(query=body,values=out)


def get_part(day, key, func, args):
    path=RAW/f"{day}-{key}.json"
    if path.exists():return
    data=func(*args)
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as output:
        output.write(json.dumps(data).encode("utf-8"))
    Path(output.name).replace(path)


def main():
    jobs={}
    with concurrent.futures.ThreadPoolExecutor(9) as pool:
        for day,event in sorted(inventory().items()):
            cut=dt.datetime.combine(day-DAY,dt.time(21),SH)
            bands=[]
            for m in event["markets"]:
                if not m.get("acceptingOrdersTimestamp") or stamp(m["acceptingOrdersTimestamp"])>cut or stamp(m["createdAt"])>cut:
                    continue
                yes=json.loads(m["outcomes"]).index("Yes")
                bands.append(dict(band=m["groupItemTitle"],token=json.loads(m["clobTokenIds"])[yes]))
            if len(bands)<3:continue
            for name,func,args in [("00",fc,(day,0,cut)),("06",fc,(day,6,cut)),("market",market,(bands,cut))]:
                jobs[pool.submit(get_part,day,name,func,args)]=(day,name)
        errs=0
        for i,job in enumerate(concurrent.futures.as_completed(jobs),1):
            try:job.result()
            except Exception as exc:
                errs+=1
                if errs<=8:print(jobs[job],repr(exc),flush=True)
            if i%100==0:print(i,"/",len(jobs),"errors",errs,flush=True)
        print("finished",len(jobs),"errors",errs,flush=True)
        if errs:
            raise SystemExit(1)


if __name__=="__main__":main()
