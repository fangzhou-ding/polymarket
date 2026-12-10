use crate::{
    domain::{days, now},
    feeds::App,
    paper, report, store,
};
use axum::{
    Json, Router,
    extract::{Query, State},
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
#[derive(Deserialize, Default)]
struct Params {
    day: Option<String>,
    at: Option<i64>,
    from: Option<String>,
    to: Option<String>,
    token: Option<String>,
    qty: Option<i64>,
    risk: Option<f64>,
}
fn respond(value: anyhow::Result<Value>) -> Response {
    match value {
        Ok(v) => Json(v).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({"error":e.to_string()})),
        )
            .into_response(),
    }
}
async fn health(State(a): State<App>) -> Response {
    respond((|| {
        let c = a.db.lock().unwrap();
        let (snapshots, latest): (i64, Option<i64>) =
            c.query_row("SELECT count(*),max(ts) FROM snapshots", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        let batches: i64 = c
            .query_row("SELECT max(id) FROM book_log", [], |r| {
                r.get::<_, Option<i64>>(0)
            })
            .unwrap_or(None)
            .unwrap_or(0);
        Ok(
            json!({"at":now(),"today":days(now(),0),"sources":store::health_rows(&c)?,"days":report::dates(&c)?,"snapshots":snapshots,"last_snapshot":latest,"ws_batches":batches,"version":env!("CARGO_PKG_VERSION")}),
        )
    })())
}
async fn snapshot(State(a): State<App>, Query(p): Query<Params>) -> Response {
    let c = a.db.lock().unwrap();
    respond(store::snapshot(
        &c,
        &p.day.unwrap_or_else(report::current_day),
        p.at.unwrap_or(i64::MAX),
    ))
}
async fn times(State(a): State<App>, Query(p): Query<Params>) -> Response {
    respond(
        report::timeline(
            &a.db.lock().unwrap(),
            &p.day.unwrap_or_else(report::current_day),
        )
        .map(|v| json!(v)),
    )
}
async fn trial(State(a): State<App>, Query(p): Query<Params>) -> Response {
    respond((|| {
        let c = a.db.lock().unwrap();
        let v = store::snapshot(
            &c,
            &p.day.unwrap_or_else(report::current_day),
            p.at.unwrap_or(i64::MAX),
        )?;
        paper::trial(
            &v,
            p.token.as_deref().unwrap_or(""),
            p.qty.unwrap_or(0),
            p.risk.unwrap_or(a.cfg.risk_weight),
        )
    })())
}
async fn fills(State(a): State<App>, Query(p): Query<Params>) -> Response {
    respond(
        report::fills(
            &a.db.lock().unwrap(),
            &p.day.unwrap_or_else(report::current_day),
            p.at.unwrap_or(i64::MAX),
        )
        .map(|v| json!(v)),
    )
}
async fn signals(State(a): State<App>, Query(p): Query<Params>) -> Response {
    respond((|| {
        let c = a.db.lock().unwrap();
        let mut s = c.prepare(
            "SELECT payload FROM signals WHERE day=? AND ts<=? ORDER BY ts DESC LIMIT 200",
        )?;
        let rows = s
            .query_map(
                rusqlite::params![
                    p.day.unwrap_or_else(report::current_day),
                    p.at.unwrap_or(i64::MAX)
                ],
                |r| r.get::<_, String>(0),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!(
            rows.into_iter()
                .filter_map(|s| serde_json::from_str::<Value>(&s).ok())
                .collect::<Vec<_>>()
        ))
    })())
}
async fn daily(State(a): State<App>, Query(p): Query<Params>) -> Response {
    respond(
        report::metrics(
            &a.db.lock().unwrap(),
            p.from.as_deref().unwrap_or(""),
            p.to.as_deref().unwrap_or("9999"),
        )
        .map(|v| json!(v)),
    )
}
async fn csv(State(a): State<App>, Query(p): Query<Params>) -> Response {
    match report::metrics(
        &a.db.lock().unwrap(),
        p.from.as_deref().unwrap_or(""),
        p.to.as_deref().unwrap_or("9999"),
    ) {
        Ok(rows) => (
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=shanghai-weather.csv",
                ),
            ],
            report::csv(&rows),
        )
            .into_response(),
        Err(e) => respond(Err(e)),
    }
}
pub async fn serve(app: App, listener: tokio::net::TcpListener) -> anyhow::Result<()> {
    let router = Router::new()
        .route("/", get(|| async { Html(include_str!("../ui/live.html")) }))
        .route(
            "/demo",
            get(|| async { Html(include_str!("../ui/index.html")) }),
        )
        .route(
            "/live.css",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../ui/live.css"),
                )
            }),
        )
        .route(
            "/live.js",
            get(|| async {
                (
                    [(
                        header::CONTENT_TYPE,
                        "application/javascript; charset=utf-8",
                    )],
                    include_str!("../ui/live.js"),
                )
            }),
        )
        .route("/api/health", get(health))
        .merge(crate::desk::routes())
        .route(
            "/tails",
            get(|| async { Html(include_str!("../ui/tails.html")) }),
        )
        .route(
            "/api/tails",
            get(|State(app): State<App>| async move {
                respond(crate::tails::current(
                    &app.db.lock().unwrap(),
                    now(),
                    app.cfg.snapshot_seconds,
                ))
            }),
        )
        .route(
            "/api/tails/history",
            get(|State(app): State<App>| async move {
                respond(crate::tails::history(&app.db.lock().unwrap(), now()))
            }),
        )
        .route(
            "/aviation",
            get(|| async { Html(include_str!("../ui/aviation.html")) }),
        )
        .route(
            "/api/aviation",
            get(
                |State(app): State<App>, Query(params): Query<Params>| async move {
                    respond(crate::aviation::recent(
                        &app.db.lock().unwrap(),
                        params.day.as_deref(),
                    ))
                },
            ),
        )
        .route("/api/snapshot", get(snapshot))
        .route("/api/timeline", get(times))
        .route("/api/trial", get(trial))
        .route("/api/fills", get(fills))
        .route("/api/signals", get(signals))
        .route("/api/daily", get(daily))
        .route("/api/report.csv", get(csv))
        .route(
            "/api/model-report",
            get(
                |State(a): State<App>| async move { respond(report::brier(&a.db.lock().unwrap())) },
            ),
        )
        .with_state(app);
    axum::serve(listener, router).await?;
    Ok(())
}
