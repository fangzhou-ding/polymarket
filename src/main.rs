mod aviation;
mod calibrate;
mod desk;
mod domain;
mod engine;
mod feeds;
mod paper;
#[cfg(test)]
mod regression;
mod report;
mod store;
mod tails;
mod web;
use anyhow::Result;
use feeds::App;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
#[tokio::main]
async fn main() -> Result<()> {
    let cfg: domain::Config = toml::from_str(&std::fs::read_to_string("config.toml")?)?;
    let app = App {
        db: store::open(&cfg.database)?,
        cfg: Arc::new(cfg),
        net: reqwest::Client::builder()
            .timeout(Duration::from_secs(18))
            .user_agent("shweather/1.0 research dashboard")
            .build()?,
        stream: Arc::new(Mutex::new(Default::default())),
        observation_update: Arc::new(tokio::sync::Notify::new()),
    };
    let args: Vec<_> = std::env::args().collect();
    let flag = |f: &str| args.windows(2).find(|p| p[0] == f).map(|p| p[1].as_str());
    let cmd = args.get(1).map(String::as_str).unwrap_or("serve");
    if cmd == "export-tails" {
        let destination = flag("--out").ok_or_else(|| anyhow::anyhow!("需要 --out 文件路径"))?;
        let db = app.db.lock().unwrap();
        let at = domain::now();
        let data = serde_json::json!({
            "quotes": tails::current(&db, at, app.cfg.snapshot_seconds)?,
            "history": tails::history(&db, at)?
        });
        let embedded = serde_json::to_string(&data)?.replace('<', "\\u003c");
        let html = include_str!("../ui/tails.html")
            .replace(
                "<link rel=\"stylesheet\" href=\"/live.css\">",
                &format!("<style>{}</style>", include_str!("../ui/live.css")),
            )
            .replace(
                "const offline = null;",
                &format!("const offline = {embedded};"),
            );
        std::fs::write(destination, html)?;
        return Ok(());
    }
    if cmd == "replay" {
        let day = flag("--date").ok_or_else(|| anyhow::anyhow!("需要 --date YYYY-MM-DD"))?;
        println!("{}", report::verify(&app.db.lock().unwrap(), day)?);
        return Ok(());
    }
    if cmd == "report" || cmd == "export" {
        let c = app.db.lock().unwrap();
        let from = flag("--from").unwrap_or("");
        let to = flag("--to").unwrap_or("9999");
        if cmd == "export" {
            println!(
                "{}",
                serde_json::to_string(&report::parquet(&c, from, to)?)?
            );
        } else {
            print!("{}", report::csv(&report::metrics(&c, from, to)?));
        }
        return Ok(());
    }
    anyhow::ensure!(
        ["serve", "collect", "dashboard"].contains(&cmd),
        "未知命令 {cmd}"
    );
    if cmd == "dashboard" {
        let address = flag("--bind")
            .unwrap_or(&app.cfg.bind)
            .parse::<std::net::SocketAddr>()?;
        anyhow::ensure!(address.ip().is_loopback(), "观察台请绑定回环地址");
        let listener = tokio::net::TcpListener::bind(address).await?;
        return web::serve(app, listener).await;
    }
    let listener = tokio::net::TcpListener::bind(&app.cfg.bind).await?;
    tokio::spawn(feeds::markets(app.clone()));
    tokio::spawn(feeds::weather(app.clone()));
    tokio::spawn(aviation::noaa_station(app.clone()));
    tokio::spawn(aviation::skyviewor(app.clone()));
    for model in ["ecmwf_ifs025", "gfs025"] {
        tokio::spawn(feeds::forecast(app.clone(), model));
    }
    tokio::spawn(feeds::rest(app.clone()));
    tokio::spawn(feeds::stream(app.clone()));
    tokio::spawn(engine::run(app.clone()));
    web::serve(app, listener).await
}
