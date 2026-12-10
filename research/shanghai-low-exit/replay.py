"""Offline fixed-time replay. Prints dollar equivalents using per-fill taker fees."""
import datetime as dt
import gzip
import json
import math
import random
import re
import statistics
from decimal import Decimal as D
from pathlib import Path

HERE = Path(__file__).resolve().parent
SH = dt.timezone(dt.timedelta(hours=8))
CAP = D("0.10")
PART = D("0.25")


def load(name):
    return json.loads(gzip.decompress((HERE / (name + ".json.gz")).read_bytes()))


def bounds(band):
    degree = int(re.match(r"-?\d+", band)[0])
    return (-math.inf if "below" in band else degree-.5, math.inf if "higher" in band else degree+.5)


def probability(band, forecast, sigma=2.0):
    normal = statistics.NormalDist(forecast, sigma)
    lo, hi = bounds(band)
    return normal.cdf(hi) - normal.cdf(lo)


def sweep(levels, quantity, rate, buying, participation=PART):
    filled = cash = fee = D(0)
    for p, size in sorted([(D(p), D(s)) for p,s in levels], reverse=not buying):
        if buying and p > CAP:
            break
        take = min(quantity-filled, (participation*size).to_integral_value(rounding="ROUND_FLOOR"))
        filled += take
        cash += take*p
        fee += take*rate*p*(1-p)
        if filled == quantity:
            break
    return filled, cash, fee


def replay(days, low, use_weather, participation=PART):
    trades = []
    for d in days:
        forecast = min(d["forecast"]["hourly_utc"].values())
        for m in d["markets"]:
            token = m["yes"]
            asks = d["entry"]["books"].get(token, {}).get("asks", [])
            if not asks or not low <= min(D(p) for p,s in asks) <= CAP:
                continue
            rate = D(str(m["rate"]))
            qty, cost, buy_fee = sweep(asks, D(100), rate, True, participation)
            if qty < D(str(m["minimum"])) or cost < 1:
                continue
            paid = cost+buy_fee
            prob = probability(m["band"], forecast)
            if use_weather and prob < float(paid/qty)+.03:
                continue
            book = d["exit"]["books"].get(token)
            sold, cash, sell_fee = sweep((book or {}).get("bids", []), qty, rate, False, participation)
            if sold < D(str(m["minimum"])):
                sold = cash = sell_fee = D(0)
            received = cash-sell_fee
            trades.append(dict(day=d["day"],band=m["band"],qty=qty,sold=sold,cost=paid,received=received,
                               realized=received-paid*sold/qty,flat=sold==qty,seen=book is not None,
                               residual_value=(qty-sold)*m["winner"],hold=qty*m["winner"]-paid,
                               winner=m["winner"],forecast=forecast,prob=prob))
    return trades


def summarize(trades):
    total = lambda k:sum((t[k] for t in trades),D(0))
    low = total("received")-total("cost")
    return dict(entries=len(trades),days=len({t['day'] for t in trades}), full=sum(t["flat"] for t in trades),
                partial=sum(0<t["sold"]<t["qty"] for t in trades),missing=sum(not t["seen"] for t in trades),
                bought=total("qty"),sold=total("sold"),paid=total("cost"),cash_back=total("received"),
                realized=total("realized"),cash_floor=low,exit_and_settle=low+total("residual_value"),all_hold=total("hold"))


def marks(days):
    for lo in (.08, 0):
        for met in (False, True):
            moves = []
            entries = 0
            for d in days:
                pred = min(d["gfs"]["hourly_utc"].values())
                for m in d["markets"]:
                    if not m["entry"]:
                        continue
                    price = m["entry"][1]
                    if price <= 0 or not lo <= price <= .1 or (met and probability(m["band"], pred) < price+.03):
                        continue
                    entries += 1
                    if m["exit"]:
                        moves.append((d["day"],m["exit"][1]-price,m["winner"]))
            changes = [change for _,change,_ in moves]
            print("marks",lo,met,"entry/paired/days/up/median/mean/loser-up",
                  entries,len(moves),len({day for day,_,_ in moves}),sum(c>0 for c in changes),
                  statistics.median(changes) if changes else None, statistics.mean(changes) if changes else None,
                  sum(c>0 and not won for _,c,won in moves))
            if lo == .08 and moves:
                day_values = {d["day"]:[] for d in days}
                for day,change,_ in moves:
                    day_values[day].append(change)
                units = [(sum(v),len(v)) for v in day_values.values()]
                rng = random.Random(74211)
                estimates = []
                for _ in range(4000):
                    boot = rng.choices(units,k=len(units))
                    count = sum(n for _,n in boot)
                    if count:
                        estimates.append(sum(v for v,_ in boot)/count)
                estimates.sort()
                ci = [estimates[int(p*(len(estimates)-1))] for p in (.025,.975)]
                print("day-bootstrap mean CI (nominal)",ci)


def brier(days):
    model, market = [], []
    for day in days:
        bands = day["markets"]
        if not all(m["entry"] for m in bands):
            continue
        norm = sum(m["entry"][1] for m in bands)
        if norm <= 0:
            continue
        fc = min(day["gfs"]["hourly_utc"].values())
        model.append(sum((probability(m["band"],fc)-m["winner"])**2 for m in bands))
        market.append(sum((m["entry"][1]/norm-m["winner"])**2 for m in bands))
    if model:
        print("multiclass Brier: days/GFS/normalized market",len(model),statistics.mean(model),statistics.mean(market))


def exit_hours(days):
    for hour in (6,8,12,18):
        changes = []
        for day in days:
            for m in day["markets"]:
                close = m["exit"] if hour==8 else m["other_exits"][str(hour)]
                if m["entry"] and close and .08<=m["entry"][1]<=.10:
                    changes.append(close[1]-m["entry"][1])
        print("exit-hour/paired/up/median/mean",hour,len(changes),sum(x>0 for x in changes),
              statistics.median(changes) if changes else None,statistics.mean(changes) if changes else None)


def station_audit(days, station):
    errors, later_cooling, agrees = [], [], []
    for d, wx in zip(days, station, strict=True):
        assert d["day"] == wx["day"]
        cutoff = dt.datetime.fromisoformat(d["day"]+"T08:00:00+08:00")
        reports = wx["reports"]
        # Archive-final text for label auditing. 08:00 only includes reports already received by AWC.
        early = [r["temp"] for r in reports if r["received"] and dt.datetime.fromisoformat(r["received"].replace("Z","+00:00")) <= cutoff]
        low = min(r["temp"] for r in reports)
        forecast = min(d["forecast"]["hourly_utc"].values())
        errors.append(forecast-low)
        if early:
            later_cooling.append(low<min(early))
        won = next(m for m in d["markets"] if m["winner"])
        a,b = bounds(won["band"])
        agrees.append(a<=low<b)
    print("weather days/bias/MAE/cooler-than-known-at-08/eligible/station-agrees",
          len(errors), statistics.mean(errors), statistics.mean(map(abs,errors)),sum(later_cooling),len(later_cooling),sum(agrees))


def rolling_weather(history, extra, first_day):
    # Only labels up to D-2 can enter a D-1 evening calibration.
    by_day = {d["day"]:d for d in history}
    residuals = {}
    scores = {}
    for d in extra:
        day = dt.date.fromisoformat(d["day"])
        hist = by_day[d["day"]]
        gfs = min(hist["gfs"]["hourly_utc"].values())
        ifs = min(d["ecmwf"]["hourly_utc"].values())
        blend = (gfs+ifs)/2
        actual = min(r["temp"] for r in d["station"]["reports"])
        train = [v for date,v in sorted(residuals.items()) if 2<=(day-date).days<=15]
        residuals[day] = actual-blend
        if d["day"] < first_day:
            continue
        assert len(train)==14
        corrected = blend+statistics.mean(train)
        models = [("GFS",gfs,2),("ECMWF",ifs,2),("blend-corrected",corrected,max(1,statistics.stdev(train)))]
        for name, forecast, sigma in models:
            score=sum((probability(m["band"],forecast,sigma)-m["winner"])**2 for m in hist["markets"])
            scores.setdefault(name,[]).append((abs(forecast-actual),score))
    for name, values in scores.items():
        print("rolling MAE/Brier",name,*(round(statistics.mean(col),5) for col in zip(*values)))


if __name__ == "__main__":
    days=load("sample")
    print("book-coverage",sum(len(d["markets"]) for d in days), *(sum(len(d[k]["books"]) for d in days) for k in ("entry","exit")))
    for low in (D(".08"),D("0")):
        for weather in (False,True):
            trades = replay(days,low,weather)
            print("depth",low,weather,{k:round(v,4) if isinstance(v,D) else v for k,v in summarize(trades).items()})
            if low>0 and not weather:
                for t in trades:
                    print("trade",{k:round(v,4) if isinstance(v,D) else v for k,v in t.items()})
    station_audit(days,load("station"))
    history = load("marks")
    marks(history)
    exit_hours(history)
    brier(history)
    brier([d for d in history if d["day"]>=days[0]["day"]])
    rolling_weather(history,load("comparison"),days[0]["day"])
    for rate in (D(".10"), D(".25"), D(".50")):
        t = summarize(replay(days, D(".08"), True, rate))
        print("participation",rate, {k:round(t[k],3) for k in ("entries","bought","sold","cash_floor","exit_and_settle")})
