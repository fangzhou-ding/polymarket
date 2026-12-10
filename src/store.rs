use anyhow::{Context, Result};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::Path,
    sync::{Arc, Mutex},
};
pub type Db = Arc<Mutex<Connection>>;
pub fn open(path: &str) -> Result<Db> {
    if let Some(parent) = Path::new(path).parent() {
        std::fs::create_dir_all(parent)?;
    }
    let db = Connection::open(path)?;
    db.busy_timeout(std::time::Duration::from_secs(10))?;
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
    CREATE TABLE IF NOT EXISTS raw(id INTEGER PRIMARY KEY, src TEXT NOT NULL, k TEXT NOT NULL, received INTEGER NOT NULL, hash TEXT NOT NULL, payload BLOB NOT NULL);
    CREATE INDEX IF NOT EXISTS raw_lookup ON raw(src,k,received DESC,id DESC);
    CREATE TABLE IF NOT EXISTS health(src TEXT PRIMARY KEY,attempt INTEGER,success INTEGER,detail TEXT);
    CREATE TABLE IF NOT EXISTS snapshots(id INTEGER PRIMARY KEY, day TEXT NOT NULL, ts INTEGER NOT NULL, payload BLOB NOT NULL);
    CREATE INDEX IF NOT EXISTS snapshot_day ON snapshots(day,ts);
    CREATE TABLE IF NOT EXISTS book_log(id INTEGER PRIMARY KEY,ts INTEGER NOT NULL,epoch INTEGER NOT NULL,payload BLOB NOT NULL);
    CREATE INDEX IF NOT EXISTS book_time ON book_log(ts);
    CREATE TABLE IF NOT EXISTS labels(day TEXT PRIMARY KEY,rule TEXT,known INTEGER,bracket TEXT,raw_id INTEGER);
    CREATE TABLE IF NOT EXISTS model_samples(day TEXT,slot TEXT,rule TEXT,ts INTEGER,payload TEXT,PRIMARY KEY(day,slot));
    CREATE TABLE IF NOT EXISTS ledger(k TEXT PRIMARY KEY,state TEXT NOT NULL);
    CREATE TABLE IF NOT EXISTS fills(id TEXT PRIMARY KEY,book TEXT,day TEXT,ts INTEGER,action TEXT,token TEXT,qty INTEGER,amount INTEGER,fee INTEGER,pnl INTEGER);
    CREATE TABLE IF NOT EXISTS signals(id TEXT PRIMARY KEY,day TEXT,ts INTEGER,payload TEXT);
    CREATE TABLE IF NOT EXISTS coverage(day TEXT PRIMARY KEY, payload TEXT);
    CREATE TABLE IF NOT EXISTS aviation(id INTEGER PRIMARY KEY, source TEXT NOT NULL, station TEXT NOT NULL, obs INTEGER NOT NULL, fingerprint TEXT NOT NULL, raw TEXT NOT NULL, seen INTEGER NOT NULL, upstream INTEGER, live INTEGER NOT NULL, temp REAL, UNIQUE(source,station,obs,fingerprint));
    CREATE INDEX IF NOT EXISTS aviation_recent ON aviation(seen DESC,id DESC);
    CREATE INDEX IF NOT EXISTS aviation_by_obs ON aviation(obs DESC,seen DESC,id DESC);
    CREATE TABLE IF NOT EXISTS aviation_quotes(report INTEGER, offset_ms INTEGER, sampled INTEGER, payload TEXT NOT NULL, PRIMARY KEY(report,offset_ms));
    CREATE TABLE IF NOT EXISTS manual_tickets(id TEXT PRIMARY KEY,created INTEGER NOT NULL,expires INTEGER NOT NULL,stage TEXT NOT NULL,order_json TEXT NOT NULL,receipt TEXT);
    ")?;
    Ok(Arc::new(Mutex::new(db)))
}
pub fn pack<T: serde::Serialize>(v: &T) -> Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    serde_json::to_writer(&mut encoder, v)?;
    Ok(encoder.finish()?)
}
pub fn unpack(data: &[u8]) -> Result<Value> {
    Ok(serde_json::from_reader(GzDecoder::new(data))?)
}
pub fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn save_raw(db: &Db, src: &str, k: &str, ts: i64, value: &Value) -> Result<i64> {
    let plain = serde_json::to_vec(value)?;
    let hash = digest(&plain);
    let c = db.lock().unwrap();
    let prev: Option<(i64, String)> = c
        .query_row(
            "SELECT id,hash FROM raw WHERE src=? AND k=? ORDER BY received DESC,id DESC LIMIT 1",
            params![src, k],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((id, old)) = prev
        && old == hash
    {
        return Ok(id);
    }
    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&plain)?;
    c.execute(
        "INSERT INTO raw(src,k,received,hash,payload)VALUES(?,?,?,?,?)",
        params![src, k, ts, hash, enc.finish()?],
    )?;
    Ok(c.last_insert_rowid())
}
pub struct Record {
    pub id: i64,
    pub received: i64,
    pub value: Value,
}
pub fn load(c: &Connection, src: &str, k: &str, asof: i64) -> Result<Option<Record>> {
    let row:Option<(i64,i64,Vec<u8>)>=c.query_row("SELECT id,received,payload FROM raw WHERE src=? AND k=? AND received<=? ORDER BY received DESC,id DESC LIMIT 1",params![src,k,asof],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
    row.map(|(id, received, bytes)| {
        Ok(Record {
            id,
            received,
            value: unpack(&bytes)?,
        })
    })
    .transpose()
}
pub fn health(db: &Db, src: &str, ts: i64, result: Result<String>) {
    let (ok, msg) = match result {
        Ok(s) => (Some(ts), s),
        Err(e) => (None, format!("{e:#}")),
    };
    if ok.is_none() {
        eprintln!("{src}: {msg}");
    }
    if let Err(e)=db.lock().unwrap().execute("INSERT INTO health VALUES(?,?,?,?) ON CONFLICT(src) DO UPDATE SET attempt=excluded.attempt,success=coalesce(excluded.success,health.success),detail=excluded.detail",params![src,ts,ok,msg]){eprintln!("{e}");}
}
pub fn snapshot(c: &Connection, day: &str, ts: i64) -> Result<Value> {
    let bytes: Vec<u8> = c
        .query_row(
            "SELECT payload FROM snapshots WHERE day=? AND ts<=? ORDER BY ts DESC,id DESC LIMIT 1",
            params![day, ts],
            |r| r.get(0),
        )
        .context("该时点尚无归档")?;
    unpack(&bytes)
}
pub fn health_rows(c: &Connection) -> Result<Value> {
    let mut q = c.prepare("SELECT src,attempt,success,detail FROM health ORDER BY src")?;
    let items=q.query_map([],|r|Ok(serde_json::json!({"source":r.get::<_,String>(0)?,"attempt":r.get::<_,i64>(1)?,"success":r.get::<_,Option<i64>>(2)?,"message":r.get::<_,String>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Value::Array(items))
}
