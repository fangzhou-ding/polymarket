"""Download routine Shanghai observations to audit forecast skill and overnight cooling."""
import concurrent.futures
import datetime as dt
import gzip
import json
import re
from collect import DAY, END, HERE, SH, START, UTC, get


def temperature(raw):
    remark = raw.partition(" RMK ")[2]
    t = re.search(r"\bT([01])(\d{3})[01]\d{3}\b", remark)
    if t:
        return int(t[2]) / (10 if t[1] == "0" else -10)
    t = re.search(r"(?:^| )(M?\d{2})/(?:M?\d{2}|//)?(?= |$)", raw)
    if t:
        return int(t[1].replace("M", "-"))


def station(day):
    url = f"https://aviationweather.gov/api/data/metar?ids=ZSPD&format=json&date={day}T18:00:00Z&hours=33"
    reports = []
    for r in json.loads(get(url)):
        obs = dt.datetime.fromtimestamp(r["obsTime"], UTC)
        raw = r["rawOb"]
        if r["icaoId"] != "ZSPD" or obs.astimezone(SH).date() != day or r.get("metarType") == "SPECI" or raw.startswith("SPECI "):
            continue
        temp = temperature(raw)
        if temp is not None:
            reports.append(dict(obs=obs.isoformat(), received=r.get("receiptTime"), raw=raw, temp=temp))
    assert reports
    return dict(day=str(day), source=url, reports=reports)


if __name__ == "__main__":
    days = [START+i*DAY for i in range((END-START).days+1)]
    with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
        data = list(pool.map(station, days))
    (HERE/"station.json.gz").write_bytes(gzip.compress(json.dumps(data).encode(), mtime=0))
    print(len(data), sum(len(d["reports"]) for d in data))
