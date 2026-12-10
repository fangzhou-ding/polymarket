"""Freeze as-of predictions, then join independently validated settlement labels."""
import argparse
import datetime as dt
import hashlib
import json
import sys
import zipfile
from pathlib import Path
from collect_audit import ROOT, DAY, SH, UTC, stamp, inventory
sys.path.insert(0, str(ROOT.parent / "shanghai-low-exit"))
from replay import bounds, probability


def read(inputs, day, kind):
    return json.loads((inputs / f"{day}-{kind}.json").read_bytes())


def select(scores):
    if len(scores)<3 or any(p is None for p in scores.values()):
        return []
    ordered=sorted(scores,key=lambda b:(-round(scores[b],12),bounds(b)[0]))
    return [[b,scores[b]] for b in ordered[:3]]


def prediction(day, e, inputs):
    cut=dt.datetime.combine(day-DAY,dt.time(21),SH)
    late=read(inputs,day,"12check")["last_modified"]
    if late is None or stamp(late) <= cut:
        raise ValueError(f"Check 12 UTC availability for {day}")
    if e.get("closedTime") and stamp(e["closedTime"])<=cut:
        return dict(reason="截止前事件已关闭")
    bands={}
    for m in e["markets"]:
        if m.get("closedTime") and stamp(m["closedTime"])<=cut:
            continue
        if not m.get("acceptingOrdersTimestamp") or any(stamp(m[k])>cut for k in ("acceptingOrdersTimestamp","createdAt","startDate")):
            continue
        bands[m["groupItemTitle"]]=json.loads(m["clobTokenIds"])[json.loads(m["outcomes"]).index("Yes")]
    p={"cutoff":cut.isoformat()}
    for key in ("00","06"):
        raw=read(inputs,day,key)
        expected_run=dt.datetime.combine(day-DAY,dt.time(int(key)),UTC)
        if stamp(raw["run"]) != expected_run:
            raise ValueError(f"Wrong forecast run for {day} {key} UTC")
        temps=raw.get("temps",[])
        p[key]=[]
        if len(temps)==24 and None not in temps:
            if len(raw["files"]) != 24 or not all(raw["files"]):
                raise ValueError(f"Incomplete publication timestamps for {day} {key} UTC")
            published=max(stamp(x) for x in raw["files"])
            if published > cut:
                raise ValueError(f"Forecast file after cutoff for {day} {key} UTC")
            p[key]=select({b:probability(b,min(temps)) for b in bands})
            p[key+"_published"]=published.isoformat()
    p["12_last_file"]=late
    quotes=read(inputs,day,"market")["values"]
    point={b:quotes.get(token) for b,token in bands.items()}
    if any(not (cut.timestamp()-300 <= pt[0] <= cut.timestamp() and 0 <= pt[1] <= 1)
           for pt in point.values() if pt is not None):
        raise ValueError(f"Market reference price outside the eligible window or range for {day}")
    p["market"]=select({b:(pt[1] if pt else None) for b,pt in point.items()})
    return p


def settlement(e):
    hits=[]
    for m in e["markets"]:
        status=(m.get("resolutionStatus") or m.get("umaResolutionStatus") or "").lower()
        ix=json.loads(m["outcomes"]).index("Yes")
        px=json.loads(m["outcomePrices"])[ix]
        if not m["closed"] or status not in ("resolved","finalized") or px not in ("0","1"):
            return None
        if px=="1":
            hits.append(m["groupItemTitle"])
    return hits[0] if len(hits)==1 else None


def main(input_dir=None, output=ROOT):
    events=inventory()
    with zipfile.ZipFile(ROOT/"evidence.zip") as archive:
        inputs=input_dir if input_dir is not None else zipfile.Path(archive, "inputs/")
        predictions={str(d):prediction(d,e,inputs) for d,e in sorted(events.items())}
    output.mkdir(parents=True, exist_ok=True)
    path=output/"locked-predictions.json"
    path.write_text(json.dumps(predictions,ensure_ascii=False,indent=1)+"\n",encoding="utf8",newline="\n")
    frozen=json.loads(path.read_bytes())
    score={}
    lines=[]
    missing=[]
    for ds,p in frozen.items():
        e=events[dt.date.fromisoformat(ds)]
        won=settlement(e)
        note=p.get("reason") or ("子合约未全部终结为 0/1" if won is None else "")
        record={}
        values=[]
        for key in ("06","market","00"):
            top=p.get(key,[])
            selected=[b for b,v in top]
            if not note and top:
                record[key]=int(won in selected)
            values.append("、".join(f"{b} ({v*100:.1f}%)" for b,v in top) or "—")
        score[ds]=record
        if note or len(record)<3:
            missing.append((ds,note or "缺少 "+"/".join(k for k in ("06","market","00") if k not in record)))
        result=lambda key:("✓" if record[key] else "×") if key in record else "—"
        lines.append(f"| {ds} | {values[0]} | {values[1]} | {won or '—'} | {result('06')} / {result('market')} | {values[2]} | {result('00')} |")
    def count(key,dates):
        x=[score[d][key] for d in dates if key in score[d]]
        return f"{sum(x)} / {len(x)}（{100*sum(x)/len(x):.1f}%），未中 {len(x)-sum(x)}" if x else "—"
    table=[]
    def group(name,dates):
        table.append("| "+" | ".join([name]+[count(k,dates) for k in ("06","market","00")])+" |")
    group("全历史",score)
    group("三种排名均可核实",sorted(d for d,r in score.items() if len(r)==3))
    group("原报告的 60 天",sorted(d for d in score if d>="2026-10-11"))
    for month in sorted({d[:7] for d in score}):
        group(month,[d for d in score if d.startswith(month)])
    report=["# 上海最低温 · 前一晚 21:00 前三档命中率","",
            "每个目标日只计一次。先冻结预测及所用来源时点，再比对唯一最终获胜的 YES 档。结算日为 2026-04-15 至 2026-12-09。","",
            "| 样本 | 06 UTC 起报 GFS | 21:00 市场报价 | 00 UTC 起报 GFS（原模型口径） |","|---|---|---|---|",*table,"",
            "沿用此前模型，取浦东机场坐标附近 GFS 目标日 24 小时的最低预报值，按固定标准差 2°C 计算全部合约档位概率。两端开放档按完整尾部积分。并列时取较低温档。没有用目标日的实测值、结算或未来价格选档。","",
            "00、06、12 UTC 分别对应北京时间前一日 08:00、14:00、20:00 起报。对 00 和 06 UTC 的可用温度输入，逐一核对同批次 NOAA 0.25° 产品的 24 个预报文件发布时间。12 UTC 批次覆盖目标日 23:00 的文件在全部 233 天均晚于决策截止。温度值来自 Open-Meteo 的 GFS 指定起报归档。NOAA 时间戳仅作同批次发布旁证，Open-Meteo 的逐时上线时间与本机当晚接收时间均未留存。","",
            "市场前三取北京时间 20:55–21:00 每个候选 YES 档的最后一条 CLOB 历史参考价，由高到低选三档，任一候选档缺价则该日市场排名不计分。表中价格用百分数表示。命中率衡量三个档是否包含结算赢家，交易盈亏还取决于三档实际成交成本、份数和手续费。","",
            "序列 11533 的公开事件按事件编号与日期核对。保留已结算的归档名称事件；用建档、开放接单、关闭时间检查当时档位。排名概率四舍五入仅供表内显示。","",
            "## 覆盖缺口","",
            "Gamma 快照共 236 个事件，12 月 10–12 日超出统计期，剩余 233 个合约日。4 月 16–21 日未查到该序列合约。5 月 19–21 日部分档位缺少窗口内参考价。6 月 12 日的 00 UTC 气温全空，06 UTC 批次在 Open-Meteo 归档缺失。各组分母仅计能独立评分的日期。","",
            *[f"- {d} {s}" for d,s in missing],"",
            "## 每日冻结的前三档及最终赢家","",
            "| 结算日 | 气象前三档（06 UTC） | 市场前三档 | 赢家 | 气象 / 市场命中 | 气象前三档（00 UTC） | 00 UTC 命中 |","|---|---|---|---|---|---|---|",*lines,"",
            "## 核验入口","",
            "[上海最低温市场系列](https://gamma-api.polymarket.com/series/11533) · [指定起报版本](https://open-meteo.com/en/docs/single-runs-api) · [NOAA GFS 原始档案](https://registry.opendata.aws/noaa-gfs-bdp-pds/)","",
            f"冻结文件 SHA-256 为 `{hashlib.sha256(path.read_bytes()).hexdigest()}`。逐日时间戳及查询参数见 [evidence.zip](evidence.zip) 内的 `inputs/`。[离线复算说明](README.md)"]
    (output/"report.md").write_text("\n".join(report)+"\n",encoding="utf8",newline="\n")
    print(*table,sep="\n")
    print("exclusions",missing)
    print("missing 12check archive",sum(p.get("12_last_file")==None and "reason" not in p for p in predictions.values()))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--inputs", type=Path, help="Read newly collected daily JSON instead of the archive.")
    parser.add_argument("--output", type=Path, default=ROOT, help="Directory for predictions and report.")
    args = parser.parse_args()
    main(args.inputs, args.output)
