"""Collect two predetermined Shanghai book windows and the prior day's 00Z GFS run."""
import concurrent.futures
import datetime as dt
import gzip
import hashlib
import json
import sys
import time
import urllib.parse
import urllib.request
from pathlib import Path

import pyarrow as pa
import pyarrow.compute as pc
import pyarrow.parquet as pq

HERE = Path(__file__).resolve().parent
CACHE = HERE.parents[1] / "reports" / "low-exit-quotes-v2"
UTC = dt.timezone.utc
SH = dt.timezone(dt.timedelta(hours=8))
DAY = dt.timedelta(days=1)
START = dt.date(2026, 11, 26)
END = dt.date(2026, 12, 9)


def get(url, headers=None):
    request = urllib.request.Request(url, headers={"User-Agent": "temperature-historical-research", **(headers or {})})
    for attempt in range(4):
        try:
            with urllib.request.urlopen(request, timeout=35) as response:
                return response.read()
        except OSError:
            if attempt == 3:
                raise
            time.sleep(2 ** attempt)


def weather(day, model="gfs_global"):
    run = (day - DAY).isoformat() + "T00:00"
    params = dict(latitude=31.146, longitude=121.8, hourly="temperature_2m", models=model,
                  run=run, forecast_days=3, timezone="GMT")
    url = "https://single-runs-api.open-meteo.com/v1/forecast?" + urllib.parse.urlencode(params)
    data = json.loads(get(url))
    hourly = data["hourly"]
    assert data["utc_offset_seconds"] == 0 and hourly["time"][0] == run
    temps = {stamp: value for stamp, value in zip(hourly["time"], hourly["temperature_2m"])
             if dt.datetime.fromisoformat(stamp).replace(tzinfo=UTC).astimezone(SH).date() == day}
    assert len(temps) == 24 and all(t is not None for t in temps.values())
    return dict(url=url, run_utc=run, hourly_utc=temps)


def milliseconds(value):
    return int(dt.datetime.fromisoformat(value.replace("Z", "+00:00")).timestamp() * 1000)


def window(start, markets, side):
    utc = start.astimezone(UTC)
    stamp = utc.strftime("%Y-%m-%dT%H")
    folder = f"https://dl.pendulumflow.com/v3.1/{utc:%Y-%m-%d/%H}/"
    manifest_url = folder + stamp + ".manifest.json"
    parts = [p for p in json.loads(get(manifest_url))["files"] if p.get("category") == "weather" and p["role"] == "lean"]
    assert parts
    tokens = {int(m["yes"]).to_bytes(32, "big"): m for m in markets}
    ids = pa.array(list(tokens), type=pa.binary())
    first = {}
    begin = int(start.timestamp() * 1000)
    for part in parts:
        url = folder + part["file"]
        size = part["size"]
        chunk = 4 * 1024 * 1024
        data = bytearray()
        for i in range(0, size, chunk):
            end = min(i + chunk, size)
            piece = get(url, {"Range": f"bytes={i}-{end-1}", "Accept-Encoding":"identity"})
            if len(piece) != end-i:
                raise ValueError(f"incomplete range {url}")
            data.extend(piece)
        if hashlib.sha256(data).hexdigest() != part["sha256"]:
            raise ValueError(f"checksum mismatch {url}")
        file = pq.ParquetFile(pa.BufferReader(data))
        for ix in range(file.num_row_groups):
            g = file.metadata.row_group(ix)
            stat = g.column(0).statistics
            kinds = [k for k in ("book", "price_change") if stat.min <= k <= stat.max]
            if not kinds:
                continue
            keys = file.read_row_group(ix, columns=["asset_id"], use_threads=False)["asset_id"]
            indices = pc.indices_nonzero(pc.is_in(keys, value_set=ids))
            if not len(indices):
                continue
            cols = ["event_type", "asset_id", "timestamp", "recv_lag_ms"]
            if "book" in kinds:
                cols.extend(["bids", "asks"])
            if "price_change" in kinds:
                cols.extend(["side", "price", "size", "best_ask", "best_bid"])
            rows = file.read_row_group(ix, columns=cols, use_threads=False).take(indices)
            for row in rows.to_pylist():
                market = tokens[row["asset_id"]]
                token = market["yes"]
                sent = int(round(row["timestamp"].timestamp()*1000))
                received = sent + row["recv_lag_ms"]
                if not (market["created"] <= sent and begin <= sent <= received < min(market["closed"], begin+900_000)):
                    continue
                if token in first and first[token]["received"] <= received:
                    continue
                if row["event_type"] == "price_change":
                    best = row["best_ask" if side == "asks" else "best_bid"]
                    if (row["side"] != ("SELL" if side == "asks" else "BUY")
                            or row["size"] is None or row["size"] <= 0 or row["price"] != best
                            or best is None or not 0 < best < 1):
                        continue
                    first[token] = dict(received=received, sent=sent, source="updated_best",
                                        **{side:[[str(best), str(row["size"])]]})
                    continue
                if row["event_type"] != "book":
                    continue
                def levels(side):
                    return [[str(l["price"]), str(l["size"])] for l in row[side] or [] if 0 < l["price"] < 1 and l["size"] > 0]
                first[token] = dict(received=received, sent=sent, source="book", **{side:levels(side)})
    return dict(start=start.isoformat(), manifest=manifest_url, books=first)


def collect(day):
    path = CACHE / f"{day}.json"
    if path.is_file():
        return json.loads(path.read_bytes())
    slug = f"lowest-temperature-in-shanghai-on-{day:%B}-{day.day}-{day.year}".lower()
    url = "https://gamma-api.polymarket.com/events/slug/" + slug
    event = json.loads(get(url))
    markets = []
    for m in event["markets"]:
        rule = m["description"]
        assert "ZSPD" in rule and "lowest temperature" in rule and "SPECI" in rule and "half rounded up" in rule
        yes = json.loads(m["outcomes"]).index("Yes")
        settle = json.loads(m["outcomePrices"])[yes]
        assert m["closed"] and settle in ("0","1") and (m.get("resolutionStatus") or m["umaResolutionStatus"]).lower() in ("resolved","finalized")
        assert m["feesEnabled"] and m["feeSchedule"]["exponent"] == 1
        markets.append(dict(band=m["groupItemTitle"], yes=json.loads(m["clobTokenIds"])[yes], winner=int(settle),
                            rate=m["feeSchedule"]["rate"], minimum=m["orderMinSize"], created=milliseconds(m["createdAt"]),
                            closed=milliseconds(m["closedTime"])))
    assert sum(m["winner"] for m in markets) == 1
    obj = dict(day=str(day), event=url, rule=event["markets"][0]["description"], markets=markets, forecast=weather(day),
               entry=window(dt.datetime.combine(day-DAY, dt.time(20), SH), markets, "asks"),
               exit=window(dt.datetime.combine(day, dt.time(8), SH), markets, "bids"))
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(obj), encoding="utf-8")
    tmp.replace(path)
    return obj


if __name__ == "__main__":
    CACHE.mkdir(parents=True, exist_ok=True)
    days = [START+i*DAY for i in range((END-START).days+1)]
    with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
        jobs = {pool.submit(collect, day): day for day in days}
        for job in concurrent.futures.as_completed(jobs):
            try:
                x = job.result()
                print(x["day"], len(x["entry"]["books"]), len(x["exit"]["books"]), flush=True)
            except Exception as e:
                print(jobs[job], repr(e), file=sys.stderr, flush=True)
        result = sorted((job.result() for job in jobs), key=lambda x:x["day"])
    (HERE / "sample.json.gz").write_bytes(gzip.compress(json.dumps(result, separators=(",", ":")).encode(), mtime=0))
