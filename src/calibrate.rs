use crate::domain::{days, local};
use anyhow::Result;
use chrono::Timelike;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
pub fn slot(day: &str, ts: i64) -> Option<(&'static str, bool)> {
    let x = local(ts);
    let h = x.hour();
    let next = days(ts, 1);
    let today = days(ts, 0);
    let (name, start) = if day == next && h >= 20 {
        ("D-1 20", 20)
    } else if day == today && h >= 15 {
        ("15", 15)
    } else if day == today && h >= 12 {
        ("12", 12)
    } else if day == today && h >= 8 {
        ("08", 8)
    } else if day == today {
        ("D-1 20", 20)
    } else {
        return None;
    };
    Some((name, h == start && x.minute() == 0))
}
#[derive(Clone)]
struct Day {
    pairs: Vec<(f64, bool)>,
}
fn bucket(probability: f64) -> usize {
    if probability == 0.0 {
        10
    } else {
        ((probability * 10.) as usize).min(9)
    }
}
fn estimate(data: &[Day], indices: &[usize], p: &[f64], possible: &[bool]) -> Vec<f64> {
    let mut successes = [0.; 11];
    let mut totals = [0.; 11];
    for &i in indices {
        for &(chance, win) in &data[i].pairs {
            let bucket = bucket(chance);
            successes[bucket] += u8::from(win) as f64;
            totals[bucket] += 1.;
        }
    }
    let mut values: Vec<_> = p
        .iter()
        .zip(possible)
        .map(|(&v, &possible)| {
            if !possible {
                return 0.;
            }
            let j = bucket(v);
            if v == 0. {
                return (0.5 + successes[j]) / (16. + totals[j]);
            }
            (v * 15. + successes[j]) / (15. + totals[j])
        })
        .collect();
    let sum: f64 = values.iter().sum();
    if sum > 0. {
        for x in &mut values {
            *x /= sum;
        }
    }
    values
}
pub fn calibration(
    c: &Connection,
    day: &str,
    rule: &str,
    ts: i64,
    p: &[f64],
    labels: &[String],
    minimum: usize,
    record: bool,
    baselines: &Value,
) -> Result<Value> {
    let Some((slot, capture)) = slot(day, ts) else {
        return Ok(json!({"days":0,"ready":false,"required":minimum}));
    };
    if capture && record && !p.is_empty() {
        c.execute(
            "INSERT OR IGNORE INTO model_samples VALUES(?,?,?,?,?)",
            params![
                day,
                slot,
                rule,
                ts,
                json!({"p":p,"labels":labels,"baselines":baselines}).to_string()
            ],
        )?;
    }
    let mut stmt=c.prepare("SELECT s.payload,l.bracket FROM model_samples s JOIN labels l USING(day) WHERE s.day<? AND s.rule=? AND l.rule=s.rule AND s.slot=? AND l.known<=? AND s.ts<=? ORDER BY s.day")?;
    let mut data = Vec::new();
    for row in stmt.query_map(params![day, rule, slot, ts, ts], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })? {
        let (row, w) = row?;
        let v: Value = serde_json::from_str(&row)?;
        if let (Some(ps), Some(labels)) = (v["p"].as_array(), v["labels"].as_array())
            && labels.iter().any(|l| l.as_str() == Some(&w))
        {
            data.push(Day {
                pairs: ps
                    .iter()
                    .zip(labels)
                    .enumerate()
                    .filter_map(|(index, (x, l))| {
                        let chance = x.as_f64()?;
                        let allowed = v["baselines"]["possible"][index]
                            .as_bool()
                            .unwrap_or(chance > 0.);
                        allowed.then_some((chance, l.as_str()? == w))
                    })
                    .collect(),
            })
        }
    }
    let n = data.len();
    if n < minimum || p.is_empty() {
        return Ok(json!({"days":n,"ready":false,"required":minimum,"slot":slot}));
    }
    let mut seed = 0x9476ec34_u64;
    let possible: Vec<_> = (0..p.len())
        .map(|index| baselines["possible"][index].as_bool().unwrap_or(true))
        .collect();
    let mut samples = vec![Vec::new(); p.len()];
    for _ in 0..200 {
        let mut indices = Vec::with_capacity(n);
        while indices.len() < n {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let start = ((seed >> 32) as usize) % n;
            for j in 0..3 {
                if indices.len() < n {
                    indices.push((start + j) % n)
                }
            }
        }
        let row = estimate(&data, &indices, p, &possible);
        for (v, x) in samples.iter_mut().zip(row) {
            v.push(x);
        }
    }
    for s in &mut samples {
        s.sort_by(f64::total_cmp);
    }
    Ok(
        json!({"days":n,"required":minimum,"ready":true,"slot":slot,"p":estimate(&data,&(0..n).collect::<Vec<_>>(),p,&possible),"lo":samples.iter().map(|x|x[9]).collect::<Vec<_>>(),"hi":samples.iter().map(|x|x[189]).collect::<Vec<_>>() }),
    )
}

#[test]
fn distinguishes_unsampled_temperatures_from_excluded_brackets() {
    let chances = estimate(&[], &[], &[0., 1., 0.], &[false, true, true]);
    assert_eq!(chances[0], 0.);
    assert!(chances[2] > 0.);
    assert!((chances.iter().sum::<f64>() - 1.).abs() < 1e-12);
}
