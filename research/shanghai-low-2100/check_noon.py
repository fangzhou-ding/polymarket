import concurrent.futures
import urllib.parse
import xml.etree.ElementTree as ET
from collect_audit import DAY, inventory, get_part, read


def last_hour(day):
    # Shanghai next-day 23:00 = next-day 15:00 UTC = lead 27 from 12 UTC.
    date=(day-DAY).strftime("%Y%m%d")
    key=f"gfs.{date}/12/atmos/gfs.t12z.pgrb2.0p25.f027"
    url="https://noaa-gfs-bdp-pds.s3.amazonaws.com/?"+urllib.parse.urlencode({"list-type":2,"prefix":key,"max-keys":1})
    record=ET.fromstring(read(url)).find("{*}Contents")
    if record is None:
        return dict(url=url,last_modified=None)
    assert record.findtext("{*}Key")==key
    return dict(url=url,last_modified=record.findtext("{*}LastModified"))


if __name__=="__main__":
    def one(day):
        get_part(day,"12check",last_hour,(day,))
    with concurrent.futures.ThreadPoolExecutor(6) as pool:
        list(pool.map(one,sorted(inventory())))
