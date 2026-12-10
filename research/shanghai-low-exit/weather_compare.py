"""Collect same-cycle ECMWF forecasts and prior METAR observations for a rolling comparison."""
import concurrent.futures
import gzip
import json
from collect import START, END, HERE, DAY, weather
from station import station


if __name__ == "__main__":
    first = START-15*DAY
    days = [first+i*DAY for i in range((END-first).days+1)]
    known = {d["day"]:d for d in json.loads(gzip.decompress((HERE/"station.json.gz").read_bytes()))}
    def collect(day):
        return dict(day=str(day), ecmwf=weather(day,"ecmwf_ifs025"), station=known.get(str(day)) or station(day))
    with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
        result = list(pool.map(collect, days))
    (HERE/"comparison.json.gz").write_bytes(gzip.compress(json.dumps(result).encode(),mtime=0))
    print(len(result))
