use crate::{domain::Config, feeds::UNIT};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
pub fn micros(x: f64) -> i64 {
    (x * UNIT as f64).round() as i64
}
pub fn usd(x: i64) -> f64 {
    x as f64 / UNIT as f64
}
#[derive(Clone, Serialize, Deserialize, Default, Debug)]
pub struct Lot {
    pub day: String,
    pub label: String,
    pub yes: bool,
    pub qty: i64,
    pub cost: i64,
}
#[derive(Clone, Serialize, Deserialize, Default)]
pub struct Account {
    pub cash: i64,
    pub pos: BTreeMap<String, Lot>,
    pub profit: i64,
}
#[derive(Clone, Serialize, Deserialize, Default)]
struct Consumed {
    quoted: i64,
    used: i64,
}
#[derive(Clone, Serialize, Deserialize)]
struct Order {
    id: String,
    day: String,
    token: String,
    label: String,
    yes: bool,
    buy: bool,
    qty: i64,
    limit: i64,
    at: i64,
    due: i64,
    epoch: i64,
    #[serde(default)]
    budget: Option<i64>,
}
#[derive(Clone, Serialize, Deserialize)]
struct Ledger {
    active: Account,
    hold: Account,
    pending: Option<Order>,
    used: BTreeMap<String, Consumed>,
    settled: BTreeSet<String>,
}
impl Ledger {
    fn new(c: &Config) -> Self {
        let account = Account {
            cash: c.initial_cash * UNIT,
            ..Default::default()
        };
        Self {
            active: account.clone(),
            hold: account,
            pending: None,
            used: Default::default(),
            settled: Default::default(),
        }
    }
}
fn load(db: &Connection, c: &Config) -> Result<Ledger> {
    let s: Option<String> = db
        .query_row("SELECT state FROM ledger WHERE k='main'", [], |r| r.get(0))
        .optional()?;
    s.map(|v| Ok(serde_json::from_str(&v)?))
        .unwrap_or_else(|| Ok(Ledger::new(c)))
}
fn buy_rate(b: &Value, p: i64) -> Option<i64> {
    let rate = b["fee"].as_f64()?;
    let prob = usd(p);
    Some(micros(rate * prob * (1. - prob)))
}
fn gain_if(lot: &Lot, winner: &str) -> i64 {
    if (lot.label == winner) == lot.yes {
        lot.qty * UNIT
    } else {
        0
    }
}
fn risk(account: &Account, cfg: &Config) -> bool {
    let mut groups: BTreeMap<&str, Vec<&Lot>> = BTreeMap::new();
    for lot in account.pos.values() {
        if lot.qty > 0 {
            groups.entry(&lot.day).or_default().push(lot);
        }
    }
    let mut total = 0;
    for lots in groups.values() {
        let cost: i64 = lots.iter().map(|l| l.cost).sum();
        let least = lots
            .iter()
            .map(|l| l.label.as_str())
            .chain(std::iter::once(""))
            .map(|winner| lots.iter().map(|l| gain_if(l, winner)).sum::<i64>())
            .min()
            .unwrap_or(0);
        let loss = (cost - least).max(0);
        if loss > cfg.day_limit * UNIT {
            return false;
        }
        total += loss;
    }
    account.cash >= 0 && total <= cfg.total_limit * UNIT
}
fn change(account: &mut Account, o: &Order, qty: i64, gross: i64, fee: i64) -> Result<i64> {
    let lot = account.pos.entry(o.token.clone()).or_insert_with(|| Lot {
        day: o.day.clone(),
        label: o.label.clone(),
        yes: o.yes,
        ..Default::default()
    });
    if o.buy {
        let cost = gross + fee;
        ensure!(account.cash >= cost, "现金不足");
        account.cash -= cost;
        lot.qty += qty;
        lot.cost += cost;
        Ok(0)
    } else {
        ensure!(qty > 0 && lot.qty >= qty, "持仓不足");
        let basis = if qty == lot.qty {
            lot.cost
        } else {
            ((lot.cost as i128 * qty as i128) / lot.qty as i128) as i64
        };
        lot.cost -= basis;
        lot.qty -= qty;
        account.cash += gross - fee;
        let pnl = gross - fee - basis;
        account.profit += pnl;
        Ok(pnl)
    }
}
#[derive(Default, Clone)]
struct Match {
    qty: i64,
    gross: i64,
    fee: i64,
    worst: i64,
    levels: Vec<(String, i64, i64)>,
}
fn book<'a>(b: &'a Value, yes: bool) -> &'a Value {
    &b[if yes { "yes_book" } else { "no_book" }]
}
fn levels(b: &Value, yes: bool, buy: bool) -> impl Iterator<Item = (i64, i64)> + '_ {
    book(b, yes)[if buy { "asks" } else { "bids" }]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| Some((micros(v[0].as_f64()?), v[1].as_f64()?.floor() as i64)))
}
fn sweep(b: &Value, o: &Order, used: &BTreeMap<String, Consumed>) -> Match {
    let mut fill = Match::default();
    for (price, volume) in levels(b, o.yes, o.buy) {
        if (o.buy && price > o.limit) || (!o.buy && price < o.limit) {
            break;
        }
        let Some(fee) = buy_rate(b, price) else { break };
        let key = format!("{}:{}:{}", o.token, o.buy, price);
        let used_now = used.get(&key).map(|r| r.used.min(volume)).unwrap_or(0);
        let affordable = o.budget.filter(|_| o.buy).map_or(i64::MAX, |budget| {
            (budget - fill.gross - fill.fee).max(0) / (price + fee).max(1)
        });
        let q = (volume - used_now).min(o.qty - fill.qty).min(affordable);
        if q <= 0 {
            continue;
        }
        fill.qty += q;
        fill.gross += q * price;
        fill.fee += q * fee;
        fill.worst = price;
        fill.levels.push((key, volume, q));
        if fill.qty == o.qty {
            break;
        }
    }
    fill
}
fn score(a: &Account, day: &str, labels: &[&str], probs: &[f64], lambda: f64) -> f64 {
    let values: Vec<_> = labels
        .iter()
        .map(|win| {
            usd(a.cash)
                + a.pos
                    .values()
                    .filter(|l| l.day == day)
                    .map(|l| usd(gain_if(l, win)))
                    .sum::<f64>()
        })
        .collect();
    let mean: f64 = probs.iter().zip(&values).map(|(p, x)| p * x).sum();
    let variance: f64 = probs
        .iter()
        .zip(values)
        .map(|(p, x)| p * (x - mean).powi(2))
        .sum();
    mean - lambda * variance.max(0.).sqrt()
}
fn names(v: &Value) -> Vec<&str> {
    v["bands"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b["label"].as_str())
        .collect()
}
fn probabilities(v: &Value) -> Vec<f64> {
    v["calibration"]["p"]
        .as_array()
        .or_else(|| v["model"]["m1"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_f64)
        .collect()
}
pub fn trial(v: &Value, token: &str, requested: i64, lambda: f64) -> Result<Value> {
    let c: Config = serde_json::from_value(v["config"].clone())?;
    let acct: Account = serde_json::from_value(v["paper"]["active"].clone())?;
    let lot = acct
        .pos
        .get(token)
        .filter(|x| x.qty > 0)
        .ok_or_else(|| anyhow::anyhow!("没有这笔持仓"))?;
    ensure!(
        requested >= 0
            && requested <= lot.qty
            && lambda.is_finite()
            && (0.0..=2.0).contains(&lambda),
        "试算参数越界"
    );
    let b = v["bands"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b[if lot.yes { "yes" } else { "no" }] == token)
        .ok_or_else(|| anyhow::anyhow!("找不到资产"))?;
    let probs = probabilities(v);
    let labels = names(v);
    ensure!(probs.len() == labels.len(), "概率缺失");
    let o = order(v, b, lot.yes, false, requested, 0, 0);
    ensure!(
        requested == 0 || (book(b, lot.yes)["tradable"] == true && b["open"] == true),
        "盘口断档或停收订单"
    );
    let fill = sweep(b, &o, &BTreeMap::new());
    let mut after = acct.clone();
    let reserve = micros(c.latency_cost) * fill.qty;
    let profit = if fill.qty > 0 {
        change(&mut after, &o, fill.qty, fill.gross, fill.fee + reserve)?
    } else {
        0
    };
    let base = score(&acct, &lot.day, &labels, &probs, lambda);
    let next = score(&after, &lot.day, &labels, &probs, lambda);
    let worst = labels
        .iter()
        .map(|w| {
            after
                .pos
                .values()
                .filter(|l| l.day == lot.day)
                .map(|l| gain_if(l, w) - l.cost)
                .sum::<i64>()
        })
        .min()
        .unwrap_or(0);
    Ok(
        json!({"sold":fill.qty,"remaining":lot.qty-fill.qty,"proceeds":usd(fill.gross-fill.fee-reserve),"locked":usd(profit),"worst_remaining":usd(worst),"difference":next-base,"hold_score":base-usd(acct.cash),"sell_score":next-usd(acct.cash)}),
    )
}
fn order(v: &Value, b: &Value, yes: bool, buy: bool, qty: i64, limit: i64, delay: i64) -> Order {
    let at = v["at"].as_i64().unwrap();
    let token = b[if yes { "yes" } else { "no" }]
        .as_str()
        .unwrap()
        .to_string();
    Order {
        id: format!("{at}-{token}-{buy}"),
        day: v["day"].as_str().unwrap().into(),
        token,
        label: b["label"].as_str().unwrap().into(),
        yes,
        buy,
        qty,
        limit,
        at,
        due: at + delay * 1000,
        epoch: book(b, yes)["epoch"].as_i64().unwrap_or(0),
        budget: None,
    }
}
fn choose(v: &Value, l: &Ledger, c: &Config) -> Option<Order> {
    if v["blocks"].as_array()?.len() > 0 {
        return None;
    }
    let ps = probabilities(v);
    let labels = names(v);
    if ps.len() != labels.len() {
        return None;
    }
    let day = v["day"].as_str()?;
    let held = score(&l.active, day, &labels, &ps, c.risk_weight);
    let mut best: Option<(f64, Order)> = None;
    for b in v["bands"].as_array()? {
        for yes in [true, false] {
            if b["open"] != true || book(b, yes)["tradable"] != true || b["fee"].as_f64().is_none()
            {
                continue;
            }
            let token = b[if yes { "yes" } else { "no" }].as_str()?;
            let min = b["min"].as_f64()?.ceil() as i64;
            if let Some(lot) = l.active.pos.get(token).filter(|l| l.qty >= min) {
                for q in min..=lot.qty {
                    let mut o = order(v, b, yes, false, q, 0, c.delay_seconds);
                    let fill = sweep(b, &o, &l.used);
                    if fill.qty < q {
                        break;
                    }
                    let mut a = l.active.clone();
                    let pnl = change(
                        &mut a,
                        &o,
                        q,
                        fill.gross,
                        fill.fee + micros(c.latency_cost) * q,
                    )
                    .ok()?;
                    if pnl <= 0 || !risk(&a, c) {
                        continue;
                    }
                    let advantage = score(&a, day, &labels, &ps, c.risk_weight) - held;
                    if advantage <= c.exit_edge * q as f64 {
                        continue;
                    }
                    o.limit = fill.worst;
                    if best.as_ref().is_none_or(|(s, _)| advantage > *s) {
                        best = Some((advantage, o))
                    }
                }
            }
        }
    }
    if let Some((_, order)) = best {
        return Some(order);
    }
    let budget = c.order_budget * UNIT;
    for (i, b) in v["bands"].as_array()?.iter().enumerate() {
        for yes in [true, false] {
            if b["open"] != true || book(b, yes)["tradable"] != true || b["fee"].as_f64().is_none()
            {
                continue;
            }
            let prob = if yes {
                v["calibration"]["lo"][i].as_f64()?
            } else {
                1. - v["calibration"]["hi"][i].as_f64()?
            };
            let max = micros(prob - c.entry_edge - c.latency_cost);
            let Some((first, _)) = levels(b, yes, true).next() else {
                continue;
            };
            if first <= 0 || first > max {
                continue;
            }
            let min = b["min"].as_f64()?.ceil() as i64;
            let mut o = order(
                v,
                b,
                yes,
                true,
                (budget / first).min(10000),
                max,
                c.delay_seconds,
            );
            o.budget = Some(budget);
            let depth = sweep(b, &o, &l.used);
            for q in (min..=depth.qty).rev() {
                o.qty = q;
                let fill = sweep(b, &o, &l.used);
                let amount = fill.gross + fill.fee;
                if amount > budget {
                    continue;
                }
                let edge = prob - usd(amount) / q as f64 - c.latency_cost;
                if edge + 1e-9 < c.entry_edge {
                    continue;
                }
                let mut a = l.active.clone();
                let mut h = l.hold.clone();
                if change(&mut a, &o, q, fill.gross, fill.fee).is_err()
                    || change(&mut h, &o, q, fill.gross, fill.fee).is_err()
                    || !risk(&a, c)
                    || !risk(&h, c)
                {
                    continue;
                }
                o.limit = fill.worst;
                if best.as_ref().is_none_or(|(v, _)| edge > *v) {
                    best = Some((edge, o.clone()))
                }
                break;
            }
        }
    }
    best.map(|(_, o)| o)
}
fn record(
    c: &Connection,
    kind: &str,
    o: &Order,
    ts: i64,
    fill: &Match,
    pnl: i64,
    action: &str,
) -> Result<()> {
    c.execute(
        "INSERT INTO fills VALUES(?,?,?,?,?,?,?,?,?,?)",
        params![
            format!("{kind}-{}-{action}", o.id),
            kind,
            o.day,
            ts,
            action,
            o.token,
            fill.qty,
            fill.gross,
            fill.fee,
            pnl
        ],
    )?;
    Ok(())
}
fn execute(c: &Connection, v: &Value, l: &mut Ledger, cfg: &Config, o: &Order) -> Result<String> {
    let now = v["at"].as_i64().unwrap();
    let Some(b) = v["bands"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|b| b[if o.yes { "yes" } else { "no" }] == o.token)
    else {
        return Ok("资产停止订阅".into());
    };
    if now - o.due > 2500
        || b["open"] != true
        || book(b, o.yes)["tradable"] != true
        || book(b, o.yes)["epoch"] != o.epoch
    {
        return Ok("送达超时、盘口断档或停收订单".into());
    }
    let mut arriving = o.clone();
    if arriving.buy {
        let cap = cfg.order_budget * UNIT;
        arriving.budget = Some(arriving.budget.unwrap_or(cap).min(cap));
    }
    let fill = sweep(b, &arriving, &l.used);
    if fill.qty == 0 {
        return Ok("限价内无深度".into());
    }
    let mut active = l.active.clone();
    let pnl = change(&mut active, o, fill.qty, fill.gross, fill.fee)?;
    if !risk(&active, cfg) {
        return Ok("送达时超过组合限额".into());
    }
    if o.buy {
        let mut hold = l.hold.clone();
        change(&mut hold, o, fill.qty, fill.gross, fill.fee)?;
        if !risk(&hold, cfg) {
            return Ok("对照组超过限额".into());
        }
        l.hold = hold;
        record(c, "hold", o, now, &fill, 0, "BUY")?
    }
    l.active = active;
    record(
        c,
        "active",
        o,
        now,
        &fill,
        pnl,
        if o.buy { "BUY" } else { "SELL" },
    )?;
    for (key, vol, q) in &fill.levels {
        let x = l.used.entry(key.clone()).or_default();
        x.quoted = *vol;
        x.used += q;
    }
    Ok(format!("已模拟成交 {} 份", fill.qty))
}
fn settle(c: &Connection, v: &Value, l: &mut Ledger, winner: &str) -> Result<()> {
    let day = v["day"].as_str().unwrap();
    if l.settled.contains(day) {
        return Ok(());
    }
    for (kind, a) in [("active", &mut l.active), ("hold", &mut l.hold)] {
        for (token, lot) in &mut a.pos {
            if lot.day != day || lot.qty <= 0 {
                continue;
            }
            let payout = gain_if(lot, winner);
            let pnl = payout - lot.cost;
            a.cash += payout;
            a.profit += pnl;
            c.execute(
                "INSERT INTO fills VALUES(?,?,?,?,?,?,?,?,?,?)",
                params![
                    format!("settle-{kind}-{day}-{token}"),
                    kind,
                    day,
                    v["at"].as_i64(),
                    "SETTLE",
                    token,
                    lot.qty,
                    payout,
                    0,
                    pnl
                ],
            )?;
            lot.qty = 0;
            lot.cost = 0;
        }
    }
    l.settled.insert(day.to_string());
    Ok(())
}
pub fn step(c: &Connection, v: &mut Value, cfg: &Config) -> Result<()> {
    let mut l = load(c, cfg)?;
    let original = serde_json::to_string(&l)?;
    for b in v["bands"].as_array().into_iter().flatten() {
        for yes in [true, false] {
            let token = b[if yes { "yes" } else { "no" }].as_str().unwrap_or("");
            for buy in [true, false] {
                let prefix = format!("{token}:{buy}:");
                if book(b, yes)["tradable"] != true {
                    continue;
                }
                let sizes: BTreeMap<_, _> = levels(b, yes, buy).collect();
                l.used.retain(|key, x| {
                    let Some(t) = key.strip_prefix(&prefix) else {
                        return true;
                    };
                    let volume = t
                        .parse::<i64>()
                        .ok()
                        .and_then(|p| sizes.get(&p).copied())
                        .unwrap_or(0);
                    x.used = x.used.min(volume);
                    x.quoted = volume;
                    x.used > 0
                });
            }
        }
    }
    if let Some(w) = v["settlement"]["platform"].as_str() {
        settle(c, v, &mut l, w)?;
    }
    let day = v["day"].as_str().unwrap();
    let ts = v["at"].as_i64().unwrap();
    if let Some(o) = l.pending.clone().filter(|o| o.day == day && o.due <= ts) {
        let result = execute(c, v, &mut l, cfg, &o)?;
        l.pending = None;
        c.execute(
            "UPDATE signals SET payload=? WHERE id=?",
            params![json!({"order":o,"result":result}).to_string(), o.id],
        )?;
    }
    if l.pending.is_none()
        && !l.settled.contains(day)
        && let Some(o) = choose(v, &l, cfg)
    {
        c.execute(
            "INSERT OR IGNORE INTO signals VALUES(?,?,?,?)",
            params![
                o.id,
                day,
                ts,
                json!({"order":o,"result":"等待模拟送达"}).to_string()
            ],
        )?;
        l.pending = Some(o);
    }
    let new = serde_json::to_string(&l)?;
    if new != original {
        c.execute(
            "INSERT INTO ledger VALUES('main',?) ON CONFLICT(k) DO UPDATE SET state=excluded.state",
            params![new],
        )?;
    }
    v["paper"] = json!({"active":l.active,"hold":l.hold,"pending":l.pending});
    Ok(())
}
pub fn due(c: &Connection, cfg: &Config, ts: i64) -> Result<Option<String>> {
    Ok(load(c, cfg)?.pending.filter(|o| o.due <= ts).map(|o| o.day))
}

pub fn outstanding(c: &Connection, cfg: &Config) -> Result<BTreeSet<String>> {
    let ledger = load(c, cfg)?;
    Ok(ledger
        .active
        .pos
        .values()
        .chain(ledger.hold.pos.values())
        .filter(|lot| lot.qty > 0)
        .map(|lot| lot.day.clone())
        .chain(ledger.pending.map(|order| order.day))
        .collect())
}
