use crate::{
    calibrate,
    domain::*,
    feeds::{App, Book, UNIT},
    store::{self, Record},
};
use anyhow::{Result, ensure};
use chrono::Timelike;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::{collections::HashMap, time::Duration};
fn quote(b: Option<&Book>, online: bool, ts: i64) -> Value {
    let Some(b) = b else { return Value::Null };
    let active = online && b.epoch > 0;
    let recent = active || ts - b.received < 70_000;
    let side = |x: Vec<(&i64, &i64)>| {
        x.into_iter()
            .map(|(p, q)| json!([*p as f64 / UNIT as f64, *q as f64 / UNIT as f64]))
            .collect::<Vec<_>>()
    };
    json!({"bids":if recent{side(b.bids.iter().rev().take(1000).collect())}else{vec![]},"asks":if recent{side(b.asks.iter().take(1000).collect())}else{vec![]},"at":b.received,"epoch":b.epoch,"exchange":b.exchange,"source":if active{"WS"}else{"REST"},"tradable":active,"fresh":recent})
}
pub fn forecast_inputs(c: &Connection, asof: i64) -> Result<Vec<(&'static str, Record)>> {
    let mut out = vec![];
    for m in ["ecmwf_ifs025", "gfs025"] {
        if let Some(v) = store::load(c, "forecast", m, asof)? {
            out.push((m, v));
        }
    }
    Ok(out)
}
fn reconciliation(c: &Connection, day: &str, ts: i64, rule: &str, bands: &[Band]) -> Result<Value> {
    let platform: Option<String> = c
        .query_row(
            "SELECT bracket FROM labels WHERE day=? AND known<=?",
            params![day, ts],
            |r| r.get(0),
        )
        .optional()?;
    let cached: Option<String> = c
        .query_row(
            "SELECT payload FROM coverage WHERE day=?",
            params![day],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(s) = cached {
        let mut v: Value = serde_json::from_str(&s)?;
        if v["asof"].as_i64().unwrap_or(i64::MAX) <= ts {
            v["platform"] = json!(platform);
            return Ok(v);
        }
    }
    if rule != "awc-metar-v1" || day >= days(ts, 0).as_str() {
        return Ok(json!({"status":"等待结算证据","platform":platform}));
    }
    let mut stmt=c.prepare("SELECT id,received,payload FROM raw WHERE src='awc' AND k='ZSPD' AND received>=? AND received<=? ORDER BY received,id")?;
    let d = chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d")?;
    let following = d.succ_opt().unwrap();
    let start = following
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp_millis()
        - 8 * 3_600_000;
    for row in stmt.query_map(params![start, ts], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, Vec<u8>>(2)?,
        ))
    })? {
        let (id, at, bytes) = row?;
        let v = store::unpack(&bytes)?;
        let next = v
            .as_array()
            .into_iter()
            .flatten()
            .filter(|x| {
                x["icaoId"] == "ZSPD"
                    && x["metarType"] != "SPECI"
                    && !x["rawOb"].as_str().unwrap_or("").starts_with("SPECI")
            })
            .filter_map(|x| x["obsTime"].as_i64())
            .map(|s| s * 1000)
            .filter(|x| days(*x, 0) == following.to_string())
            .min();
        if next.is_none() {
            continue;
        }
        let obs = observations(&v, day, at);
        let peak = obs.iter().map(|o| o.value).reduce(f64::max);
        if let Some(peak) = peak {
            let bracket = bands
                .iter()
                .find(|b| b.contains(round_temp(peak)))
                .map(|b| b.label.clone());
            let timely = at - next.unwrap() < 120 * 60_000;
            let result = json!({"status":if timely{"已复现，待与平台核对"}else{"事后取证，仅供参考"},"asof":at,"raw_id":id,"reference":bracket,"peak":peak,"platform":platform,"reports":obs.len(),"timely":timely});
            c.execute(
                "INSERT OR IGNORE INTO coverage VALUES(?,?)",
                params![day, result.to_string()],
            )?;
            return Ok(result);
        }
        break;
    }
    Ok(json!({"status":"缺少截止读取证据，等待备用源核对","platform":platform}))
}
pub fn build_snapshot(
    app: &App,
    c: &Connection,
    day: &str,
    ts: i64,
    raw_obs: &Option<Record>,
    forecasts: &[(&str, Record)],
    books: &HashMap<String, Book>,
    online: bool,
) -> Result<Option<Value>> {
    let Some(event) = store::load(c, "gamma", day, ts)? else {
        return Ok(None);
    };
    let (bands, rule) = bands(&event.value)?;
    let obs = raw_obs
        .as_ref()
        .map(|r| observations(&r.value, day, ts))
        .unwrap_or_default();
    let fresh_obs = day > days(ts, 0).as_str()
        || obs
            .last()
            .is_some_and(|o| ts - o.at <= app.cfg.max_obs_minutes * 60_000);
    let filter: Vec<_> = forecasts
        .iter()
        .filter(|(_, r)| {
            ts - r.received < app.cfg.forecast_max_hours * 3_600_000
                || verified_recent(c, r.id, ts, app.cfg.forecast_max_hours)
        })
        .map(|(n, r)| (*n, &r.value))
        .collect();
    let forecast = predict(&filter, day, &bands, &obs, ts, fresh_obs);
    let mut rows = Vec::new();
    for b in &bands {
        let mut row = serde_json::to_value(b)?;
        row["yes_book"] = quote(books.get(&b.yes), online, ts);
        row["no_book"] = quote(books.get(&b.no), online, ts);
        rows.push(row);
    }
    let mids: Option<Vec<f64>> = rows
        .iter()
        .map(|r| {
            let b = &r["yes_book"];
            Some((b["bids"][0][0].as_f64()? + b["asks"][0][0].as_f64()?) / 2.)
        })
        .collect();
    let baseline = mids.and_then(|v| {
        let sum: f64 = v.iter().sum();
        (sum > 0.).then(|| v.iter().map(|p| p / sum).collect::<Vec<_>>())
    });
    let ps: Vec<f64> = serde_json::from_value(forecast["m1"].clone()).unwrap_or_default();
    let names = bands.iter().map(|b| b.label.clone()).collect::<Vec<_>>();
    let peak = forecast["observed_peak"].as_f64().map(round_temp);
    let possible: Vec<_> = bands
        .iter()
        .map(|band| band.hi.zip(peak).is_none_or(|(hi, peak)| hi >= peak))
        .collect();
    let complete = filter.len() == 2 && forecast["models"].as_array().is_some_and(|v| v.len() == 2);
    let cal = calibrate::calibration(
        c,
        day,
        &rule,
        ts,
        &ps,
        &names,
        app.cfg.calibration_days,
        complete && fresh_obs && rule == "awc-metar-v1",
        &json!({"m0":forecast["m0"],"mid":baseline,"possible":possible}),
    )?;
    let mut reasons = Vec::new();
    if rule != "awc-metar-v1" {
        reasons.push("规则未支持在线交易");
    }
    if !complete {
        reasons.push("集合预报缺失或过期");
    }
    if !fresh_obs {
        reasons.push("当日观测缺失或过期");
    }
    if !online {
        reasons.push("盘口推送未同步");
    }
    if cal["ready"] != true {
        reasons.push("校准样本不足");
    }
    if !bands.iter().any(|b| b.open) {
        reasons.push("市场已停收订单");
    }
    let rec = reconciliation(c, day, ts, &rule, &bands)?;
    Ok(Some(
        json!({"version":"1.0","day":day,"at":ts,"event":event.value["title"],"slug":event.value["slug"],"rule":rule,"rules":event.value["markets"][0]["description"],"market_id":event.id,"market_at":event.received,"obs_id":raw_obs.as_ref().map(|r|r.id),"obs_at":raw_obs.as_ref().map(|r|r.received),"obs":obs,"forecast_refs":forecasts.iter().map(|(n,r)|json!({"model":n,"id":r.id,"received":r.received})).collect::<Vec<_>>(),"model":forecast,"calibration":cal,"bands":rows,"blocks":reasons,"market_mid":baseline,"settlement":rec,"ws":online,"config":*app.cfg}),
    ))
}
fn verified_recent(c: &Connection, id: i64, ts: i64, hours: i64) -> bool {
    c.query_row("SELECT EXISTS(SELECT 1 FROM raw r JOIN health h ON h.src=r.k WHERE r.id=? AND h.success<=? AND h.success>=?)",params![id,ts,ts-hours*3_600_000],|r|r.get(0)).unwrap_or(false)
}
pub fn publish(app: &App, last: &mut HashMap<String, i64>) -> Result<()> {
    let ts = now();
    let (books, online) = {
        let s = app.stream.lock().unwrap();
        let online = s.online && ts - s.beat < 25000 && !s.live.is_empty();
        let mut b = s.rest.clone();
        if online {
            b.extend(s.live.clone())
        };
        (b, online)
    };
    let mut db = app.db.lock().unwrap();
    let tx = db.transaction()?;
    let raw = store::load(&tx, "awc", "ZSPD", ts)?;
    let forecasts = forecast_inputs(&tx, ts)?;
    let mut published = 0;
    let due = crate::paper::due(&tx, &app.cfg, ts)?;
    let mut market_days = crate::paper::outstanding(&tx, &app.cfg)?;
    market_days.extend((-1..=3).map(|delta| days(ts, delta)));
    for day in market_days {
        let force = local(ts).minute() == 0 && local(ts).second() < 10;
        if ts - last.get(&day).unwrap_or(&0) < app.cfg.snapshot_seconds as i64 * 1000
            && !force
            && due.as_deref() != Some(day.as_str())
        {
            continue;
        }
        let Some(mut value) = build_snapshot(app, &tx, &day, ts, &raw, &forecasts, &books, online)?
        else {
            continue;
        };
        crate::paper::step(&tx, &mut value, &app.cfg)?;
        tx.execute(
            "INSERT INTO snapshots(day,ts,payload) VALUES(?,?,?)",
            params![day, ts, store::pack(&value)?],
        )?;
        last.insert(day, ts);
        published += 1;
    }
    tx.commit()?;
    drop(db);
    if published > 0 {
        store::health(
            &app.db,
            "决策快照",
            ts,
            Ok(format!("{published} 个市场日已归档")),
        );
    }
    Ok(())
}
pub async fn run(app: App) {
    let mut last = HashMap::new();
    loop {
        let result = publish(&app, &mut last);
        if let Err(e) = result {
            store::health(&app.db, "决策快照", now(), Err(e));
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(1)) => {},
            _ = app.observation_update.notified() => { last.remove(&days(now(), 0)); },
        }
    }
}
pub fn audit_snapshot(v: &Value) -> Result<()> {
    let at = v["at"].as_i64().unwrap_or(0);
    ensure!(v["market_at"].as_i64().unwrap_or(0) <= at, "future market");
    for o in v["obs"].as_array().into_iter().flatten() {
        ensure!(o["at"].as_i64().unwrap_or(0) <= at, "future observation")
    }
    for f in v["forecast_refs"].as_array().into_iter().flatten() {
        ensure!(f["received"].as_i64().unwrap_or(0) <= at, "future forecast")
    }
    for b in v["bands"].as_array().into_iter().flatten() {
        for side in ["yes_book", "no_book"] {
            ensure!(b[side]["at"].as_i64().unwrap_or(0) <= at, "future book")
        }
    }
    for m in ["m0", "m1"] {
        if let Some(p) = v["model"][m].as_array() {
            let sum: f64 = p.iter().filter_map(|x| x.as_f64()).sum();
            ensure!((sum - 1.).abs() < 1e-8, "invalid probability sum")
        }
    }
    Ok(())
}
