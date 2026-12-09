use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Datelike, Duration, FixedOffset, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
#[derive(Clone, Deserialize, Serialize)]
pub struct Config {
    pub bind: String,
    pub database: String,
    pub station: String,
    pub obs_seconds: u64,
    pub forecast_seconds: u64,
    pub market_seconds: u64,
    pub book_seconds: u64,
    pub snapshot_seconds: u64,
    pub max_obs_minutes: i64,
    pub forecast_max_hours: i64,
    pub calibration_days: usize,
    pub initial_cash: i64,
    pub order_budget: i64,
    pub day_limit: i64,
    pub total_limit: i64,
    pub entry_edge: f64,
    pub exit_edge: f64,
    pub risk_weight: f64,
    pub delay_seconds: i64,
    pub latency_cost: f64,
}
pub fn now() -> i64 {
    Utc::now().timestamp_millis()
}
pub fn local(ms: i64) -> DateTime<FixedOffset> {
    DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .with_timezone(&FixedOffset::east_opt(8 * 3600).unwrap())
}
pub fn days(ms: i64, offset: i64) -> String {
    (local(ms).date_naive() + Duration::days(offset)).to_string()
}
pub fn slug(day: &str) -> Result<String> {
    let d = NaiveDate::parse_from_str(day, "%Y-%m-%d")?;
    Ok(format!(
        "highest-temperature-in-shanghai-on-{}-{}-{}",
        d.format("%B").to_string().to_lowercase(),
        d.day(),
        d.year()
    ))
}
pub fn num(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.parse().ok())
        .filter(|x| x.is_finite())
}
pub fn string_list(v: &Value) -> Vec<String> {
    (if let Some(s) = v.as_str() {
        serde_json::from_str::<Value>(s).unwrap_or(Value::Null)
    } else {
        v.clone()
    })
    .as_array()
    .map(|arr| {
        arr.iter()
            .filter_map(|x| x.as_str().map(str::to_owned))
            .collect()
    })
    .unwrap_or_default()
}
pub fn round_temp(c: f64) -> i32 {
    (c + 0.5).floor() as i32
}
pub fn metar(raw: &str) -> Option<f64> {
    let mut words = raw.split_whitespace();
    if words.next() == Some("SPECI") {
        return None;
    }
    let mut remark = false;
    let mut body = None;
    for word in raw.trim_end_matches('=').split_whitespace() {
        if word == "RMK" {
            remark = true;
            continue;
        }
        if remark
            && word.len() == 9
            && word.starts_with('T')
            && word.as_bytes()[1..].iter().all(u8::is_ascii_digit)
            && matches!(word.as_bytes()[1], b'0' | b'1')
            && matches!(word.as_bytes()[5], b'0' | b'1')
        {
            return Some(
                word[2..5].parse::<f64>().ok()? / 10. * if &word[1..2] == "1" { -1. } else { 1. },
            );
        }
        if !remark && let Some((a, b)) = word.split_once('/') {
            let n = a.trim_start_matches('M');
            let d = b.trim_start_matches('M');
            if n.len() == 2
                && n.bytes().all(|v| v.is_ascii_digit())
                && ((d.len() == 2 && d.bytes().all(|v| v.is_ascii_digit()))
                    || b == "//"
                    || b.is_empty())
            {
                body = n
                    .parse::<f64>()
                    .ok()
                    .map(|x| if a.starts_with('M') { -x } else { x });
            }
        }
    }
    body
}
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Band {
    pub label: String,
    pub lo: Option<i32>,
    pub hi: Option<i32>,
    pub yes: String,
    pub no: String,
    pub open: bool,
    pub fee: Option<f64>,
    pub min: f64,
    pub tick: f64,
    pub winner: bool,
    pub id: String,
}
impl Band {
    pub fn contains(&self, t: i32) -> bool {
        self.lo.is_none_or(|v| v <= t) && self.hi.is_none_or(|v| v >= t)
    }
}
pub fn rule(text: &str) -> &'static str {
    // Only the market date and the matching AWC query date vary between days.
    fn canonical(text: &str) -> Option<String> {
        let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let (prefix, rest) = clean.split_once(" on ")?;
        let (date_text, body) = rest.split_once(". ")?;
        let date = NaiveDate::parse_from_str(date_text, "%d %b '%y").ok()?;
        Some(format!(
            "{prefix} on DATE. {}",
            body.replace(&format!("&date={date}T"), "&date=DATET")
        ))
    }
    let Some(actual) = canonical(text) else {
        return "unknown";
    };
    for (template, id) in [
        (include_str!("../fixtures/awc-rule.txt"), "awc-metar-v1"),
        (include_str!("../fixtures/wu-rule.txt"), "wu-final-v1"),
    ] {
        if canonical(template).as_ref() == Some(&actual) {
            return id;
        }
    }
    "unknown"
}
pub fn bands(event: &Value) -> Result<(Vec<Band>, String)> {
    let ms = event["markets"].as_array().context("missing markets")?;
    ensure!(!ms.is_empty(), "empty event");
    let text = ms[0]["description"].as_str().context("missing rules")?;
    let mut rule_id = rule(text);
    let mut out = Vec::new();
    for m in ms {
        let title = m["groupItemTitle"]
            .as_str()
            .context("missing label")?
            .to_string();
        let (start, suffix) = title.split_once("°C").context("invalid bracket")?;
        let t: i32 = start.trim().parse()?;
        let (lo, hi) = match suffix.trim() {
            "" => (Some(t), Some(t)),
            "or below" => (None, Some(t)),
            "or higher" => (Some(t), None),
            _ => bail!("unsupported bracket {title}"),
        };
        if m["description"].as_str() != Some(text) {
            rule_id = "unknown"
        }
        let ids = string_list(&m["clobTokenIds"]);
        let names = string_list(&m["outcomes"]);
        let yi = names
            .iter()
            .position(|x| x.eq_ignore_ascii_case("yes"))
            .context("missing YES")?;
        let ni = names
            .iter()
            .position(|x| x.eq_ignore_ascii_case("no"))
            .context("missing NO")?;
        ensure!(
            ids.len() == 2 && names.len() == 2,
            "invalid outcome mapping"
        );
        let prices = string_list(&m["outcomePrices"]);
        let resolved = m["umaResolutionStatus"] == "resolved"
            || m["resolutionStatus"] == "resolved"
            || m["resolutionStatus"] == "finalized";
        let fee = if m["feesEnabled"] == false {
            Some(0.)
        } else if num(&m["feeSchedule"]["exponent"]) == Some(1.) {
            num(&m["feeSchedule"]["rate"])
        } else {
            None
        };
        out.push(Band {
            label: title,
            lo,
            hi,
            yes: ids[yi].clone(),
            no: ids[ni].clone(),
            open: m["acceptingOrders"] == true && m["closed"] != true,
            fee,
            min: num(&m["orderMinSize"]).unwrap_or(5.),
            tick: num(&m["orderPriceMinTickSize"]).unwrap_or(0.01),
            winner: resolved
                && m["closed"] == true
                && prices.get(yi).is_some_and(|p| p.parse::<f64>() == Ok(1.)),
            id: m["id"].as_str().unwrap_or("").into(),
        });
    }
    out.sort_by_key(|b| b.lo.unwrap_or(i32::MIN));
    ensure!(
        out.first().unwrap().lo.is_none() && out.last().unwrap().hi.is_none(),
        "missing open ends"
    );
    for pair in out.windows(2) {
        ensure!(
            pair[0].hi.and_then(|a| a.checked_add(1)) == pair[1].lo,
            "non-contiguous brackets"
        )
    }
    Ok((out, rule_id.into()))
}
#[derive(Clone, Serialize, Deserialize, Debug)]
pub struct Obs {
    pub at: i64,
    pub value: f64,
    pub raw: String,
}
pub fn observations(v: &Value, day: &str, asof: i64) -> Vec<Obs> {
    let mut map = BTreeMap::new();
    for r in v.as_array().into_iter().flatten() {
        let at = r["obsTime"].as_i64().unwrap_or(0) * 1000;
        let raw = r["rawOb"].as_str().unwrap_or("");
        if r["icaoId"] != "ZSPD" || r["metarType"] == "SPECI" || at > asof || days(at, 0) != day {
            continue;
        }
        if let Some(temp) = metar(raw) {
            map.entry(at).or_insert(Obs {
                at,
                value: temp,
                raw: raw.into(),
            });
        }
    }
    map.into_values().collect()
}
pub fn predict(
    fc: &[(&str, &Value)],
    day: &str,
    bands: &[Band],
    obs: &[Obs],
    asof: i64,
    fresh: bool,
) -> Value {
    let mut m0 = vec![0.; bands.len()];
    let mut m1 = m0.clone();
    let mut traces = Vec::new();
    let mut models = Vec::new();
    let mut curves: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let day_now = local(asof).format("%Y-%m-%dT%H:%M").to_string();
    let peak = obs.iter().map(|o| o.value).reduce(f64::max);
    for (name, root) in fc {
        let h = &root["hourly"];
        let Some(times) = h["time"].as_array() else {
            continue;
        };
        let selected: Vec<_> = times
            .iter()
            .enumerate()
            .filter_map(|(i, v)| {
                let t = v.as_str()?;
                t.starts_with(day).then_some((i, t))
            })
            .collect();
        if selected.len() != 24 {
            continue;
        }
        let members: Vec<_> = h
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(key, v)| {
                if key != "temperature_2m" && !key.starts_with("temperature_2m_member") {
                    return None;
                }
                selected
                    .iter()
                    .map(|(i, _)| num(&v[*i]))
                    .collect::<Option<Vec<f64>>>()
            })
            .collect();
        if members.len() < 2 {
            continue;
        }
        let mean: Vec<f64> = (0..24)
            .map(|i| members.iter().map(|m| m[i]).sum::<f64>() / members.len() as f64)
            .collect();
        for (i, (_, t)) in selected.iter().enumerate() {
            curves.entry(t.to_string()).or_default().push(mean[i]);
        }
        let correction = obs.last().filter(|_| fresh).map(|o| {
            use chrono::Timelike;
            let t = local(o.at);
            let hour = t.hour() as usize;
            let fraction = t.minute() as f64 / 60.;
            let expected = mean[hour] * (1. - fraction) + mean[(hour + 1).min(23)] * fraction;
            (o.value - expected, hour as f64 + fraction)
        });
        let mut counts0 = vec![0.; bands.len()];
        let mut counts1 = counts0.clone();
        for member in &members {
            let raw = member.iter().copied().reduce(f64::max).unwrap();
            let mut adjusted = peak.unwrap_or(f64::NEG_INFINITY);
            for (i, (_, time)) in selected.iter().enumerate() {
                if *time >= day_now.as_str() {
                    let dev = correction
                        .map(|(bias, hour)| bias * (-(i as f64 - hour).max(0.) / 3.).exp())
                        .unwrap_or(0.);
                    adjusted = adjusted.max(member[i] + dev);
                }
            }
            if !adjusted.is_finite() {
                adjusted = raw;
            }
            for (x, counts) in [(raw, &mut counts0), (adjusted, &mut counts1)] {
                if let Some(i) = bands.iter().position(|b| b.contains(round_temp(x))) {
                    counts[i] += 1.;
                }
            }
        }
        for i in 0..bands.len() {
            m0[i] += counts0[i] / members.len() as f64;
            m1[i] += counts1[i] / members.len() as f64;
        }
        models.push(json!({"model":name,"members":members.len()}));
    }
    let count = models.len();
    if count > 0 {
        for v in m0.iter_mut().chain(m1.iter_mut()) {
            *v /= count as f64
        }
    }
    for (t, v) in curves {
        traces.push(json!([t, v.iter().sum::<f64>() / v.len() as f64]));
    }
    json!({"m0":if count>0{json!(m0)}else{Value::Null},"m1":if count>0{json!(m1)}else{Value::Null},"models":models,"curve":traces,"observed_peak":peak})
}
