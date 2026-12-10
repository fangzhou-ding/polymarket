# 全球气温市场 D−1 回放

结算日 2026-10-11 至 2026-12-09（含首尾）。目标是判断前一天按可见 YES 卖盘买满 100 份、总价严格低于 $1 的温度档，次日有多少最终结算 YES。包含全球最高温和最低温市场，不限两端档。

- `global-d1-60d/report.md`：主报告及口径。`global-d1-60d/bands.csv`：57,497 个已核实结算的档位，含首次符合快照的当地时间、100 份成本和最终结果。`book_seen=0` 表示未观察到完整快照，不是失败订单。
- `global-d1-60d/by-city.csv`、`global-d1-60d/winning-book-bands.csv`：各城市拆分和已命中档位。`global-d1-60d/summary.json`、`global-d1-60d/universe-check.json`：汇总和独立标签核对。
- `global-d1-60d/evidence.zip`：全部本次回放保留的中间结果（62 份按日期查询的 Gamma 市场清单、1,460 份逐小时快照信号与观测名单、3,343 批逐合约分钟价统计，以及 45 个小时的 12 月 8 日逐笔复核）。不包含完整的第三方原始行情流；脚本可从公开源重新取数。
- `SHA256SUMS`：报告、CSV、证据包及用于交叉检查的上海历史数据的 SHA-256。复核只需要公开数据，不需要私钥或交易账户。

## 离线复算

在本目录使用 Python 3.11。以下示例使用 Windows PowerShell；先安装依赖，再解包，随后两步均不访问网络。

```powershell
py -3.11 -m pip install -r requirements.txt
py -3.11 -m zipfile -e global-d1-60d/evidence.zip global-d1-60d
py -3.11 global_d1_report.py
py -3.11 global_d1_publish.py
py -3.11 -m unittest test_global_d1
```

`global_d1_report.py` 从证据逐档去重并读取终局。`global_d1_publish.py` 输出报告和拆分，报告内的最后汇总时间会更新。证据包中 `books/` 的每个文件都是一小时：`observed` 是观察到完整快照的档，`matches` 记录该小时内首次符合条件的接收时间（Unix 毫秒）、100 份总成本、是否通过归档标记的精确互补镜像重建。`marks/` 存储采样点数量、最低正价、首次低于阈值的时间和价格；不能用它推断深度。

## 从数据源重新采集

在全新的检出目录运行以下命令，不必先解包。每个采集脚本都会跳过已有缓存，可在中断后重试；若分片缺失，请不要将输出解释为完整窗口。市场清单及关闭状态是重新拉取时的版本，可能与本次快照不同。详细端点见报告。

```powershell
py -3.11 global_d1_inventory.py
py -3.11 global_d1_crosscheck.py
py -3.11 global_d1_marks.py
py -3.11 global_d1_books.py
py -3.11 global_d1_depthcheck.py
py -3.11 global_d1_report.py
py -3.11 global_d1_publish.py
```

公开来源：Polymarket Gamma / CLOB，PendulumFlow Polymarket Orderbook Archive v3.1。盘口是可观察到的报价而不是实盘成交记录；快照之间一闪而过的深度可能遗漏。这里没有调用下单接口，也没有发布任何本机运行时配置。
