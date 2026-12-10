use crate::{
    domain,
    feeds::{App, Book, UNIT},
    store,
};
use anyhow::{Context, Result, ensure};
use chrono::{DateTime, NaiveDateTime};
use futures_util::{SinkExt, StreamExt};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, sleep, sleep_until, timeout};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

pub fn continuous(previous: Option<i64>, now: i64, interval: u64) -> bool {
    previous.is_some_and(|last| (0..=(interval as i64 * 1000 + 30_000)).contains(&(now - last)))
}

fn identity(station: &str, raw: &str, special: bool) -> Option<(String, bool)> {
    let words: Vec<_> = raw
        .trim()
        .trim_end_matches('=')
        .split_whitespace()
        .collect();
    let mut rest = words.as_slice();
    let special = special || rest.first() == Some(&"SPECI");
    if matches!(rest.first(), Some(&"METAR" | &"SPECI")) {
        rest = &rest[1..];
    }
    let body = if rest.first() == Some(&"COR") {
        &rest[1..]
    } else {
        rest
    };
    if body.first() != Some(&station) {
        return None;
    }
    Some((
        format!(
            "{} {}",
            if special { "SPECI" } else { "METAR" },
            rest.join(" ")
        ),
        special,
    ))
}

pub fn observe(
    app: &App,
    source: &str,
    obs: i64,
    raw: &str,
    seen: i64,
    upstream: Option<i64>,
    continuous: bool,
    special: bool,
) -> Result<bool> {
    let station = &app.cfg.station;
    let Some((fingerprint, special)) = identity(station, raw, special) else {
        return Ok(false);
    };
    let live = continuous && (0..=7_200_000).contains(&(seen - obs));
    let temp = if special { None } else { domain::metar(raw) };
    let id = {
        let db = app.db.lock().unwrap();
        if db.execute("INSERT OR IGNORE INTO aviation(source,station,obs,fingerprint,raw,seen,upstream,live,temp) VALUES(?,?,?,?,?,?,?,?,?)",params![source,station,obs,fingerprint,raw,seen,upstream,live,temp])? == 0 { return Ok(false); }
        db.last_insert_rowid()
    };
    if live
        && let Some(value) = temp
        && domain::days(obs, 0) == domain::days(seen, 0)
    {
        let app = app.clone();
        tokio::spawn(async move {
            if let Err(err) = sample_quotes(&app, id, obs, seen, value).await {
                store::health(&app.db, "航空盘口采样", domain::now(), Err(err));
            }
        });
    }
    Ok(live && temp.is_some() && domain::days(obs, 0) == domain::days(seen, 0))
}

fn station_file(text: &str, station: &str) -> Result<(i64, String)> {
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let stamp = NaiveDateTime::parse_from_str(
        lines.next().context("missing NOAA time")?.trim(),
        "%Y/%m/%d %H:%M",
    )?;
    let raw = lines.next().context("missing NOAA report")?.trim();
    ensure!(identity(station, raw, false).is_some(), "station mismatch");
    let expected = stamp.format("%d%H%MZ").to_string();
    ensure!(
        raw.split_whitespace().any(|part| part == expected),
        "report and file timestamps differ"
    );
    Ok((stamp.and_utc().timestamp_millis(), raw.to_owned()))
}

pub async fn noaa_station(app: App) {
    let station = &app.cfg.station;
    let url = format!("https://tgftp.nws.noaa.gov/data/observations/metar/stations/{station}.TXT");
    let interval = app.cfg.obs_seconds.max(60);
    let mut previous = None;
    loop {
        let result = async {
            let body = app
                .net
                .get(&url)
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?;
            let seen = domain::now();
            let (obs, raw) = station_file(&body, station)?;
            observe(
                &app,
                "NOAA TXT",
                obs,
                &raw,
                seen,
                None,
                continuous(previous, seen, interval),
                false,
            )?;
            previous = Some(seen);
            Ok(format!(
                "{station} 观测 {}",
                domain::local(obs).format("%m-%d %H:%M")
            ))
        }
        .await;
        store::health(&app.db, "NOAA TXT", domain::now(), result);
        sleep(Duration::from_secs(interval)).await;
    }
}

fn timestamp(value: &Value) -> Option<i64> {
    Some(
        DateTime::parse_from_rfc3339(value.as_str()?)
            .ok()?
            .timestamp_millis(),
    )
}

async fn sky_session(app: &App, key: &str) -> Result<()> {
    let mut request = format!(
        "wss://data.skyviewor.io/v1/ws/metar?airports={}",
        app.cfg.station
    )
    .into_client_request()?;
    let mut auth =
        format!("Bearer {key}").parse::<tokio_tungstenite::tungstenite::http::HeaderValue>()?;
    auth.set_sensitive(true);
    request.headers_mut().insert("Authorization", auth);
    let (mut socket, _) = timeout(
        Duration::from_secs(15),
        tokio_tungstenite::connect_async(request),
    )
    .await??;
    let mut heartbeat = tokio::time::interval(Duration::from_secs(20));
    let mut awaiting = false;
    let mut deadline = Instant::now();
    store::health(
        &app.db,
        "Skyviewor",
        domain::now(),
        Ok("已订阅机场推送".into()),
    );
    loop {
        tokio::select! {
            _ = sleep_until(deadline), if awaiting => anyhow::bail!("heartbeat timeout"),
            _ = heartbeat.tick() => {
                timeout(Duration::from_secs(5), socket.send(Message::Text(r#"{"action":"ping"}"#.into()))).await??;
                awaiting = true;
                deadline = Instant::now() + Duration::from_secs(15);
            },
            frame = socket.next() => {
                let seen = domain::now();
                match frame.context("stream closed")?? {
                    Message::Text(raw) => {
                        let message: Value = serde_json::from_str(&raw)?;
                        match message["type"].as_str() {
                            Some("pong") => { awaiting = false; store::health(&app.db,"Skyviewor",seen,Ok("推送心跳正常".into())); },
                            Some("new_metar_arrived") => {
                                for row in message["data"].as_array().context("missing reports")? {
                                    if row["icao"] != app.cfg.station { continue; }
                                    let obs = timestamp(&row["obs_time"]).context("invalid observation time")?;
                                    observe(app,"Skyviewor",obs,row["raw_metar"].as_str().context("missing raw report")?,seen,timestamp(&row["arrived_at"]),true,row["report_type"]=="SPECI")?;
                                }
                            },
                            Some("error") => anyhow::bail!("subscription rejected"),
                            _ => {},
                        }
                    },
                    Message::Ping(bytes) => socket.send(Message::Pong(bytes)).await?,
                    Message::Close(Some(frame)) if matches!(u16::from(frame.code), 4403 | 1008) => anyhow::bail!("credentials rejected"),
                    Message::Close(_) => anyhow::bail!("stream closed"),
                    _ => {},
                }
            }
        }
    }
}

pub async fn skyviewor(app: App) {
    let Some(key) = std::env::var("SKYVIEWOR_API_KEY")
        .ok()
        .filter(|v| !v.trim().is_empty())
    else {
        store::health(
            &app.db,
            "Skyviewor",
            domain::now(),
            Err(anyhow::anyhow!("未配置 SKYVIEWOR_API_KEY")),
        );
        return;
    };
    let mut attempts = 0_u32;
    loop {
        let start = Instant::now();
        let Err(err) = sky_session(&app, &key).await else {
            return;
        };
        let status = err
            .downcast_ref::<tokio_tungstenite::tungstenite::Error>()
            .and_then(|e| match e {
                tokio_tungstenite::tungstenite::Error::Http(res) => Some(res.status().as_u16()),
                _ => None,
            });
        let fatal = matches!(status, Some(401 | 403))
            || err.to_string() == "credentials rejected"
            || err.to_string() == "subscription rejected";
        if start.elapsed() > Duration::from_secs(60) {
            attempts = 0;
        }
        attempts = attempts.saturating_add(1);
        store::health(
            &app.db,
            "Skyviewor",
            domain::now(),
            Err(anyhow::anyhow!(
                "推送断开，HTTP {:?}，连续失败 {} 次",
                status,
                attempts
            )),
        );
        if fatal || (status == Some(429) && attempts >= 8) {
            return;
        }
        sleep(Duration::from_millis(
            (1_u64 << attempts.min(5)) * 1000 + domain::now().rem_euclid(499) as u64,
        ))
        .await;
    }
}

fn depth(book: &Book, budget: i64, rate: f64, min: f64) -> Value {
    let mut quantity = 0;
    let mut spent = 0;
    for (&price, &volume) in &book.asks {
        let probability = price as f64 / UNIT as f64;
        let fee = (rate * probability * (1. - probability) * UNIT as f64).round() as i64;
        let count = (volume / UNIT).min((budget - spent) / (price + fee));
        quantity += count;
        spent += count * (price + fee);
    }
    if (quantity as f64) < min {
        quantity = 0;
        spent = 0;
    }
    json!({"status":"ok","shares":quantity,"cost":spent as f64/UNIT as f64,"avg":(quantity>0).then(||spent as f64 / UNIT as f64 / quantity as f64),"book_at":book.received})
}

async fn sample_quotes(app: &App, id: i64, obs: i64, seen: i64, value: f64) -> Result<()> {
    let event = store::load(
        &app.db.lock().unwrap(),
        "gamma",
        &domain::days(obs, 0),
        seen,
    )?;
    let band = event
        .and_then(|e| domain::bands(&e.value).ok())
        .filter(|(_, rule)| rule == "awc-metar-v1")
        .and_then(|(bands, _)| {
            bands
                .into_iter()
                .find(|b| b.contains(domain::round_temp(value)) && b.open)
        });
    for offset in [0, 2000, 5000, 30000] {
        sleep(Duration::from_millis(
            (seen + offset - domain::now()).max(0) as u64,
        ))
        .await;
        let (at, payload) = {
            let stream = app.stream.lock().unwrap();
            let at = domain::now();
            let payload = if !(0..=750).contains(&(at - seen - offset)) {
                json!({"status":"late"})
            } else if let Some(band) = &band {
                if let (Some(rate), Some(book)) = (band.fee, stream.live.get(&band.yes))
                    && rate.is_finite()
                    && rate >= 0.
                    && stream.online
                    && stream.epoch == book.epoch
                    && at - stream.beat < 25000
                {
                    depth(book, app.cfg.order_budget * UNIT, rate, band.min)
                } else {
                    json!({"status":"no_live_book_or_fee"})
                }
            } else {
                json!({"status":"no_open_market"})
            };
            (at, payload)
        };
        let record = json!({"bracket":band.as_ref().map(|b|&b.label),"budget":app.cfg.order_budget,"quote":payload});
        app.db.lock().unwrap().execute(
            "INSERT OR IGNORE INTO aviation_quotes VALUES(?,?,?,?)",
            params![id, offset, at, record.to_string()],
        )?;
    }
    Ok(())
}

fn settled_profit(sample: &Value, winner: Option<&str>) -> Option<f64> {
    let winner = winner?;
    let bracket = sample["bracket"].as_str()?;
    let quote = &sample["quote"];
    if quote["status"] != "ok" {
        return None;
    }
    let payout = if bracket == winner {
        quote["shares"].as_i64()? as f64
    } else {
        0.
    };
    Some(payout - quote["cost"].as_f64()?)
}

pub fn recent(db: &Connection, day: Option<&str>) -> Result<Value> {
    let start = day
        .map(|day| chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d"))
        .transpose()?
        .map(|date| {
            date.and_hms_opt(0, 0, 0)
                .unwrap()
                .and_utc()
                .timestamp_millis()
                - 28_800_000
        });
    let mut reports = db.prepare("SELECT a.id,a.source,a.station,a.obs,a.raw,a.seen,a.upstream,a.live,a.temp,CASE WHEN a.live AND b.live THEN b.seen-a.seen END,l.bracket FROM aviation a LEFT JOIN aviation b ON a.source!='AWC' AND b.source='AWC' AND a.station=b.station AND a.obs=b.obs AND a.fingerprint=b.fingerprint LEFT JOIN labels l ON l.day=date(a.obs/1000,'unixepoch','+8 hours') AND l.rule='awc-metar-v1' WHERE (?1 IS NULL OR (a.obs>=?1 AND a.obs<?1+86400000)) ORDER BY a.obs DESC,a.seen DESC,a.id DESC LIMIT ?2")?;
    let mut quotes = db.prepare(
        "SELECT offset_ms,sampled,payload FROM aviation_quotes WHERE report=? ORDER BY offset_ms",
    )?;
    let rows = reports.query_map(params![start,if start.is_some(){1000}else{100}],|r| {
        let id:i64 = r.get(0)?;
        let winner:Option<String> = r.get(10)?;
        let samples=quotes.query_map([id],|q| {
            let sample = serde_json::from_str::<Value>(&q.get::<_,String>(2)?).unwrap_or(Value::Null);
            Ok(json!({"offset_ms":q.get::<_,i64>(0)?,"sampled":q.get::<_,i64>(1)?,"pnl":settled_profit(&sample,winner.as_deref()),"data":sample}))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"source":r.get::<_,String>(1)?,"station":r.get::<_,String>(2)?,"obs":r.get::<_,i64>(3)?,"raw":r.get::<_,String>(4)?,"seen":r.get::<_,i64>(5)?,"upstream":r.get::<_,Option<i64>>(6)?,"live":r.get::<_,bool>(7)?,"temp":r.get::<_,Option<f64>>(8)?,"lead_ms":r.get::<_,Option<i64>>(9)?,"winner":winner,"samples":samples}))
    })?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn station_file_accepts_only_the_same_station_and_time() {
        let text = "2026/12/10 03:00\nZSPD 100300Z 02002MPS 9999 10/09 Q1019=";
        assert!(station_file(text, "ZSPD").is_ok());
        assert!(station_file(text, "ZBAA").is_err());
        assert!(station_file(&text.replace("03:00", "04:00"), "ZSPD").is_err());
    }

    #[test]
    fn matches_only_live_receipts_of_identical_versions() {
        let app = App {
            cfg: std::sync::Arc::new(toml::from_str(include_str!("../config.toml")).unwrap()),
            db: store::open(":memory:").unwrap(),
            net: reqwest::Client::new(),
            stream: Default::default(),
            observation_update: Default::default(),
        };
        let raw = "ZSPD 100000Z 10/09";
        let obs = 86400000 - 8 * 3600000 - 1000;
        let now = obs + 2000;
        observe(
            &app,
            "Skyviewor",
            obs,
            &format!("METAR {raw}="),
            now,
            None,
            true,
            false,
        )
        .unwrap();
        observe(&app, "Skyviewor", obs, raw, now + 500, None, true, false).unwrap();
        observe(&app, "AWC", obs, raw, now + 7200, None, true, false).unwrap();
        observe(&app, "NOAA TXT", obs, raw, now - 50, None, false, false).unwrap();
        observe(
            &app,
            "Skyviewor",
            obs,
            &raw.replace("10/09", "11/09"),
            now + 1000,
            None,
            true,
            false,
        )
        .unwrap();
        observe(
            &app,
            "Skyviewor",
            obs,
            &format!("SPECI {raw}"),
            now + 2000,
            None,
            true,
            true,
        )
        .unwrap();
        let result = recent(&app.db.lock().unwrap(), None).unwrap();
        let rows = result.as_array().unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(
            rows.iter()
                .filter_map(|row| row["lead_ms"].as_i64())
                .collect::<Vec<_>>(),
            vec![7200]
        );
        assert_eq!(rows.iter().filter(|row| row["temp"].is_null()).count(), 1);
        assert!(!continuous(None, now, 60));
        assert!(!continuous(Some(now - 180000), now, 60));
    }

    #[test]
    fn quote_depth_includes_fees_and_minimum_size() {
        let mut book = Book::default();
        book.asks.insert(550000, 20 * UNIT);
        let quote = depth(&book, 10 * UNIT, 0.01, 5.0);
        assert_eq!(quote["shares"], 18);
        assert!(quote["cost"].as_f64().unwrap() <= 10.0);
        book.asks.clear();
        assert_eq!(depth(&book, 10 * UNIT, 0.01, 5.0)["shares"], 0);
    }

    #[test]
    fn profit_uses_platform_winner_and_inclusive_cost() {
        let sample = json!({"bracket":"11°C","quote":{"status":"ok","shares":10,"cost":4.25}});
        assert_eq!(settled_profit(&sample, None), None);
        assert_eq!(settled_profit(&sample, Some("11°C")), Some(5.75));
        assert_eq!(settled_profit(&sample, Some("12°C")), Some(-4.25));
    }
}
