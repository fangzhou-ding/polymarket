use crate::{
    domain::{days, now},
    engine, store,
};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
};
pub fn dates(db: &Connection) -> Result<Vec<String>> {
    let mut q = db.prepare("SELECT DISTINCT day FROM snapshots ORDER BY day DESC")?;
    Ok(q.query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}
pub fn timeline(db: &Connection, day: &str) -> Result<Vec<i64>> {
    let mut q = db.prepare("SELECT ts FROM snapshots WHERE day=? ORDER BY ts DESC")?;
    Ok(q.query_map([day], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}
pub fn fills(db: &Connection, day: &str, at: i64) -> Result<Vec<Value>> {
    let mut q=db.prepare("SELECT book,ts,action,token,qty,amount,fee,pnl FROM fills WHERE day=? AND ts<=? ORDER BY ts DESC,id")?;
    Ok(q.query_map(params![day,at],|r|Ok(json!({"group":r.get::<_,String>(0)?,"at":r.get::<_,i64>(1)?,"action":r.get::<_,String>(2)?,"token":r.get::<_,String>(3)?,"qty":r.get::<_,i64>(4)?,"amount":r.get::<_,i64>(5)?,"fee":r.get::<_,i64>(6)?,"pnl":r.get::<_,i64>(7)?})))?.collect::<rusqlite::Result<_>>()?)
}
pub fn metrics(c: &Connection, from: &str, to: &str) -> Result<Vec<Value>> {
    let mut out = vec![];
    let mut days = dates(c)?;
    days.sort();
    for day in days {
        if day.as_str() < from || day.as_str() > to {
            continue;
        }
        let v = store::snapshot(c, &day, i64::MAX)?;
        let rows = fills(c, &day, i64::MAX)?;
        let mut sums = BTreeMap::new();
        for g in ["active", "hold"] {
            let fs: Vec<_> = rows.iter().filter(|r| r["group"] == g).collect();
            let total = |action: &str, key: &str| {
                fs.iter()
                    .filter(|r| r["action"] == action)
                    .map(|r| r[key].as_i64().unwrap_or(0) as f64 / 1e6)
                    .sum::<f64>()
            };
            sums.insert(g,json!({"buy":total("BUY","amount"),"fees":fs.iter().map(|r|r["fee"].as_i64().unwrap_or(0) as f64/1e6).sum::<f64>(),"exit_pnl":total("SELL","pnl"),"settle_pnl":total("SETTLE","pnl"),"fills":fs.len()}));
        }
        let count: i64 =
            c.query_row("SELECT count(*) FROM snapshots WHERE day=?", [&day], |r| {
                r.get(0)
            })?;
        out.push(json!({"day":day,"snapshots":count,"last":v["at"],"settlement":v["settlement"],"active":sums["active"],"hold":sums["hold"],"calibration":v["calibration"],"blocks":v["blocks"]}));
    }
    Ok(out)
}
pub fn csv(rows: &[Value]) -> String {
    let mut s = String::from(
        "\u{feff}市场日,归档快照数,平台赢家,复现温度档,动态平仓净盈亏美元,余仓结算净盈亏美元,持有对照净盈亏美元,动态组手续费美元,动态组流水笔数\r\n",
    );
    for r in rows {
        s.push_str(&format!(
            "{},{},{},{},{:.6},{:.6},{:.6},{:.6},{}\r\n",
            r["day"].as_str().unwrap_or(""),
            r["snapshots"],
            r["settlement"]["platform"].as_str().unwrap_or(""),
            r["settlement"]["reference"].as_str().unwrap_or(""),
            r["active"]["exit_pnl"].as_f64().unwrap_or(0.),
            r["active"]["settle_pnl"].as_f64().unwrap_or(0.),
            r["hold"]["settle_pnl"].as_f64().unwrap_or(0.),
            r["active"]["fees"].as_f64().unwrap_or(0.),
            r["active"]["fills"]
        ));
    }
    s
}
pub fn verify(c: &Connection, day: &str) -> Result<Value> {
    let mut q = c.prepare("SELECT ts,payload FROM snapshots WHERE day=? ORDER BY ts,id")?;
    let mut bytes = vec![];
    let mut count = 0;
    for row in q.query_map([day], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?))
    })? {
        let (ts, data) = row?;
        let v = store::unpack(&data)?;
        engine::audit_snapshot(&v)?;
        ensure!(v["at"] == ts, "timestamp mismatch");
        bytes.extend_from_slice(store::digest(&data).as_bytes());
        count += 1;
    }
    ensure!(count > 0, "当日没有归档");
    Ok(
        json!({"day":day,"snapshots":count,"archive_sha256":store::digest(&bytes),"time_isolation":"passed"}),
    )
}
pub fn brier(c: &Connection) -> Result<Value> {
    let mut q=c.prepare("SELECT s.slot,s.payload,l.bracket FROM model_samples s JOIN labels l USING(day) WHERE l.rule=s.rule ORDER BY s.day")?;
    let mut scores: BTreeMap<String, (f64, u32)> = BTreeMap::new();
    let mut rel: BTreeMap<String, (f64, u32, u32)> = BTreeMap::new();
    for r in q.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (slot, p, w) = r?;
        let v: Value = serde_json::from_str(&p)?;
        let labels = v["labels"].as_array().context("labels")?;
        for (key, ps) in [
            ("M0", &v["baselines"]["m0"]),
            ("M1", &v["p"]),
            ("盘口", &v["baselines"]["mid"]),
        ] {
            if let Some(ps) = ps.as_array()
                && ps.len() == labels.len()
            {
                let mut score = 0.;
                for (p, l) in ps.iter().zip(labels) {
                    let prob = p.as_f64().unwrap_or(0.);
                    let hit = l.as_str() == Some(&w);
                    score += (prob - u8::from(hit) as f64).powi(2);
                    let x = rel
                        .entry(format!("{key}/{}", ((prob * 10.) as usize).min(9)))
                        .or_default();
                    x.0 += prob;
                    x.1 += u32::from(hit);
                    x.2 += 1;
                }
                let x = scores.entry(format!("{slot}/{key}")).or_default();
                x.0 += score;
                x.1 += 1;
            }
        }
    }
    Ok(
        json!({"brier":scores.into_iter().map(|(k,(sum,n))|json!({"model_slot":k,"score":sum/n as f64,"days":n})).collect::<Vec<_>>(),"reliability":rel.into_iter().map(|(k,(ps,win,n))|json!({"model_bin":k,"mean_probability":ps/n as f64,"observed":win as f64/n as f64,"n":n})).collect::<Vec<_>>() }),
    )
}
pub fn parquet(c: &Connection, from: &str, to: &str) -> Result<Vec<String>> {
    let exe = if std::path::Path::new(".tools/duckdb.exe").exists() {
        ".tools/duckdb.exe"
    } else {
        "duckdb"
    };
    std::fs::create_dir_all("data/parquet")?;
    let mut exported = Vec::new();
    let mut unique = BTreeSet::new();
    for day in dates(c)?
        .into_iter()
        .filter(|d| d.as_str() >= from && d.as_str() <= to)
    {
        ensure!(
            chrono::NaiveDate::parse_from_str(&day, "%Y-%m-%d").is_ok(),
            "bad day"
        );
        let name = format!("data/parquet/{day}");
        let tmp = format!("{name}.{}.ndjson", std::process::id());
        let parquet = format!("{name}.{}.parquet", std::process::id());
        let mut output = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
        let mut q = c.prepare("SELECT payload FROM snapshots WHERE day=? ORDER BY ts,id")?;
        for row in q.query_map([&day], |r| r.get::<_, Vec<u8>>(0))? {
            let v = store::unpack(&row?)?;
            for (i, b) in v["bands"].as_array().into_iter().flatten().enumerate() {
                for side in ["yes", "no"] {
                    let book = &b[format!("{side}_book")];
                    let p = v["model"]["m1"][i]
                        .as_f64()
                        .map(|x| if side == "yes" { x } else { 1. - x });
                    let r = json!({"market_day":day,"received_ms":v["at"],"market_id":b["id"],"label":b["label"],"side":side,"asset_id":b[side],"probability":p,"best_bid":book["bids"][0][0],"bid_size":book["bids"][0][1],"best_ask":book["asks"][0][0],"ask_size":book["asks"][0][1],"ws_valid":book["tradable"],"calibrated":v["calibration"]["ready"],"rule":v["rule"],"observation_id":v["obs_id"]});
                    serde_json::to_writer(&mut output, &r)?;
                    writeln!(output)?;
                }
            }
        }
        output.flush()?;
        drop(output);
        let sql = format!(
            "COPY (SELECT * FROM read_ndjson_auto('{tmp}',columns={{market_day:'DATE',received_ms:'BIGINT',market_id:'VARCHAR',label:'VARCHAR',side:'VARCHAR',asset_id:'VARCHAR',probability:'DOUBLE',best_bid:'DOUBLE',bid_size:'DOUBLE',best_ask:'DOUBLE',ask_size:'DOUBLE',ws_valid:'BOOLEAN',calibrated:'BOOLEAN',rule:'VARCHAR',observation_id:'BIGINT'}})) TO '{parquet}' (FORMAT PARQUET, COMPRESSION ZSTD)"
        );
        let result = std::process::Command::new(exe)
            .args(["-c", &sql])
            .output()?;
        std::fs::remove_file(&tmp)?;
        ensure!(
            result.status.success(),
            "DuckDB: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        std::fs::rename(&parquet, format!("{name}.parquet"))?;
        unique.insert(day);
        exported.push(format!("{name}.parquet"));
    }
    Ok(exported)
}
pub fn current_day() -> String {
    days(now(), 0)
}
