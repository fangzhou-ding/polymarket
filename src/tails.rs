use crate::{
    domain::{days, local},
    store,
};
use anyhow::Result;
use chrono::Duration;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

const LIMIT: f64 = 0.001;
const SHARES: f64 = 100.;

fn cost_at_limit(shares: f64, rate: f64) -> f64 {
    let principal = shares * LIMIT;
    principal + (principal * rate * (1. - LIMIT) * 100_000.).round() / 100_000.
}

fn quote_rows(snapshot: &Value, reference: i64) -> Vec<Value> {
    let at = snapshot["at"].as_i64().unwrap_or_default();
    let mut rows = Vec::new();
    for (index, band) in snapshot["bands"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        let book = &band["yes_book"];
        let ask = book["asks"][0][0].as_f64();
        let depth: f64 = book["asks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|level| {
                let price = level[0].as_f64()?;
                (price == LIMIT).then(|| level[1].as_f64()).flatten()
            })
            .sum();
        let rate = band["fee"]
            .as_f64()
            .filter(|rate| (0.0..=1.0).contains(rate));
        let tick_ok = band["tick"].as_f64().is_some_and(|tick| {
            let steps = LIMIT / tick;
            tick > 0. && steps >= 1. && (steps - steps.round()).abs() < 1e-9
        });
        let recent = book["at"].as_i64().is_some_and(|received| {
            received <= at && (0..=70_000).contains(&(reference - received))
        });
        let status = if snapshot["rule"] != "awc-metar-v1" {
            "结算规则未核验"
        } else if band["open"] != true {
            "市场未开放"
        } else if book["tradable"] != true || book["source"] != "WS" || !recent {
            "缺少新鲜 WS 盘口"
        } else if !tick_ok
            || !band["min"]
                .as_f64()
                .is_some_and(|min| min > 0. && min <= SHARES)
        {
            "价格或份数不符合合约参数"
        } else if rate.is_none() {
            "费率未知"
        } else if ask.is_none() {
            "无 YES 卖盘"
        } else if ask != Some(LIMIT) {
            "卖一不在目标价"
        } else if depth < SHARES {
            "目标价深度不足 100 份"
        } else {
            "满足报价条件"
        };
        let cost = rate.map(|rate| cost_at_limit(SHARES, rate));
        let model = &snapshot["model"];
        let raw = model["models"]
            .as_array()
            .filter(|models| models.len() == 2)
            .and_then(|_| model["m1"][index].as_f64());
        let bid = book["bids"][0][0].as_f64();
        let model_view = if !recent
            || book["tradable"] != true
            || band["open"] != true
            || snapshot["rule"] != "awc-metar-v1"
        {
            "缺少有效盘口或规则"
        } else if let (Some(probability), Some(rate)) = (raw, rate) {
            if ask.is_some_and(|price| probability > price + rate * price * (1. - price)) {
                "模型高于含费卖价"
            } else if bid.is_some_and(|price| probability < price - rate * price * (1. - price)) {
                "模型低于扣费买价"
            } else if ask.is_some() && bid.is_some() {
                "在买卖价差内"
            } else {
                "单边盘口，待观察"
            }
        } else {
            "缺少模型或费率"
        };
        rows.push(json!({
            "label":band["label"], "side":if band["lo"].is_null(){"cold"}else if band["hi"].is_null(){"hot"}else{"middle"},
            "ask":ask, "bid":bid, "depth":depth, "raw":raw, "model_view":model_view,
            "status":status, "quoted":status=="满足报价条件", "cost":cost,
            "received":book["at"], "fee_rate":rate
        }));
    }
    rows
}

pub fn current(db: &Connection, now: i64, seconds: u64) -> Result<Value> {
    let day = days(now, 1);
    let bytes: Option<Vec<u8>> = db
        .query_row(
            "SELECT payload FROM snapshots WHERE day=? AND ts<=? ORDER BY ts DESC,id DESC LIMIT 1",
            params![day, now],
            |row| row.get(0),
        )
        .optional()?;
    let snapshot = bytes
        .as_deref()
        .map(store::unpack)
        .transpose()?
        .unwrap_or(Value::Null);
    let recent = snapshot["at"].as_i64().is_some_and(|at| {
        (0..=(seconds as i64 * 2 + 5) * 1000).contains(&(now - at)) && days(at, 1) == day
    });
    let rows = if recent {
        quote_rows(&snapshot, now)
    } else {
        vec![]
    };
    Ok(
        json!({"day":day,"at":snapshot["at"],"recent":recent,"rows":rows,"limit":LIMIT,"shares":SHARES}),
    )
}

pub fn history(db: &Connection, now: i64) -> Result<Value> {
    let mut samples = Vec::new();
    let mut missing = 0;
    let mut quotes = db.prepare(
        "SELECT payload FROM snapshots WHERE day=? AND ts>=? AND ts<? ORDER BY ts,id LIMIT 1",
    )?;
    let mut labels =
        db.prepare("SELECT bracket FROM labels WHERE day=? AND rule=? AND known<=?")?;
    let today = local(now);
    let cutoff = today
        .date_naive()
        .and_hms_opt(13, 0, 0)
        .unwrap()
        .and_local_timezone(*today.offset())
        .unwrap();
    let latest = if now >= cutoff.timestamp_millis() + 60_000 {
        cutoff
    } else {
        cutoff - Duration::days(1)
    };
    for offset in 0..60 {
        let start = (latest - Duration::days(offset)).timestamp_millis();
        let day = days(start, 1);
        let bytes: Option<Vec<u8>> = quotes
            .query_row(params![day, start, start + 60_000], |row| row.get(0))
            .optional()?;
        let Some(bytes) = bytes else {
            missing += 1;
            continue;
        };
        let snapshot = store::unpack(&bytes)?;
        let at = snapshot["at"].as_i64().unwrap_or(start);
        let decisions = quote_rows(&snapshot, at);
        let winner: Option<String> = labels
            .query_row(params![day, snapshot["rule"].as_str(), now], |row| {
                row.get(0)
            })
            .optional()?;
        for mut row in decisions {
            row["day"] = json!(day);
            row["at"] = json!(at);
            if row["quoted"] == true
                && let (Some(winner), Some(cost)) = (&winner, row["cost"].as_f64())
            {
                let won = row["label"].as_str() == Some(winner.as_str());
                row["won"] = json!(won);
                row["pnl"] = json!(if won { SHARES - cost } else { -cost });
            }
            samples.push(row);
        }
    }
    Ok(json!({"samples":samples,"missing_days":missing,"window_days":60}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(at: i64) -> Value {
        let cold = json!({"lo":null,"hi":5,"label":"5°C or below","open":true,"tick":0.001,"min":5,"fee":0.01,
            "yes_book":{"asks":[[0.001,100],[0.01,1500]],"bids":[],"at":at,"source":"WS","tradable":true}});
        let mut center = cold.clone();
        center["lo"] = json!(6);
        center["hi"] = json!(6);
        center["label"] = json!("6°C");
        json!({"at":at,"day":days(at,1),"rule":"awc-metar-v1","bands":[cold,center]})
    }

    #[test]
    fn hundred_shares_require_target_ask_depth_and_fresh_book() {
        let at = 100_000;
        let mut snap = snapshot(at);
        let rows = quote_rows(&snap, at);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["side"], "middle");
        assert_eq!(rows[1]["quoted"], true);
        assert_eq!(rows[0]["quoted"], true);
        assert!((rows[0]["cost"].as_f64().unwrap() - 0.101).abs() < 1e-12);
        assert_eq!(quote_rows(&snap, at + 70_001)[0]["quoted"], false);
        snap["bands"][0]["yes_book"]["asks"][0][1] = json!(99.99);
        assert_eq!(quote_rows(&snap, at)[0]["quoted"], false);
        snap["bands"][0]["yes_book"]["asks"] = json!([[0.1, 1000]]);
        assert_eq!(quote_rows(&snap, at)[0]["quoted"], false);
    }

    #[test]
    fn fixed_window_skips_late_quotes_and_settles_once_when_label_is_known() {
        let db = store::open(":memory:").unwrap();
        let db = db.lock().unwrap();
        let at = chrono::DateTime::parse_from_rfc3339("2026-12-10T13:00:00+08:00")
            .unwrap()
            .timestamp_millis();
        let day = days(at, 1);
        for stamp in [at - 1, at + 4000, at + 10_000, at + 60_000] {
            db.execute(
                "INSERT INTO snapshots(day,ts,payload) VALUES(?,?,?)",
                params![day, stamp, store::pack(&snapshot(stamp)).unwrap()],
            )
            .unwrap();
        }
        let known = at + 36 * 3_600_000;
        db.execute(
            "INSERT INTO labels(day,rule,known,bracket) VALUES(?,?,?,?)",
            params![day, "awc-metar-v1", known, "5°C or below"],
        )
        .unwrap();
        let pending = history(&db, at + 60_000).unwrap();
        assert_eq!(pending["samples"].as_array().unwrap().len(), 2);
        assert_eq!(pending["samples"][0]["at"], at + 4000);
        assert!(pending["samples"][0]["pnl"].is_null());
        let win = history(&db, known).unwrap();
        assert!((win["samples"][0]["pnl"].as_f64().unwrap() - 99.899).abs() < 1e-10);
        db.execute("UPDATE labels SET bracket='6°C'", []).unwrap();
        assert_eq!(history(&db, known).unwrap()["samples"][0]["won"], false);
        let scored = history(&db, known).unwrap();
        assert_eq!(scored["samples"][1]["won"], true);
        assert_eq!(scored["samples"][1]["quoted"], pending["samples"][1]["quoted"]);
        assert_eq!(current(&db, at + 180_000, 30).unwrap()["recent"], false);
    }
}
