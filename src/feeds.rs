use crate::{
    domain::*,
    store::{self, Db},
};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{sleep, timeout};
pub const UNIT: i64 = 1_000_000;
#[derive(Default, Clone, Serialize, Deserialize, Debug)]
pub struct Book {
    pub bids: BTreeMap<i64, i64>,
    pub asks: BTreeMap<i64, i64>,
    pub received: i64,
    pub exchange: i64,
    pub epoch: i64,
}
#[derive(Default)]
pub struct StreamState {
    pub ids: BTreeSet<String>,
    pub rest: HashMap<String, Book>,
    pub live: HashMap<String, Book>,
    pub epoch: i64,
    pub beat: i64,
    pub online: bool,
}
#[derive(Clone)]
pub struct App {
    pub db: Db,
    pub net: reqwest::Client,
    pub cfg: Arc<Config>,
    pub stream: Arc<Mutex<StreamState>>,
    pub observation_update: Arc<tokio::sync::Notify>,
}
pub fn fixed(v: &Value) -> Option<i64> {
    num(v).map(|x| (x * UNIT as f64).round() as i64)
}
fn levels(v: &Value) -> BTreeMap<i64, i64> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| Some((fixed(&l["price"])?, fixed(&l["size"])?)))
        .filter(|(p, q)| *p > 0 && *p < UNIT && *q > 0)
        .collect()
}
pub fn parse_book(v: &Value, at: i64, epoch: i64) -> Option<(String, Book)> {
    let id = v["asset_id"].as_str()?;
    v["bids"].as_array()?;
    v["asks"].as_array()?;
    Some((
        id.into(),
        Book {
            bids: levels(&v["bids"]),
            asks: levels(&v["asks"]),
            received: at,
            exchange: num(&v["timestamp"]).unwrap_or(0.) as i64,
            epoch,
        },
    ))
}
pub fn apply_message(books: &mut HashMap<String, Book>, v: &Value, at: i64, epoch: i64) {
    if let Some(arr) = v.as_array() {
        for e in arr {
            apply_message(books, e, at, epoch)
        }
        return;
    }
    match v["event_type"].as_str() {
        Some("book") => {
            if let Some((id, b)) = parse_book(v, at, epoch) {
                books.insert(id, b);
            }
        }
        Some("price_change") => {
            for x in v["price_changes"].as_array().into_iter().flatten() {
                let Some(book) = x["asset_id"].as_str().and_then(|id| books.get_mut(id)) else {
                    continue;
                };
                let ex = num(&v["timestamp"]).unwrap_or(0.) as i64;
                if ex < book.exchange {
                    continue;
                }
                if let (Some(p), Some(q)) = (fixed(&x["price"]), fixed(&x["size"])) {
                    let side = match x["side"].as_str() {
                        Some("BUY") => &mut book.bids,
                        Some("SELL") => &mut book.asks,
                        _ => continue,
                    };
                    if q <= 0 {
                        side.remove(&p);
                    } else {
                        side.insert(p, q);
                    }
                    book.received = at;
                    book.exchange = ex;
                }
            }
        }
        _ => {}
    }
}
pub async fn get(app: &App, url: &str) -> Result<Value> {
    Ok(app
        .net
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}
pub async fn weather(app: App) {
    let mut previous = None;
    loop {
        let result = async {
            let url = format!(
                "https://aviationweather.gov/api/data/metar?ids={}&format=json&hours=72",
                app.cfg.station
            );
            let v = get(&app, &url).await?;
            let n = v.as_array().context("AWC 非数组")?.len();
            ensure!(n > 0, "无观测");
            let received = now();
            store::save_raw(&app.db, "awc", &app.cfg.station, received, &v)?;
            let live = crate::aviation::continuous(previous, received, app.cfg.obs_seconds);
            let mut changed = false;
            for row in v.as_array().unwrap() {
                if row["icaoId"] != app.cfg.station {
                    continue;
                }
                if let (Some(seconds), Some(raw)) = (row["obsTime"].as_i64(), row["rawOb"].as_str())
                {
                    changed |= crate::aviation::observe(
                        &app,
                        "AWC",
                        seconds * 1000,
                        raw,
                        received,
                        None,
                        live,
                        row["metarType"] == "SPECI",
                    )?;
                }
            }
            previous = Some(received);
            if changed {
                app.observation_update.notify_one();
            }
            Ok(format!("{n} 份观测"))
        }
        .await;
        store::health(&app.db, "AWC", now(), result);
        sleep(Duration::from_secs(app.cfg.obs_seconds)).await;
    }
}
pub async fn forecast(app: App, model: &'static str) {
    loop {
        let result=async{let url=format!("https://ensemble-api.open-meteo.com/v1/ensemble?latitude=31.146&longitude=121.8&hourly=temperature_2m&models={model}&forecast_days=4&timezone=Asia%2FShanghai");let v=get(&app,&url).await?;ensure!(v["hourly"]["temperature_2m_member01"].is_array(),"预报缺成员");let mut v=v;v.as_object_mut().unwrap().remove("generationtime_ms");store::save_raw(&app.db,"forecast",model,now(),&v)?;Ok(format!("{} 个小时",v["hourly"]["time"].as_array().unwrap().len()))}.await;
        store::health(&app.db, model, now(), result);
        sleep(Duration::from_secs(app.cfg.forecast_seconds)).await;
    }
}
pub async fn market_one(app: &App, day: &str) -> Result<Vec<String>> {
    let url = format!(
        "https://gamma-api.polymarket.com/events/slug/{}",
        slug(day)?
    );
    let r = app.net.get(url).send().await?;
    if r.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(vec![]);
    }
    let v: Value = r.error_for_status()?.json().await?;
    let ts = now();
    let id = store::save_raw(&app.db, "gamma", day, ts, &v)?;
    let (bands, rule) = bands(&v)?;
    let winners: Vec<_> = bands.iter().filter(|b| b.winner).collect();
    if winners.len() == 1 {
        app.db.lock().unwrap().execute("INSERT INTO labels VALUES(?,?,?,?,?) ON CONFLICT(day) DO UPDATE SET known=CASE WHEN bracket!=excluded.bracket THEN excluded.known ELSE known END,bracket=excluded.bracket,raw_id=excluded.raw_id",params![day,rule,ts,winners[0].label,id])?;
    }
    Ok(bands
        .into_iter()
        .filter(|b| b.open)
        .flat_map(|b| [b.yes, b.no])
        .collect())
}
pub async fn markets(app: App) {
    loop {
        let mut ids = BTreeSet::new();
        let mut errors = Vec::new();
        let mut market_days = (-2..=3)
            .map(|delta| days(now(), delta))
            .collect::<BTreeSet<_>>();
        let backlog = (|| -> Result<BTreeSet<String>> {
            let db = app.db.lock().unwrap();
            let mut days = crate::paper::outstanding(&db, &app.cfg)?;
            let mut query=db.prepare("SELECT DISTINCT date(a.obs/1000,'unixepoch','+8 hours') AS market_day FROM aviation a JOIN aviation_quotes q ON q.report=a.id WHERE q.offset_ms=0 AND json_extract(q.payload,'$.bracket') IS NOT NULL AND NOT EXISTS(SELECT 1 FROM labels l WHERE l.day=date(a.obs/1000,'unixepoch','+8 hours'))")?;
            for day in query.query_map([], |row| row.get::<_, String>(0))? {
                days.insert(day?);
            }
            Ok(days)
        })();
        match backlog {
            Ok(days) => market_days.extend(days),
            Err(err) => errors.push(err.to_string()),
        }
        for day in market_days {
            match market_one(&app, &day).await {
                Ok(tokens) => ids.extend(tokens),
                Err(e) => errors.push(format!("{day}: {e:#}")),
            };
        }
        let count = ids.len();
        if errors.is_empty() {
            app.stream.lock().unwrap().ids = ids;
        } else {
            app.stream.lock().unwrap().ids.extend(ids);
        }
        store::health(
            &app.db,
            "Gamma",
            now(),
            if errors.is_empty() {
                Ok(format!("{count} 个在售方向"))
            } else {
                Err(anyhow::anyhow!(errors.join(", ")))
            },
        );
        sleep(Duration::from_secs(app.cfg.market_seconds)).await;
    }
}
pub async fn rest(app: App) {
    loop {
        let ids: Vec<_> = app.stream.lock().unwrap().ids.iter().cloned().collect();
        if ids.is_empty() {
            sleep(Duration::from_secs(2)).await;
            continue;
        }
        let result = async {
            let mut total = 0;
            for part in ids.chunks(100) {
                let payload: Vec<_> = part.iter().map(|id| json!({"token_id":id})).collect();
                let v: Value = app
                    .net
                    .post("https://clob.polymarket.com/books")
                    .json(&payload)
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?;
                let at = now();
                store::save_raw(&app.db, "clob", "batch", at, &v)?;
                let mut stream = app.stream.lock().unwrap();
                for item in v.as_array().context("invalid order book response")? {
                    if let Some((id, b)) = parse_book(item, at, 0) {
                        stream.rest.insert(id, b);
                        total += 1;
                    }
                }
            }
            ensure!(total > 0, "empty book batch");
            Ok(format!("{total} 个盘口快照"))
        }
        .await;
        store::health(&app.db, "CLOB REST", now(), result);
        sleep(Duration::from_secs(app.cfg.book_seconds)).await;
    }
}
fn archive_frame(app: &App, ts: i64, epoch: i64, v: &Value) -> Result<()> {
    let bytes = store::pack(v)?;
    app.db.lock().unwrap().execute(
        "INSERT INTO book_log(ts,epoch,payload) VALUES(?,?,?)",
        params![ts, epoch, bytes],
    )?;
    Ok(())
}
async fn socket(app: &App, ids: &BTreeSet<String>) -> Result<()> {
    use tokio_tungstenite::tungstenite::Message;
    let (mut ws, _) = timeout(
        Duration::from_secs(15),
        tokio_tungstenite::connect_async("wss://ws-subscriptions-clob.polymarket.com/ws/market"),
    )
    .await??;
    let epoch = now();
    ws.send(Message::Text(
        json!({"type":"market","assets_ids":ids}).to_string().into(),
    ))
    .await?;
    archive_frame(app, epoch, epoch, &json!({"type":"connect","assets":ids}))?;
    {
        let mut s = app.stream.lock().unwrap();
        s.epoch = epoch;
        s.beat = epoch;
        s.online = true;
        s.live.clear();
    }
    let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
    let mut buffered = Vec::new();
    let mut flush = tokio::time::interval(Duration::from_millis(500));
    let reason:Result<()>=async{loop{tokio::select!{
 _=heartbeat.tick()=>{let (changed,age,count)={let s=app.stream.lock().unwrap();(&s.ids!=ids,now()-s.beat,s.live.len())};ensure!(!changed && age<25000,"订阅变动或心跳超时");ws.send(Message::Text("PING".into())).await?;store::health(&app.db,"CLOB WS",now(),Ok(format!("已同步 {count}/{} 个盘口",ids.len())));},
 _=flush.tick()=>{if !buffered.is_empty(){archive_frame(app,now(),epoch,&Value::Array(std::mem::take(&mut buffered)))?;}},
 frame=ws.next()=>{let msg=frame.context("WebSocket 关闭")??;let at=now();
 match msg{Message::Text(text)=>{if text=="PONG"{app.stream.lock().unwrap().beat=at;continue}let v:Value=serde_json::from_str(&text)?;buffered.push(json!([at,v]));let mut s=app.stream.lock().unwrap();s.beat=at;apply_message(&mut s.live,&v,at,epoch);},
 Message::Ping(p)=>{ws.send(Message::Pong(p)).await?;},Message::Close(_)=>bail!("服务端断开"),_=>{}}}
 }}}.await;
    if !buffered.is_empty() {
        archive_frame(app, now(), epoch, &Value::Array(buffered))?;
    }
    reason
}
pub async fn stream(app: App) {
    loop {
        let ids = app.stream.lock().unwrap().ids.clone();
        if ids.is_empty() {
            sleep(Duration::from_secs(2)).await;
            continue;
        }
        let result = socket(&app, &ids).await;
        let ts = now();
        let epoch = {
            let mut s = app.stream.lock().unwrap();
            s.online = false;
            s.live.clear();
            s.epoch
        };
        let _ = archive_frame(&app, ts, epoch, &json!({"type":"disconnect"}));
        store::health(&app.db, "CLOB WS", ts, result.map(|_| "已关闭".to_owned()));
        sleep(Duration::from_secs(3)).await;
    }
}
