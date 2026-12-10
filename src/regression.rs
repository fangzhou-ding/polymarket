use super::{
    calibrate,
    domain::*,
    engine,
    feeds::{Book, UNIT, apply_message},
    paper, report, store,
};
use serde_json::{Value, json};
use std::collections::HashMap;
fn cfg() -> Config {
    toml::from_str(include_str!("../config.toml")).unwrap()
}
fn ts(text: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(text)
        .unwrap()
        .timestamp_millis()
}
#[test]
fn metar_parsing_and_rounding() {
    assert_eq!(metar("SPECI ZSPD 091302Z 16/12"), None);
    assert_eq!(metar("ZSPD 090600Z 14/12 RMK T01350122"), Some(13.5));
    assert_eq!(
        metar("METAR COR ZSPD 090600Z M09/M12 RMK T10851120"),
        Some(-8.5)
    );
    assert_eq!(metar("ZSPD 091610Z M11/M17"), Some(-11.));
    assert_eq!(metar("METAR ZSPD ////"), None);
    assert_eq!(round_temp(-8.5), -8);
    assert_eq!(round_temp(13.5), 14);
}
#[test]
fn shanghai_midnight_and_revisions() {
    let at = ts("2026-12-09T16:00:00Z");
    assert_eq!(days(at, 0), "2026-12-10");
    let db = store::open(":memory:").unwrap();
    for (recv, temp) in [(at + 1, "10/04"), (at + 1000, "12/04")] {
        let raw = json!([{"icaoId":"ZSPD","metarType":"METAR","obsTime":at/1000,"rawOb":format!("ZSPD 100000Z {temp}")}]);
        store::save_raw(&db, "awc", "ZSPD", recv, &raw).unwrap();
    }
    let c = db.lock().unwrap();
    let first = store::load(&c, "awc", "ZSPD", at + 100).unwrap().unwrap();
    assert_eq!(
        observations(&first.value, "2026-12-10", at + 100)[0].value,
        10.
    );
    assert!(observations(&first.value, "2026-12-09", at + 100).is_empty());
    let corrected = store::load(&c, "awc", "ZSPD", at + 2000).unwrap().unwrap();
    assert_eq!(
        observations(&corrected.value, "2026-12-10", at + 2000)[0].value,
        12.
    );
}
#[test]
fn known_contracts_and_changed_rules() {
    let awc = include_str!("../fixtures/awc-rule.txt");
    assert_eq!(rule(awc), "awc-metar-v1");
    assert_eq!(rule(include_str!("../fixtures/wu-rule.txt")), "wu-final-v1");
    assert_eq!(
        rule(&awc.replace(
            "the following four are the dew point",
            "the following four are the maximum"
        )),
        "unknown"
    );
}
#[test]
fn book_delta_requires_full_snapshot() {
    let mut b: HashMap<String, Book> = HashMap::new();
    let change = json!({"event_type":"price_change","timestamp":"123","price_changes":[{"asset_id":"x","side":"BUY","price":"0.65","size":"0"}]});
    apply_message(&mut b, &change, 1, 9);
    assert!(b.is_empty());
    apply_message(
        &mut b,
        &json!({"event_type":"book","asset_id":"x","bids":[{"price":"0.65","size":"8"}],"asks":[],"timestamp":"110"}),
        2,
        9,
    );
    assert_eq!(b["x"].bids[&650000], 8 * UNIT);
    apply_message(&mut b, &change, 3, 9);
    assert!(b["x"].bids.is_empty());
}
#[test]
fn deterministic_ensemble_and_observed_floor() {
    let mut b = vec![];
    for t in 9..=12 {
        b.push(Band {
            label: t.to_string(),
            lo: (t > 9).then_some(t),
            hi: (t < 12).then_some(t),
            yes: "a".into(),
            no: "b".into(),
            open: true,
            fee: Some(0.),
            min: 1.,
            tick: 0.01,
            winner: false,
            id: String::new(),
        });
    }
    let times: Vec<_> = (0..24).map(|h| format!("2026-12-09T{h:02}:00")).collect();
    let a = json!({"hourly":{"time":times,"temperature_2m":vec![9.;24],"temperature_2m_member01":vec![9.;24]}});
    let g = json!({"hourly":{"time":times,"temperature_2m":vec![11.;24],"temperature_2m_member01":vec![11.;24],"temperature_2m_member02":vec![11.;24]}});
    let at = ts("2026-12-09T14:00:00+08:00");
    let obs = [Obs {
        at,
        value: 11.6,
        raw: String::new(),
    }];
    let result = predict(&[("A", &a), ("B", &g)], "2026-12-09", &b, &obs, at, true);
    assert_eq!(result["m0"], json!([0.5, 0., 0.5, 0.]));
    assert_eq!(result["m1"], json!([0., 0., 0., 1.]));
    assert!(predict(&[], "2026-12-09", &b, &[], at, true)["m1"].is_null());
}
fn synthetic(c: &Config) -> Value {
    let band = json!({"label":"14°C","yes":"Y","no":"N","min":5.,"fee":0.,"open":true,"yes_book":{"epoch":42,"tradable":true,"asks":[[0.32,20.]],"bids":[[0.30,20.]]},"no_book":{"epoch":42,"tradable":true,"asks":[],"bids":[]}});
    let tail = json!({"label":"other","yes":"Y2","no":"N2","min":5.,"fee":0.,"open":true,"yes_book":null,"no_book":null});
    json!({"day":"2026-12-09","at":100000,"config":c,"bands":[band,tail],"model":{"m1":[0.7,0.3]},"calibration":{"ready":true,"p":[0.7,0.3],"lo":[0.6,0.2],"hi":[0.8,0.4]},"blocks":[],"settlement":{"platform":null}})
}
#[test]
fn arriving_buy_respects_budget_after_cheap_level_disappears() {
    let db = store::open(":memory:").unwrap();
    let db = db.lock().unwrap();
    let config = cfg();
    let mut snapshot = synthetic(&config);
    snapshot["bands"][0]["fee"] = json!(0.01);
    snapshot["bands"][0]["yes_book"]["asks"] = json!([[0.40, 10], [0.55, 10]]);
    paper::step(&db, &mut snapshot, &config).unwrap();
    assert_eq!(snapshot["paper"]["pending"]["qty"], 20);
    snapshot["bands"][0]["yes_book"]["asks"] = json!([[0.55, 20]]);
    snapshot["at"] = json!(102000);
    paper::step(&db, &mut snapshot, &config).unwrap();
    for account in ["active", "hold"] {
        assert_eq!(snapshot["paper"][account]["pos"]["Y"]["qty"], 18);
        assert!(
            snapshot["paper"][account]["pos"]["Y"]["cost"]
                .as_i64()
                .unwrap()
                <= config.order_budget * UNIT
        );
    }
}
#[test]
fn delayed_entry_partial_exit_and_settlement() {
    let db = store::open(":memory:").unwrap();
    let c = db.lock().unwrap();
    let mut config = cfg();
    config.latency_cost = 0.;
    let mut v = synthetic(&config);
    paper::step(&c, &mut v, &config).unwrap();
    assert_eq!(v["paper"]["pending"]["qty"], 20);
    v["at"] = json!(102000);
    paper::step(&c, &mut v, &config).unwrap();
    assert_eq!(v["paper"]["active"]["pos"]["Y"]["qty"], 20);
    v["bands"][0]["yes_book"]["asks"] = json!([]);
    v["bands"][0]["yes_book"]["bids"] = json!([[0.65, 8], [0.60, 12]]);
    v["at"] = json!(103000);
    paper::step(&c, &mut v, &config).unwrap();
    assert_eq!(v["paper"]["pending"]["qty"], 8);
    let preview = paper::trial(&v, "Y", 8, 0.15).unwrap();
    assert_eq!(preview["locked"], 2.64);
    assert_eq!(preview["remaining"], 12);
    v["at"] = json!(105000);
    paper::step(&c, &mut v, &config).unwrap();
    assert_eq!(v["paper"]["active"]["profit"], 2640000);
    assert_eq!(v["paper"]["active"]["pos"]["Y"]["qty"], 12);
    assert_eq!(v["paper"]["hold"]["pos"]["Y"]["qty"], 20);
    v["at"] = json!(106000);
    v["settlement"]["platform"] = json!("other");
    paper::step(&c, &mut v, &config).unwrap();
    assert_eq!(v["paper"]["active"]["cash"], 998800000);
    assert_eq!(v["paper"]["hold"]["cash"], 993600000);
    let fs = report::fills(&c, "2026-12-09", i64::MAX).unwrap();
    paper::step(&c, &mut v, &config).unwrap();
    assert_eq!(fs, report::fills(&c, "2026-12-09", i64::MAX).unwrap());
}
#[test]
fn no_fill_across_disconnect_or_withdrawal() {
    for mode in ["gap", "withdraw", "late"] {
        let db = store::open(":memory:").unwrap();
        let c = db.lock().unwrap();
        let cfg = cfg();
        let mut v = synthetic(&cfg);
        paper::step(&c, &mut v, &cfg).unwrap();
        v["at"] = json!(if mode == "late" { 120000 } else { 102000 });
        v["blocks"] = json!(["paused"]);
        if mode == "gap" {
            v["bands"][0]["yes_book"]["epoch"] = json!(43)
        } else if mode == "withdraw" {
            v["bands"][0]["yes_book"]["asks"] = json!([])
        }
        paper::step(&c, &mut v, &cfg).unwrap();
        assert_eq!(v["paper"]["active"]["cash"], 1000000000);
        assert!(
            report::fills(&c, "2026-12-09", i64::MAX)
                .unwrap()
                .is_empty()
        );
    }
}
#[test]
fn rejects_model_leakage_and_cold_start() {
    let db = store::open(":memory:").unwrap();
    let c = db.lock().unwrap();
    let ts = ts("2026-12-09T12:00:00+08:00");
    let labels = vec!["a".to_owned(), "b".to_owned()];
    let r = calibrate::calibration(
        &c,
        "2026-12-09",
        "r",
        ts,
        &[0.4, 0.6],
        &labels,
        60,
        true,
        &json!({}),
    )
    .unwrap();
    assert_eq!(r["days"], 0);
    assert_eq!(r["ready"], false);
    let mut v = synthetic(&cfg());
    v["market_at"] = json!(100001);
    assert!(engine::audit_snapshot(&v).is_err());
}
