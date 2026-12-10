use crate::{
    domain::{self, Band},
    feeds::{App, Book, StreamState, UNIT},
    store,
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{net::SocketAddr, path::Path, process::Stdio, time::Duration};
use tokio::io::AsyncWriteExt;

const SIGNER: &str = ".tools/trading/Scripts/python.exe";
const KEYS: [&str; 6] = [
    "POLY_API_KEY",
    "POLY_API_SECRET",
    "POLY_API_PASSPHRASE",
    "POLY_SIGNING_KEY",
    "POLY_SIGNATURE_TYPE",
    "POLY_FUNDER",
];

fn enabled(app: &App) -> bool {
    configured(app) && std::env::var("POLY_MANUAL_LIVE").as_deref() == Ok("1")
}

fn configured(app: &App) -> bool {
    app.cfg
        .bind
        .parse::<SocketAddr>()
        .is_ok_and(|addr| addr.ip().is_loopback())
        && KEYS
            .iter()
            .all(|name| std::env::var(name).is_ok_and(|v| !v.trim().is_empty()))
        && Path::new(SIGNER).is_file()
}

fn same_origin(headers: &HeaderMap, bind: &str) -> bool {
    let Ok(address) = bind.parse::<SocketAddr>() else {
        return false;
    };
    address.ip().is_loopback()
        && headers.get("host").and_then(|v| v.to_str().ok()) == Some(bind)
        && headers.get("origin").and_then(|v| v.to_str().ok())
            == Some(format!("http://{bind}").as_str())
}

fn online(stream: &StreamState, now: i64) -> bool {
    stream.online && (0..25_000).contains(&(now - stream.beat))
}
fn book<'a>(stream: &'a StreamState, token: &str, now: i64) -> (Option<&'a Book>, &'static str) {
    if online(stream, now)
        && let Some(book) = stream
            .live
            .get(token)
            .filter(|book| book.epoch == stream.epoch)
    {
        return (Some(book), "WS");
    }
    if let Some(book) = stream
        .rest
        .get(token)
        .filter(|book| (0..70_000).contains(&(now - book.received)))
    {
        return (Some(book), "REST");
    }
    (None, "unavailable")
}

fn view(stream: &StreamState, token: &str, now: i64) -> Value {
    let (book, source) = book(stream, token, now);
    let level = |(price, qty): (&i64, &i64)| {
        json!([*price as f64 / UNIT as f64, *qty as f64 / UNIT as f64])
    };
    json!({"token":token,"source":source,"received":book.map(|b|b.received),"bids":book.into_iter().flat_map(|b|b.bids.iter().rev().take(10)).map(level).collect::<Vec<_>>(),"asks":book.into_iter().flat_map(|b|b.asks.iter().take(10)).map(level).collect::<Vec<_>>()})
}

fn market(app: &App, day: &str, now: i64) -> Result<Option<(Vec<Band>, String)>> {
    store::load(&app.db.lock().unwrap(), "gamma", day, now)?
        .map(|raw| domain::bands(&raw.value))
        .transpose()
}

fn dashboard(app: &App) -> Result<Value> {
    let now = domain::now();
    let mut days = Vec::new();
    for offset in [0, 1] {
        let day = domain::days(now, offset);
        let mut bands = Vec::new();
        let mut status = "等待市场发现";
        match market(app, &day, now) {
            Ok(Some((markets, _))) => {
                let stream = app.stream.lock().unwrap();
                for band in markets {
                    bands.push(json!({"label":band.label,"open":band.open,"tick":band.tick,"min":band.min,"yes":view(&stream,&band.yes,now),"no":view(&stream,&band.no,now)}));
                }
                status = "已发现";
            }
            Err(_) => status = "市场暂无法解析",
            _ => {}
        }
        days.push(json!({"day":day,"status":status,"bands":bands}));
    }
    let db = app.db.lock().unwrap();
    let mut stmt=db.prepare("SELECT created,stage,order_json,receipt,id FROM manual_tickets WHERE stage!='preview' ORDER BY created DESC LIMIT 12")?;
    let history=stmt.query_map([],|row|Ok(json!({"id":row.get::<_,String>(4)?,"at":row.get::<_,i64>(0)?,"stage":row.get::<_,String>(1)?,"order":serde_json::from_str::<Value>(&row.get::<_,String>(2)?).unwrap_or(Value::Null),"receipt":row.get::<_,Option<String>>(3)?.and_then(|v|serde_json::from_str::<Value>(&v).ok())})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(
        json!({"at":now,"days":days,"enabled":enabled(app),"can_lookup":configured(app),"max_buy":app.cfg.order_budget,"daily_buy_cap":app.cfg.day_limit,"history":history}),
    )
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ticket {
    day: String,
    token: String,
    side: String,
    price: String,
    shares: u32,
}
#[derive(Deserialize)]
struct Confirm {
    id: String,
}

fn price_units(value: &str) -> Result<i64> {
    let (whole, fraction) = value.split_once('.').context("限价请用 0.01 这类小数")?;
    ensure!(
        whole == "0"
            && (1..=4).contains(&fraction.len())
            && fraction.bytes().all(|v| v.is_ascii_digit()),
        "限价应大于 0、小于 1，最多四位小数"
    );
    let price = fraction.parse::<i64>()? * 10_i64.pow(6 - fraction.len() as u32);
    ensure!(price > 0, "限价须大于零");
    Ok(price)
}

fn check(app: &App, ticket: &Ticket) -> Result<Value> {
    let now = domain::now();
    ensure!(
        [domain::days(now, 0), domain::days(now, 1)].contains(&ticket.day),
        "仅支持上海今日、明日市场"
    );
    ensure!(["BUY", "SELL"].contains(&ticket.side.as_str()), "方向无效");
    let (bands, rule) = market(app, &ticket.day, now)?.context("市场不存在")?;
    ensure!(rule == "awc-metar-v1", "未核对的结算规则");
    let band = bands
        .iter()
        .find(|b| b.yes == ticket.token || b.no == ticket.token)
        .context("资产不属于所选市场")?;
    ensure!(
        band.open && f64::from(ticket.shares) >= band.min && ticket.shares <= 1000,
        "合约已关闭或份数超出范围"
    );
    let price = price_units(&ticket.price)?;
    let tick = (band.tick * UNIT as f64).round() as i64;
    ensure!(tick > 0 && price % tick == 0, "限价不符合最小变动单位");
    let rate = band
        .fee
        .filter(|v| (0.0..=1.0).contains(v))
        .context("缺少已知费率")?;
    let fee_unit = (rate * price as f64 * (1. - price as f64 / UNIT as f64)).ceil() as i64;
    let ceiling = (price + fee_unit) * i64::from(ticket.shares);
    ensure!(
        ticket.side != "BUY" || ceiling <= app.cfg.order_budget * UNIT,
        "超过单笔含费买入上限"
    );
    let stream = app.stream.lock().unwrap();
    let (current, source) = book(&stream, &ticket.token, now);
    ensure!(source == "WS", "订单簿未同步，不能委托");
    let current = current.unwrap();
    let depth = if ticket.side == "BUY" {
        current
            .asks
            .range(..=price)
            .map(|(_, qty)| *qty)
            .sum::<i64>()
    } else {
        current
            .bids
            .range(price..)
            .map(|(_, qty)| *qty)
            .sum::<i64>()
    };
    Ok(
        json!({"day":ticket.day,"label":band.label,"outcome":if ticket.token==band.yes{"YES"}else{"NO"},"side":ticket.side,"price":ticket.price,"shares":ticket.shares,"tick":band.tick,"spend_cap":if ticket.side=="BUY"{Some(ceiling)}else{None},"available":depth as f64/UNIT as f64}),
    )
}

fn preview(app: &App, headers: &HeaderMap, ticket: &Ticket) -> Result<Value> {
    ensure!(same_origin(headers, &app.cfg.bind), "仅限本机同源操作");
    let info = check(app, ticket)?;
    let now = domain::now();
    let expires = now + 45_000;
    let db = app.db.lock().unwrap();
    db.execute(
        "DELETE FROM manual_tickets WHERE stage='preview' AND expires<?",
        [now],
    )?;
    let id:String=db.query_row("INSERT INTO manual_tickets VALUES(lower(hex(randomblob(24))),?,?,'preview',?,?) RETURNING id",params![now,expires,serde_json::to_string(ticket)?,json!({"quoted":info["spend_cap"].as_i64().unwrap_or(0)}).to_string()],|r|r.get(0))?;
    Ok(json!({"id":id,"expires":expires,"enabled":enabled(app),"info":info}))
}

fn signing_route(event: &Value, token: &str) -> Result<&'static str> {
    for market in event["markets"].as_array().context("市场元数据不存在")? {
        let tokens = domain::string_list(&market["clobTokenIds"]);
        let Some(index) = tokens.iter().position(|value| value == token) else {
            continue;
        };
        ensure!(
            market["acceptingOrders"] == true && market["closed"] != true,
            "交易所已停收委托"
        );
        let positions = domain::string_list(&market["positionIds"]);
        match market["version"].as_str() {
            Some("v2")
                if positions
                    .get(index)
                    .is_some_and(|position| position == token) =>
            {
                return Ok("position_id");
            }
            None | Some("v1") if positions.is_empty() => return Ok("token_id"),
            _ => anyhow::bail!("市场版本或签名资产未确认"),
        }
    }
    anyhow::bail!("最新市场数据中未找到委托资产")
}

async fn submit(app: &App, headers: &HeaderMap, id: &str) -> Result<Value> {
    ensure!(
        same_origin(headers, &app.cfg.bind) && enabled(app),
        "实盘未启用或请求非本机同源"
    );
    let row: Option<String> = app
        .db
        .lock()
        .unwrap()
        .query_row(
            "SELECT order_json FROM manual_tickets WHERE id=? AND stage='preview' AND expires>=?",
            params![id, domain::now()],
            |r| r.get(0),
        )
        .optional()?;
    let ticket: Ticket = serde_json::from_str(&row.context("预览已过期或已用过")?)?;
    let geo: Value = app
        .net
        .get("https://polymarket.com/api/geoblock")
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .context("地区资格暂无法验证")?
        .error_for_status()?
        .json()
        .await?;
    ensure!(geo["blocked"] == false, "当前地区不允许下单或资格未确认");
    let slug = domain::slug(&ticket.day)?;
    let event: Value = app
        .net
        .get(format!(
            "https://gamma-api.polymarket.com/events/slug/{slug}"
        ))
        .timeout(Duration::from_secs(5))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let route = signing_route(&event, &ticket.token)?;
    store::save_raw(&app.db, "gamma", &ticket.day, domain::now(), &event)?;
    let info = check(app, &ticket)?;
    {
        let mut db = app.db.lock().unwrap();
        let tx = db.transaction()?;
        let spent:i64=tx.query_row("SELECT coalesce(sum(json_extract(receipt,'$.reserved')),0) FROM manual_tickets WHERE created>=? AND stage!='preview'",[domain::now()-86_400_000],|r|r.get(0))?;
        let reserved = info["spend_cap"].as_i64().unwrap_or(0);
        ensure!(
            reserved == 0 || spent + reserved <= app.cfg.day_limit * UNIT,
            "超过滚动 24 小时买入上限"
        );
        ensure!(tx.execute("UPDATE manual_tickets SET stage='sending',receipt=? WHERE id=? AND stage='preview' AND expires>=? AND json_extract(receipt,'$.quoted')>=?",params![json!({"reserved":reserved}).to_string(),id,domain::now(),reserved])?==1,"预览已使用、过期或费用已变化；请重新核对");
        tx.commit()?;
    }
    let mut payload = serde_json::to_value(&ticket)?;
    payload["operation"] = json!("submit");
    payload["identifier"] = json!(route);
    payload["ticket_id"] = json!(id);
    payload["database"] = json!(app.cfg.database);
    let outcome = run_helper(&payload)
        .await
        .unwrap_or_else(|_| json!({"stage":"unknown","reason":"unconfirmed"}));
    finish_submission(&app.db.lock().unwrap(), id, &outcome)
}

fn finish_submission(db: &rusqlite::Connection, id: &str, outcome: &Value) -> Result<Value> {
    let stage = outcome["stage"]
        .as_str()
        .filter(|s| ["accepted", "rejected", "not_sent"].contains(s))
        .unwrap_or("unknown");
    let mut update = json!({"order_id":outcome["order_id"],"status":outcome["status"],"reason":outcome["reason"]});
    if matches!(stage, "rejected" | "not_sent") {
        update["reserved"] = json!(0);
    }
    db.execute("UPDATE manual_tickets SET stage=?,receipt=json_patch(receipt,?) WHERE id=? AND stage='sending'",params![stage,update.to_string(),id])?;
    let (current, receipt): (String, String) = db.query_row(
        "SELECT stage,receipt FROM manual_tickets WHERE id=?",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(json!({"stage":current,"receipt":serde_json::from_str::<Value>(&receipt)?}))
}

async fn reconcile(app: &App, headers: &HeaderMap, id: &str) -> Result<Value> {
    ensure!(
        same_origin(headers, &app.cfg.bind) && configured(app),
        "只读核对需要本机账户配置"
    );
    let (order,lookup_id):(String,String)=app.db.lock().unwrap().query_row("SELECT order_json,coalesce(json_extract(receipt,'$.order_id'),json_extract(receipt,'$.lookup_id')) FROM manual_tickets WHERE id=? AND stage IN ('unknown','accepted','sending')",[id],|row|Ok((row.get(0)?,row.get(1)?))).context("没有可核对的订单号，请在平台账户中核对")?;
    let mut payload: Value = serde_json::from_str(&order)?;
    payload["operation"] = json!("lookup");
    payload["lookup_id"] = json!(lookup_id);
    let found = run_helper(&payload)
        .await
        .context("查询不可用；保留原回执和额度，不重发")?;
    ensure!(
        found["found"] == true && found["order_id"] == lookup_id,
        "未获得匹配的订单；保留原回执和额度，不重发"
    );
    let update = json!({"order_id":lookup_id,"status":found["status"],"checked_at":domain::now(),"reason":null});
    let changed=app.db.lock().unwrap().execute("UPDATE manual_tickets SET stage='accepted',receipt=json_patch(receipt,?) WHERE id=? AND stage IN ('unknown','accepted','sending')",params![update.to_string(),id])?;
    ensure!(changed == 1, "回执已更新，请刷新核对");
    Ok(json!({"stage":"accepted","receipt":update}))
}

async fn run_helper(payload: &Value) -> Result<Value> {
    let mut child = tokio::process::Command::new(SIGNER)
        .args(["-I", "scripts/manual_order.py"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let mut input = child.stdin.take().context("failed to open signer")?;
    input.write_all(&serde_json::to_vec(payload)?).await?;
    drop(input);
    let output = tokio::time::timeout(Duration::from_secs(18), child.wait_with_output()).await??;
    ensure!(output.status.success(), "签名进程退出");
    Ok(serde_json::from_slice(&output.stdout)?)
}

fn reply(result: Result<Value>) -> Response {
    match result {
        Ok(v) => Json(v).into_response(),
        Err(error) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":error.to_string()})),
        )
            .into_response(),
    }
}
pub fn routes() -> Router<App> {
    Router::new()
        .route("/desk",get(||async{([("x-frame-options","DENY"),("content-security-policy","frame-ancestors 'none'; form-action 'self'; base-uri 'none'")],Html(include_str!("../ui/desk.html")))}))
        .route("/api/desk",get(|State(app):State<App>|async move{reply(dashboard(&app))}))
        .route("/api/manual/preview",post(|State(app):State<App>,headers:HeaderMap,Json(ticket):Json<Ticket>|async move{reply(preview(&app,&headers,&ticket))}))
        .route("/api/manual/confirm",post(|State(app):State<App>,headers:HeaderMap,Json(body):Json<Confirm>|async move{reply(submit(&app,&headers,&body.id).await)}))
        .route("/api/manual/reconcile",post(|State(app):State<App>,headers:HeaderMap,Json(body):Json<Confirm>|async move{reply(reconcile(&app,&headers,&body.id).await)}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn receipt_classification_preserves_or_releases_reserved_cash() {
        let handle = store::open(":memory:").unwrap();
        let db = handle.lock().unwrap();
        for (stage, expected) in [
            ("rejected", 0),
            ("not_sent", 0),
            ("unknown", 2012000),
            ("accepted", 2012000),
        ] {
            db.execute(
                "INSERT INTO manual_tickets VALUES(?,0,0,'sending','{}',?)",
                params![
                    stage,
                    json!({"reserved":2012000,"lookup_id":"signed-hash"}).to_string()
                ],
            )
            .unwrap();
            let result = finish_submission(&db, stage, &json!({"stage":stage})).unwrap();
            assert_eq!(result["receipt"]["lookup_id"], "signed-hash");
            assert_eq!(result["receipt"]["reserved"], expected);
            assert_eq!(result["stage"], stage);
        }
        let result = finish_submission(&db, "accepted", &json!({"stage":"unknown"})).unwrap();
        assert_eq!(result["stage"], "accepted");
        assert_eq!(result["receipt"]["reserved"], 2012000);
    }
    #[test]
    fn v2_uses_the_matching_position_and_unrecognized_version_is_blocked() {
        let mut event = json!({"markets":[{"acceptingOrders":true,"clobTokenIds":"[\"123\",\"124\"]","positionIds":["123","124"],"version":"v2"}]});
        assert_eq!(signing_route(&event, "124").unwrap(), "position_id");
        event["markets"][0]["positionIds"] = json!(["124", "123"]);
        assert!(signing_route(&event, "124").is_err());
        event["markets"][0]["version"] = json!("unexpected");
        assert!(signing_route(&event, "123").is_err());
    }
    #[test]
    fn fixed_price_is_exact_and_bounded() {
        assert_eq!(price_units("0.5678").unwrap(), 567800);
        for invalid in ["0", "0.00", "1.0", "-0.10", "0.12345", "0.1e2", "NaN"] {
            assert!(price_units(invalid).is_err());
        }
    }
    #[test]
    fn local_confirmation_requires_origin_and_loopback_host() {
        let mut headers = HeaderMap::new();
        headers.insert("host", "127.0.0.1:18792".parse().unwrap());
        assert!(!same_origin(&headers, "127.0.0.1:18792"));
        headers.insert("origin", "http://unrelated.example".parse().unwrap());
        assert!(!same_origin(&headers, "127.0.0.1:18792"));
        headers.insert("origin", "http://127.0.0.1:18792".parse().unwrap());
        assert!(same_origin(&headers, "127.0.0.1:18792"));
        assert!(!same_origin(&headers, "0.0.0.0:18792"));
    }
    #[test]
    fn stale_ws_cannot_be_used_as_live_and_depth_is_sorted() {
        let mut stream = StreamState {
            online: true,
            beat: 100_000,
            epoch: 7,
            ..Default::default()
        };
        let mut latest = Book {
            epoch: 7,
            received: 100_000,
            ..Default::default()
        };
        for price in 1..14 {
            latest.bids.insert(price * 10_000, UNIT);
            latest.asks.insert(price * 10_000, UNIT);
        }
        stream.live.insert("asset".into(), latest.clone());
        stream.rest.insert("asset".into(), latest);
        let rendered = view(&stream, "asset", 100_001);
        assert_eq!(rendered["bids"].as_array().unwrap().len(), 10);
        assert_eq!(rendered["bids"][0][0], 0.13);
        assert_eq!(rendered["asks"][0][0], 0.01);
        assert_eq!(book(&stream, "asset", 125_001).1, "REST");
        assert_eq!(book(&stream, "asset", 180_001).1, "unavailable");
        stream.epoch = 8;
        assert_eq!(book(&stream, "asset", 100_001).1, "REST");
    }
    #[test]
    fn midnight_rolls_both_markets_in_station_time() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-10T16:00:00Z")
            .unwrap()
            .timestamp_millis();
        assert_eq!(domain::days(now - 1, 0), "2026-12-10");
        assert_eq!(domain::days(now, 0), "2026-12-11");
        assert_eq!(domain::days(now, 1), "2026-12-12");
    }
}
