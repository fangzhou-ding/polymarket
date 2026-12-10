"""Fixed-clock historical prices for the wider sample. These prices have no depth."""
import concurrent.futures
import datetime as dt
import gzip
import json
import time
import urllib.request
import zipfile
from collect import DAY, HERE, SH, weather


def pair(event):
    day = dt.date.fromisoformat(event["day"])
    entry = int(dt.datetime.combine(day-DAY, dt.time(20), SH).timestamp())
    exit_at = entry + 12*3600
    url = "https://clob.polymarket.com/batch-prices-history"
    body = dict(markets=[m["yes"] for m in event["markets"]], start_ts=entry-300, end_ts=exit_at+10*3600, fidelity=1)
    req = urllib.request.Request(url, data=json.dumps(body).encode(), headers={"Content-Type":"application/json","User-Agent":"temperature-market-research"})
    for i in range(4):
        try:
            with urllib.request.urlopen(req, timeout=25) as response:
                history = json.load(response)["history"]
            break
        except OSError:
            if i == 3:
                raise
            time.sleep(2**i)
    fc = weather(day)
    out = []
    for m in event["markets"]:
        points = history.get(m["yes"], [])
        def last(stamp):
            hits = [(x["t"], x["p"]) for x in points if stamp-300 <= x["t"] <= stamp and 0 <= x["p"] <= 1]
            return max(hits, default=None)
        other_exits = {str(hour):last(exit_at+(hour-8)*3600) for hour in (6,12,18)}
        out.append(dict(band=m["band"], yes=m["yes"], entry=last(entry), exit=last(exit_at),
                        other_exits=other_exits,winner=int(m["result"])))
    return dict(day=str(day), event=event["slug"], gfs=fc, markets=out)


if __name__ == "__main__":
    archive = HERE.parent / "temperature-d1/global-d1-60d/evidence.zip"
    events = {}
    with zipfile.ZipFile(archive) as z:
        for n in z.namelist():
            if n.startswith("gamma-") and n.endswith(".json"):
                for e in json.loads(z.read(n)):
                    if e.get("city") == "shanghai" and e["kind"] == "lowest" and "2026-10-11" <= e["day"] <= "2026-12-09":
                        events[e["day"]] = e
    assert len(events) == 60
    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
        data = list(pool.map(pair, (events[k] for k in sorted(events))))
    (HERE/"marks.json.gz").write_bytes(gzip.compress(json.dumps(data).encode(), mtime=0))
    print(len(data),sum(len(d["markets"]) for d in data))
