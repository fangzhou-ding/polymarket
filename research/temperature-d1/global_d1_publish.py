import collections
import csv
import datetime as dt
import json
from decimal import Decimal
from global_d1_inventory import ROOT, inventory, resolved


def publish():
    summary=json.loads((ROOT/'summary.json').read_text(encoding='utf-8'))
    with (ROOT/'bands.csv').open(encoding='utf-8-sig') as source:bands=list(csv.DictReader(source))
    with (ROOT/'by-city.csv').open('w',encoding='utf-8-sig',newline='') as dest:
        writer=csv.writer(dest);writer.writerow(['market','city','bands','bands_with_snapshot','candidates','wins','fraction','total_first_cost','conditional_payout','mark_candidates','mark_wins'])
        for kind,city in sorted({(b['kind'],b['city']) for b in bands}):
            group=[b for b in bands if b['kind']==kind and b['city']==city];actual=[b for b in group if b['book_first_local']];mark=[b for b in group if b['mark_first_local']];win=sum(int(b['won']) for b in actual);cost=sum(Decimal(b['book_cost_100']) for b in actual);writer.writerow([kind,city,len(group),sum(int(b['book_seen']) for b in group),len(actual),win,win/len(actual) if actual else '',cost,100*win,len(mark),sum(int(b['won']) for b in mark)])
    with (ROOT/'winning-book-bands.csv').open('w',encoding='utf-8-sig',newline='') as dest:
        writer=csv.DictWriter(dest,fieldnames=['date','kind','city','band','condition_id','book_first_local','book_cost_100']);writer.writeheader()
        for band in bands:
            if band['won']=='1' and band['book_first_local']:writer.writerow({k:band[k] for k in writer.fieldnames})
    full=summary['kinds']['combined']['all'];fixed=summary['kinds']['combined']['fixed'];week=summary['kinds']['combined']['week'];hours=summary['hour_counts'];kinds=summary['kinds'];n=full['candidates'];w=full['winners'];cost=Decimal(full['total_first_snapshot_cost']);edge_n=full['edge_candidates'];edge_w=full['edge_winners']
    text=['# 全球气温市场：前一天 100 份 YES 总卖价低于 1 美元','',f"合约当地结算日：2026-10-11 至 2026-12-09，60 天。最后汇总：{dt.datetime.now().astimezone().isoformat(timespec='seconds')}。",f"Gamma 天气事件中找到 {summary['total_events']:,} 个符合标题的事件；{summary['settled_events']:,} 个已关闭且每档均已核实终局、每个事件唯一赢家。剩余 {len(summary['missing_settlement'])} 个不计入。",'', '## 全部回放到的完整盘口快照',f"小时分片：{hours['all']:,}/1,460；其中曾有完整 YES 盘口的温度档 {full['observed_bands']:,}/{kinds['combined']['bands']:,}。未见盘口不算未命中。",'','| 类型 | 已结算事件 | 全部档 | 观察到盘口的档 | 符合条件的档 | 结算 YES | 命中率 |','|---|---:|---:|---:|---:|---:|---:|']
    for key,label in [('highest','最高温'),('lowest','最低温'),('combined','合计')]:
        k=kinds[key];r=k['all'];text.append(f"| {label} | {k['events']:,} | {k['bands']:,} | {r['observed_bands']:,} | {r['candidates']:,} | {r['winners']} | {100*r['fraction']:.4f}% |")
    text+=['',f'中间档：{w-edge_w}/{n-edge_n:,}；两端开口档：{edge_w}/{edge_n:,}。',f'若每档一律按首次符合快照买齐 100 份并持有至结算：显示成本合计 ${cost:,.2f}，结算兑付 ${100*w:,.2f}，理论损益 ${100*w-cost:,.2f}。平均每档成本 ${cost/n:.4f}，需 {cost/n:.4f}% 的命中率才回本。未模拟实际订单、手续费、延迟和撤单。','','## 对照：一分钟历史价格，不是卖盘','| 类型 | 出现 0 < 价格 < 1¢ 的档 | 结算 YES | 命中率 |','|---|---:|---:|---:|']
    for key,label in [('highest','最高温'),('lowest','最低温'),('combined','合计')]:
        r=kinds[key]['marks'];text.append(f"| {label} | {r['candidates']:,} | {r['winners']} | {100*r['fraction']:.4f}% |")
    common=[b for b in bands if b['book_first_local'] and b['mark_first_local']];common_winners=sum(int(b['won']) for b in common)
    text+=['',f"两种定义都满足的档有 {len(common):,} 个，其中 {common_winners} 个命中。这两个口径不能互换，亦不能用一个除以另一个作为胜率。"]
    if hours.get('depth_dec08')==45:
        actual=kinds['combined']['dec08_depth'];possible=kinds['combined']['dec08_possible'];snap=kinds['combined']['dec08'];text+=['','## 单日逐笔核验：2026-12-08',f"79 个市场、869 档，前一天共覆盖 45 个 UTC 小时文件（跨城市时区）。完整快照有 {snap['candidates']} 档满足；加入逐笔卖档中单档就足够买 100 份的直接证据后，至少 {actual['candidates']} 档满足、其中 {actual['winners']} 个命中。",f"把所有快照、买卖一和增量变动中可能出现过 YES 卖价低于 1¢ 的档也纳入，上限为 {possible['candidates']} 档、里面有 {possible['winners']} 个最终赢家。上限不要求有足够数量、对时段边界从宽；它不是可成交数。"]
    text+=['','## 方法和边界','- 前一天按合约城市 IANA 时区的当地日历日 [00:00, 次日 00:00)，并与档位创建、关闭时间取交集；包括夏令时切换。','- 各档逐一检查（不依据最终温度或赢家筛选），按每一个完整 YES 快照卖价由低至高累加数量；只有深度满 100 且总成本严格小于 $1 才算。恰好 $1、无数量的卖一和历史图价均不算。','- 同一档一天多次触价只计一次。收益示例用首次观察到的合格快照，不用事后最低价。只使用发生、接收均在窗口内的数据。','- 完整快照不是每一条增量更新：快照之间短暂出现又撤掉的可买深度可能遗漏；遗漏可能改变分子和分母。归档还可能漏采。未进行实盘下单，不保证订单一定可按快照成交。','- 同城市各档互斥、城市之间可能相关。这里报告的是样本频率，不是下一档、下一天的保证概率。',f"- 作为抽查，60 天每天 09:00–10:00 UTC 的快照：{fixed['winners']}/{fixed['candidates']:,}；2026-12-02 至 2026-12-08 各市场前一整天快照：{week['winners']}/{week['candidates']:,}（{hours['week']}/189 个 UTC 小时）。",'', '## 输入与复核','- 事件、档位和结算：`https://gamma-api.polymarket.com/events`（天气标签 84；与最高温、最低温标签单独对照）。','- 分钟价格：`https://clob.polymarket.com/batch-prices-history`，`fidelity=1`，仅作对照。','- 深度：PendulumFlow v3.1 的 `weather` 小时分片，归档说明 `https://archive.pendulumflow.com/preview/v3.1/`。按分片清单和 Parquet 行组读取；只在标记镜像时重建互补的 YES 快照，并按对应时间差校正。','- `bands.csv` 是全量逐档明细；`by-city.csv` 是按城市和最高/最低温分类的明细；`winning-book-bands.csv` 只列出真正观察到低价卖盘并最终结算 YES 的档位；`summary.json` 为机器可读汇总。']
    (ROOT/'report.md').write_text('\n'.join(text)+'\n',encoding='utf-8')


if __name__=='__main__':publish()
