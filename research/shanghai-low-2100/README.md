# 上海最低温市场前一晚 21:00 回测

按北京时间在合约日前一晚 21:00 选三个温度档。结算后，三个档中只要有一个获胜，当天就记一次命中。2026 年 4 月 15 日至 12 月 9 日共找到 233 个合约日。按 GFS 的 06 UTC 起报排名，命中 157/229 天。按当晚各档 YES 历史参考价排名，命中 208/227 天。逐日表给出两种排名、早一批 GFS 的前三档、结算赢家与排除原因。[逐日核验报告](report.md)

## 复算

从仓库根目录运行，使用 Python 3.11 或更新版本及标准库。脚本直接从证据包读取，不需要网络、密钥或本地数据库。

```sh
python research/shanghai-low-2100/score.py
python -m unittest discover -s research/shanghai-low-2100
```

脚本先写出 `locked-predictions.json`，再读取该文件并与 Gamma 最终结算逐日配对，生成 `report.md`。需要将复算结果写到其他目录时可传入 `--output 目录`。[冻结的逐日排名](locked-predictions.json)

## 样本与时点

- Gamma 事件按系列 11533 分页归档。同时保存包含开放事件及仅取已关闭事件的两组快照，交叉核对日期范围内的事件 ID。每个温度档必须在截止前已创建、开市并开放接单。已在截止时关闭的档位剔除。
- 预报取经度 121.8°E、纬度 31.146°N 附近的格点。对目标日上海时间 00:00–23:00 的 24 个小时值取最小，以此为正态分布均值，固定标准差 2°C。对每档取整区间积分，概率相同时先选较低温。所有选档沿用同一固定误差假设。
- 归档保存了每个起报版本的请求 URL、逐时温度及同批 NOAA 0.25° 文件的 S3 LastModified。Open-Meteo 在单次缺档响应中标注 `ncep_gfs013`。NOAA 时间戳只佐证同批次的发布进度。精确复原当晚用户能读取的 Open-Meteo 版本，还需要当时的接收日志。
- 市场排名取截止前五分钟内每个候选档最后一个带时间戳的参考价，缺少任何一档就跳过当天的市场排名。结算标签要求所有子合约终结为 0 或 1，且恰有一个 YES 获胜。各日期依其合约实际结算，期间主数据源和规则版本有变。

## 归档内容

证据包内有 6 份 Gamma 分页快照与 932 份按日输入。每个日期的 `00`、`06` 保存两批气象资料，`12check` 保存晚一批覆盖目标日 23:00 所需文件的发布时间，`market` 保存查询参数及各 YES token 在窗口内最后一个参考价。证据包 SHA-256 为 `03e75cf23e76a3bdd8616125d90afe4f2cfb1a14230cc20e38886c3adb0f0755`。[下载证据包](evidence.zip)

如需从上游重新采集，可依次运行以下命令。采集器使用归档的合约清单，复用本机已存在的逐日输入，补齐缺项。上游修订可能改变重新采集的结果。

```sh
python research/shanghai-low-2100/collect_audit.py
python research/shanghai-low-2100/check_noon.py
python research/shanghai-low-2100/score.py --inputs reports/shanghai-low-2100/inputs --output reports/shanghai-low-2100/recalculated
```

原 60 天报告另有 20:00 买入并持有到结算的资金分配模拟。两次实验的决策时刻、评估指标分别列在各自的逐日表中。[20:00 收益模拟](../shanghai-low-exit/top3-settlement-2000.md)
