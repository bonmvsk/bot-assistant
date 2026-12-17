//! Home Assistant REST client.

use anyhow::{Context, Result, bail};
use jarvis_core::home::{AreaBrief, EntityBrief, HomeSnapshot};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;

#[derive(Clone)]
pub struct HaClient {
    base: String,
    token: String,
    http: reqwest::Client,
}

/// Template that returns `[{"name": "...", "entities": ["light.x", ...]}, ...]`.
const AREAS_TEMPLATE: &str = "{% set ns = namespace(out=[]) %}\
{% for a in areas() %}{% set ns.out = ns.out + [{'name': area_name(a), 'entities': area_entities(a)}] %}{% endfor %}\
{{ ns.out | tojson }}";

impl HaClient {
    pub fn new(base_url: &str, token: &str) -> Result<Self> {
        let base = base_url.trim().trim_end_matches('/').to_string();
        if !(base.starts_with("http://") || base.starts_with("https://")) {
            bail!("URL ต้องขึ้นต้นด้วย http:// หรือ https://");
        }
        if token.trim().is_empty() {
            bail!("ยังไม่ได้ใส่ Long-lived access token");
        }
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(25))
            .build()?;
        Ok(Self {
            base,
            token: token.trim().to_string(),
            http,
        })
    }

    async fn get(&self, path: &str) -> Result<Value> {
        let resp = self
            .http
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .with_context(|| format!("เชื่อมต่อ {} ไม่ได้", self.base))?;
        check_status(resp.status())?;
        Ok(resp.json().await?)
    }

    async fn post(&self, path: &str, body: &Value) -> Result<reqwest::Response> {
        let resp = self
            .http
            .post(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .json(body)
            .send()
            .await
            .with_context(|| format!("เชื่อมต่อ {} ไม่ได้", self.base))?;
        Ok(resp)
    }

    /// `GET /api/` – verifies URL and token.
    pub async fn ping(&self) -> Result<()> {
        let v = self.get("/api/").await?;
        if v.get("message").is_none() {
            bail!("ตอบกลับไม่ใช่ Home Assistant API");
        }
        Ok(())
    }

    /// Home location from `GET /api/config`: (location_name, latitude, longitude).
    pub async fn home_location(&self) -> Result<(String, f64, f64)> {
        let v = self.get("/api/config").await?;
        let (Some(lat), Some(lon)) = (v["latitude"].as_f64(), v["longitude"].as_f64()) else {
            bail!("Home Assistant ไม่มีพิกัดบ้าน (ตั้งที่ Settings → System → General)");
        };
        let name = v["location_name"].as_str().unwrap_or("บ้าน").to_string();
        Ok((name, lat, lon))
    }

    pub async fn states(&self) -> Result<Vec<Value>> {
        let v = self.get("/api/states").await?;
        Ok(v.as_array().cloned().unwrap_or_default())
    }

    /// `GET /api/history/period/{start}` for the given entities (minimal response).
    /// Returns one list of `(state, last_changed)` per entity, in the order HA gives.
    pub async fn history(
        &self,
        entity_ids: &[String],
        start: chrono::DateTime<chrono::Utc>,
        end: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<(String, Vec<(String, String)>)>> {
        let start_s = start.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let end_s = end.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let resp = self
            .http
            .get(format!("{}/api/history/period/{start_s}", self.base))
            .query(&[
                ("filter_entity_id", entity_ids.join(",")),
                ("end_time", end_s),
                ("minimal_response", String::new()),
                ("no_attributes", String::new()),
            ])
            .bearer_auth(&self.token)
            .send()
            .await
            .with_context(|| format!("เชื่อมต่อ {} ไม่ได้", self.base))?;
        check_status(resp.status())?;
        let v: Value = resp.json().await?;
        let mut out = Vec::new();
        for series in v.as_array().into_iter().flatten() {
            let Some(items) = series.as_array() else { continue };
            let id = items
                .first()
                .and_then(|f| f["entity_id"].as_str())
                .unwrap_or_default()
                .to_string();
            let points = items
                .iter()
                .filter_map(|p| {
                    Some((
                        p["state"].as_str()?.to_string(),
                        p["last_changed"].as_str()?.to_string(),
                    ))
                })
                .collect();
            out.push((id, points));
        }
        Ok(out)
    }

    pub async fn state(&self, entity_id: &str) -> Result<Value> {
        self.get(&format!("/api/states/{entity_id}")).await
    }

    /// area name -> entity ids.
    pub async fn areas(&self) -> Result<Vec<(String, Vec<String>)>> {
        let resp = self
            .post("/api/template", &json!({ "template": AREAS_TEMPLATE }))
            .await?;
        check_status(resp.status())?;
        let text = resp.text().await?;
        let v: Value = serde_json::from_str(text.trim()).context("อ่านรายชื่อห้องจาก HA ไม่ได้")?;
        Ok(v.as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| {
                        let name = a.get("name")?.as_str()?.to_string();
                        let ents = a
                            .get("entities")?
                            .as_array()?
                            .iter()
                            .filter_map(|e| e.as_str().map(str::to_string))
                            .collect();
                        Some((name, ents))
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Full house snapshot: every entity with its area (unfiltered).
    pub async fn snapshot(&self) -> Result<(HomeSnapshot, HashMap<String, String>)> {
        let (states, areas) = tokio::join!(self.states(), self.areas());
        let states = states?;
        // Areas are nice-to-have: an old HA or a template error should not block control.
        let areas = areas.unwrap_or_else(|e| {
            tracing::warn!("cannot read HA areas: {e:#}");
            Vec::new()
        });
        let mut area_of: HashMap<String, String> = HashMap::new();
        for (area, ents) in &areas {
            for e in ents {
                area_of.insert(e.clone(), area.clone());
            }
        }
        let mut by_area: Vec<AreaBrief> = areas
            .iter()
            .map(|(n, _)| AreaBrief {
                name: n.clone(),
                entities: vec![],
            })
            .collect();
        // Aliases live in the entity registry (WebSocket API only); also nice-to-have.
        let ids: Vec<String> = states
            .iter()
            .filter_map(|s| s["entity_id"].as_str().map(str::to_string))
            .collect();
        let aliases = self.registry_aliases(&ids).await.unwrap_or_else(|e| {
            tracing::warn!("cannot read HA aliases: {e:#}");
            HashMap::new()
        });
        let mut unassigned = Vec::new();
        for s in &states {
            let mut brief = brief_from_state(s);
            if brief.entity_id.is_empty() {
                continue;
            }
            if let Some(a) = aliases.get(&brief.entity_id) {
                brief.aliases = a.clone();
            }
            match area_of.get(&brief.entity_id) {
                Some(area) => {
                    if let Some(a) = by_area.iter_mut().find(|a| &a.name == area) {
                        a.entities.push(brief);
                    }
                }
                None => unassigned.push(brief),
            }
        }
        Ok((
            HomeSnapshot {
                areas: by_area,
                unassigned,
            },
            area_of,
        ))
    }

    /// Entity-registry aliases (the names set under Settings → Entities → Aliases),
    /// read over HA's WebSocket API with `config/entity_registry/get_entries`.
    pub async fn registry_aliases(&self, entity_ids: &[String]) -> Result<HashMap<String, Vec<String>>> {
        let result = self
            .ws_command(json!({"type": "config/entity_registry/get_entries", "entity_ids": entity_ids}))
            .await?;
        let mut out = HashMap::new();
        if let Some(map) = result.as_object() {
            for (id, entry) in map {
                let names: Vec<String> = entry["aliases"]
                    .as_array()
                    .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                    .unwrap_or_default();
                if !names.is_empty() {
                    out.insert(id.clone(), names);
                }
            }
        }
        Ok(out)
    }

    /// Long-term statistics (what HA's Energy dashboard uses), kept for months even
    /// after the detailed history is purged. `period`: "hour", "day" or "month".
    /// Returns statistic_id -> buckets `{start (ms), change, mean, min, max}`.
    pub async fn statistics(
        &self,
        statistic_ids: &[String],
        start: chrono::DateTime<chrono::Utc>,
        end: chrono::DateTime<chrono::Utc>,
        period: &str,
    ) -> Result<Value> {
        self.ws_command(json!({
            "type": "recorder/statistics_during_period",
            "start_time": start.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "end_time": end.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "statistic_ids": statistic_ids,
            "period": period,
            "types": ["change", "mean", "min", "max"],
        }))
        .await
        .map(|mut v| {
            // HA can return a bucket that starts at/after `end` (seen with monthly
            // buckets); keep only buckets that start inside the requested range.
            let (lo, hi) = (start.timestamp_millis(), end.timestamp_millis());
            if let Some(map) = v.as_object_mut() {
                for series in map.values_mut() {
                    if let Some(arr) = series.as_array_mut() {
                        arr.retain(|b| b["start"].as_i64().is_some_and(|s| s >= lo && s < hi));
                    }
                }
            }
            v
        })
    }

    /// Every Lovelace dashboard config (default one first).
    pub async fn dashboards(&self) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        if let Ok(v) = self.ws_command(json!({"type": "lovelace/config"})).await {
            out.push(v);
        }
        let list = self.ws_command(json!({"type": "lovelace/dashboards/list"})).await?;
        for d in list.as_array().into_iter().flatten() {
            if let Some(path) = d["url_path"].as_str() {
                if let Ok(v) = self.ws_command(json!({"type": "lovelace/config", "url_path": path})).await {
                    out.push(v);
                }
            }
        }
        Ok(out)
    }

    /// Run one command on HA's WebSocket API and return its `result`.
    async fn ws_command(&self, mut command: Value) -> Result<Value> {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        let ws_url = if let Some(rest) = self.base.strip_prefix("https://") {
            format!("wss://{rest}/api/websocket")
        } else if let Some(rest) = self.base.strip_prefix("http://") {
            format!("ws://{rest}/api/websocket")
        } else {
            bail!("URL ไม่ถูกต้อง");
        };
        command["id"] = json!(1);
        let work = async {
            let (mut ws, _) = tokio_tungstenite::connect_async(ws_url.as_str()).await?;
            async fn next_json(
                ws: &mut tokio_tungstenite::WebSocketStream<
                    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
                >,
            ) -> Result<Value> {
                loop {
                    match ws.next().await {
                        Some(Ok(Message::Text(t))) => return Ok(serde_json::from_str(t.as_str())?),
                        Some(Ok(Message::Close(_))) | None => bail!("HA ปิด WebSocket"),
                        Some(Ok(_)) => continue,
                        Some(Err(e)) => return Err(e.into()),
                    }
                }
            }
            let hello = next_json(&mut ws).await?;
            if hello["type"] != "auth_required" {
                bail!("WebSocket ของ HA ตอบไม่ถูกต้อง");
            }
            ws.send(Message::text(json!({"type": "auth", "access_token": self.token}).to_string()))
                .await?;
            let auth = next_json(&mut ws).await?;
            if auth["type"] != "auth_ok" {
                bail!("Token ใช้กับ WebSocket ไม่ได้ ({})", auth["type"]);
            }
            ws.send(Message::text(command.to_string())).await?;
            let mut reply = loop {
                let m = next_json(&mut ws).await?;
                if m["id"] == 1 {
                    break m;
                }
            };
            let _ = ws.close(None).await;
            if reply["success"] != true {
                bail!("HA ปฏิเสธคำสั่ง: {}", reply["error"]["message"]);
            }
            Ok::<_, anyhow::Error>(reply["result"].take())
        };
        tokio::time::timeout(Duration::from_secs(15), work)
            .await
            .context("HA ตอบช้าเกินไป")?
    }

    /// `POST /api/services/{domain}/{service}`.
    pub async fn call_service(&self, domain: &str, service: &str, body: &Value) -> Result<Value> {
        let resp = self
            .post(&format!("/api/services/{domain}/{service}"), body)
            .await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            bail!("HA ตอบ {status}: {}", text.chars().take(300).collect::<String>());
        }
        Ok(serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// `POST /api/conversation/process` – Home Assistant's own Assist.
    pub async fn assist(&self, text: &str, language: &str) -> Result<Value> {
        let resp = self
            .post(
                "/api/conversation/process",
                &json!({ "text": text, "language": language }),
            )
            .await?;
        check_status(resp.status())?;
        Ok(resp.json().await?)
    }
}

fn check_status(status: reqwest::StatusCode) -> Result<()> {
    match status.as_u16() {
        200..=299 => Ok(()),
        401 | 403 => bail!("Token ไม่ถูกต้องหรือไม่มีสิทธิ์ (HTTP {status})"),
        404 => bail!("ไม่พบ API (HTTP 404) – ตรวจ URL ของ Home Assistant"),
        _ => bail!("Home Assistant ตอบ HTTP {status}"),
    }
}

/// Convert a `/api/states` item to a compact brief with the useful attributes.
pub fn brief_from_state(s: &Value) -> EntityBrief {
    let entity_id = s["entity_id"].as_str().unwrap_or_default().to_string();
    let attrs = &s["attributes"];
    let name = attrs["friendly_name"]
        .as_str()
        .unwrap_or(&entity_id)
        .to_string();
    let mut state = s["state"].as_str().unwrap_or_default().to_string();
    let domain = entity_id.split('.').next().unwrap_or_default();
    let mut detail = Vec::new();
    let num = |k: &str| attrs.get(k).and_then(Value::as_f64);
    match domain {
        "light" => {
            if let Some(b) = num("brightness") {
                detail.push(format!("ความสว่าง {}%", (b / 255.0 * 100.0).round()));
            }
            // In white mode HA still reports an approximate rgb_color; show the kelvin
            // instead so nobody mistakes 4000K white for "orange".
            if attrs["color_mode"] == "color_temp" {
                if let Some(k) = num("color_temp_kelvin") {
                    detail.push(format!("โหมดแสงขาว {k}K"));
                }
            } else if let Some(rgb) = attrs["rgb_color"].as_array().filter(|a| a.len() == 3) {
                let c: Vec<String> = rgb.iter().map(|v| v.to_string()).collect();
                detail.push(format!("สี rgb({})", c.join(",")));
            }
        }
        "climate" => {
            if let Some(m) = attrs["hvac_mode"].as_str().or(s["state"].as_str()) {
                detail.push(format!("โหมด {m}"));
            }
            if let Some(t) = num("temperature") {
                detail.push(format!("ตั้งไว้ {t}°"));
            }
            if let Some(t) = num("current_temperature") {
                detail.push(format!("ห้อง {t}°"));
            }
            if let Some(f) = attrs["fan_mode"].as_str() {
                detail.push(format!("พัดลม {f}"));
            }
        }
        "cover" => {
            if let Some(p) = num("current_position") {
                detail.push(format!("เปิด {p}%"));
            }
        }
        "fan" => {
            if let Some(p) = num("percentage") {
                detail.push(format!("ความแรง {p}%"));
            }
        }
        "media_player" => {
            if let Some(v) = num("volume_level") {
                detail.push(format!("เสียง {}%", (v * 100.0).round()));
            }
            if let Some(t) = attrs["media_title"].as_str() {
                detail.push(format!("กำลังเล่น {t}"));
            }
        }
        "sensor" => {
            if let Some(u) = attrs["unit_of_measurement"].as_str() {
                state = format!("{state} {u}");
            }
        }
        _ => {}
    }
    EntityBrief {
        entity_id,
        name,
        state,
        detail: detail.join(", "),
        aliases: Vec::new(),
    }
}

/// Local start/end for a named range. `None` if the name is unknown.
pub fn range_bounds(
    range: &str,
    now: chrono::DateTime<chrono::Local>,
    billing_day: u32,
) -> Option<(chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>)> {
    use chrono::{Datelike, Duration, Local, NaiveDate, TimeZone, Utc};
    let today = now.date_naive();
    let at = |d: NaiveDate| {
        Local
            .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
            .earliest()
            .map(|t| t.with_timezone(&Utc))
    };
    let month_start = |y: i32, m: u32| NaiveDate::from_ymd_opt(y, m, 1);
    let prev_month = if today.month() == 1 { (today.year() - 1, 12) } else { (today.year(), today.month() - 1) };
    let end_now = now.with_timezone(&Utc);
    // Start of the billing cycle containing `today`, and of the one before it.
    let bd = billing_day.clamp(1, 28);
    let cycle = |back: u32| -> Option<NaiveDate> {
        let (mut y, mut m) = (today.year(), today.month());
        let mut steps = back + if today.day() < bd { 1 } else { 0 };
        while steps > 0 {
            if m == 1 { y -= 1; m = 12 } else { m -= 1 }
            steps -= 1;
        }
        NaiveDate::from_ymd_opt(y, m, bd)
    };
    Some(match range {
        "billing_cycle" => (at(cycle(0)?)?, end_now),
        "last_billing_cycle" => (at(cycle(1)?)?, at(cycle(0)?)?),
        "today" => (at(today)?, end_now),
        "yesterday" => (at(today - Duration::days(1))?, at(today)?),
        "last_7_days" => (at(today - Duration::days(6))?, end_now),
        "last_30_days" => (at(today - Duration::days(29))?, end_now),
        "this_month" => (at(month_start(today.year(), today.month())?)?, end_now),
        "last_month" => (at(month_start(prev_month.0, prev_month.1)?)?, at(month_start(today.year(), today.month())?)?),
        "last_12_months" => (at(month_start(today.year() - 1, today.month())?)?, end_now),
        _ => return None,
    })
}

/// Summarise long-term statistics buckets of one sensor.
/// Energy-like sensors (buckets carry `change`) get totals, peak/lowest bucket, an
/// hour-of-day profile and an estimated cost; others get min/max/average.
pub fn summarize_statistics(buckets: &[Value], period: &str, unit: &str, rate: Option<f64>) -> Value {
    use chrono::{Local, TimeZone, Timelike};
    let round = |x: f64| (x * 100.0).round() / 100.0;
    let label = |b: &Value| -> String {
        let ms = b["start"].as_i64().unwrap_or(0);
        let Some(t) = Local.timestamp_millis_opt(ms).earliest() else { return String::new() };
        match period {
            "hour" => t.format("%Y-%m-%d %H:00").to_string(),
            "month" => t.format("%Y-%m").to_string(),
            _ => t.format("%Y-%m-%d").to_string(),
        }
    };
    let changes: Vec<(String, f64, u32)> = buckets
        .iter()
        .filter_map(|b| {
            let ms = b["start"].as_i64()?;
            let hour = Local.timestamp_millis_opt(ms).earliest()?.hour();
            Some((label(b), b["change"].as_f64()?, hour))
        })
        .collect();
    if !changes.is_empty() {
        // Wh -> kWh so "units" and cost are right.
        let (scale, unit_out) = if unit.eq_ignore_ascii_case("wh") { (0.001, "kWh") } else { (1.0, unit) };
        let vals: Vec<(String, f64, u32)> = changes.into_iter().map(|(l, v, h)| (l, v * scale, h)).collect();
        let total: f64 = vals.iter().map(|v| v.1).sum();
        let max = vals.iter().max_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        let min = vals.iter().min_by(|a, b| a.1.total_cmp(&b.1)).unwrap();
        let mut out = json!({
            "kind": "total",
            "unit": unit_out,
            "period": period,
            "total": round(total),
            "buckets": vals.len(),
            "average_per_bucket": round(total / vals.len() as f64),
            "highest": {"at": max.0, "value": round(max.1)},
            "lowest": {"at": min.0, "value": round(min.1)},
        });
        if vals.len() <= 62 {
            out["values"] = json!(vals.iter().map(|v| json!({"at": v.0, "value": round(v.1)})).collect::<Vec<_>>());
        }
        // Typical day: average use per hour of day over the whole range.
        if period == "hour" && vals.len() > 24 {
            let mut sum = [0.0f64; 24];
            let mut n = [0u32; 24];
            for (_, v, h) in &vals {
                sum[*h as usize] += v;
                n[*h as usize] += 1;
            }
            let avg: Vec<(usize, f64)> = (0..24).filter(|h| n[*h] > 0).map(|h| (h, sum[h] / n[h] as f64)).collect();
            if let (Some(hi), Some(lo)) = (
                avg.iter().max_by(|a, b| a.1.total_cmp(&b.1)),
                avg.iter().min_by(|a, b| a.1.total_cmp(&b.1)),
            ) {
                out["typical_day"] = json!({
                    "peak_hour": format!("{:02}:00-{:02}:00", hi.0, (hi.0 + 1) % 24),
                    "peak_average": round(hi.1),
                    "lowest_hour": format!("{:02}:00-{:02}:00", lo.0, (lo.0 + 1) % 24),
                    "lowest_average": round(lo.1),
                });
            }
        }
        if let Some(r) = rate.filter(|r| *r > 0.0 && unit_out.eq_ignore_ascii_case("kwh")) {
            out["estimated_cost_baht"] = json!((total * r).round());
            out["rate_baht_per_kwh"] = json!(r);
        }
        return out;
    }
    let pts: Vec<(String, f64, f64, f64)> = buckets
        .iter()
        .filter_map(|b| {
            let mean = b["mean"].as_f64()?;
            Some((label(b), mean, b["min"].as_f64().unwrap_or(mean), b["max"].as_f64().unwrap_or(mean)))
        })
        .collect();
    if pts.is_empty() {
        return json!({"kind": "none", "note": "ไม่มีสถิติระยะยาวของ entity นี้ในช่วงเวลาดังกล่าว"});
    }
    let max = pts.iter().max_by(|a, b| a.3.total_cmp(&b.3)).unwrap();
    let min = pts.iter().min_by(|a, b| a.2.total_cmp(&b.2)).unwrap();
    let avg = pts.iter().map(|p| p.1).sum::<f64>() / pts.len() as f64;
    json!({
        "kind": "measurement",
        "unit": unit,
        "period": period,
        "average": round(avg),
        "max": {"at": max.0, "value": round(max.3)},
        "min": {"at": min.0, "value": round(min.2)},
        "buckets": pts.len(),
    })
}

/// Summarise one entity's history between `start` and `end` (times shown in local time).
/// Numeric sensors get min/max (with when) and a time-weighted average; anything else
/// gets its list of changes.
pub fn summarize_history(
    points: &[(String, String)],
    end: chrono::DateTime<chrono::Utc>,
) -> Value {
    use chrono::{DateTime, Local, Utc};
    let parsed: Vec<(String, DateTime<Utc>)> = points
        .iter()
        .filter_map(|(s, t)| Some((s.clone(), DateTime::parse_from_rfc3339(t).ok()?.with_timezone(&Utc))))
        .collect();
    let hm = |t: &DateTime<Utc>| t.with_timezone(&Local).format("%H:%M").to_string();
    let numeric: Vec<(f64, DateTime<Utc>)> = parsed
        .iter()
        .filter_map(|(s, t)| s.parse::<f64>().ok().filter(|v| v.is_finite()).map(|v| (v, *t)))
        .collect();
    if !numeric.is_empty() && numeric.len() * 2 >= parsed.len() {
        let (mut min, mut max) = (numeric[0], numeric[0]);
        for (v, t) in &numeric {
            if *v < min.0 {
                min = (*v, *t);
            }
            if *v > max.0 {
                max = (*v, *t);
            }
        }
        // Time-weighted: each reading counts until the next change of any kind
        // (an "unavailable" stretch does not extend the previous value).
        let mut weighted = 0.0;
        let mut total = 0.0;
        for (i, (s, t)) in parsed.iter().enumerate() {
            let Some(v) = s.parse::<f64>().ok().filter(|v| v.is_finite()) else { continue };
            let next = parsed.get(i + 1).map(|n| n.1).unwrap_or(end);
            let secs = (next - *t).num_seconds().max(0) as f64;
            weighted += v * secs;
            total += secs;
        }
        let avg = if total > 0.0 { weighted / total } else { numeric.iter().map(|n| n.0).sum::<f64>() / numeric.len() as f64 };
        let round = |x: f64| (x * 10.0).round() / 10.0;
        let mut out = json!({
            "kind": "numeric",
            "max": {"value": round(max.0), "at": hm(&max.1)},
            "min": {"value": round(min.0), "at": hm(&min.1)},
            "average": round(avg),
            "latest": round(numeric.last().unwrap().0),
            "samples": numeric.len(),
        });
        // A reading that sits near zero and jumps up now and then (a pump's or
        // appliance's power) is really a list of runs: count them, so "how many times
        // did it run today" has an answer.
        if max.0 > 0.0 && min.0 <= max.0 * 0.05 {
            let on_level = max.0 * 0.2;
            let mut runs: Vec<(DateTime<Utc>, DateTime<Utc>)> = Vec::new();
            let mut started: Option<DateTime<Utc>> = None;
            for (v, t) in &numeric {
                match (started, *v > on_level) {
                    (None, true) => started = Some(*t),
                    (Some(s), false) => {
                        runs.push((s, *t));
                        started = None;
                    }
                    _ => {}
                }
            }
            if let Some(s) = started {
                runs.push((s, end));
            }
            if !runs.is_empty() {
                let secs: i64 = runs.iter().map(|r| (r.1 - r.0).num_seconds().max(0)).sum();
                out["runs"] = json!({
                    "count": runs.len(),
                    "total_minutes": round(secs as f64 / 60.0),
                    "counted_as_running_above": round(on_level),
                    "last": runs.iter().rev().take(12).rev().map(|r| json!({
                        "from": hm(&r.0), "seconds": (r.1 - r.0).num_seconds().max(0)
                    })).collect::<Vec<_>>(),
                });
            }
        }
        return out;
    }
    let changes: Vec<Value> = parsed
        .iter()
        .rev()
        .take(30)
        .rev()
        .map(|(s, t)| json!({"state": s, "at": hm(t)}))
        .collect();
    json!({"kind": "states", "changes": changes, "total_changes": parsed.len()})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_counts_runs_of_an_appliance() {
        let end = chrono::DateTime::parse_from_rfc3339("2026-12-17T10:00:00+07:00").unwrap().with_timezone(&chrono::Utc);
        let p = |t: &str, v: &str| (v.to_string(), format!("2026-12-17T{t}+07:00"));
        // A pump: 0 W, three runs around 700 W.
        let pts = vec![
            p("06:55:00", "0.0"), p("06:58:12", "728.2"), p("07:00:18", "0.0"),
            p("07:02:44", "726.8"), p("07:03:32", "0.0"), p("09:26:58", "670.9"), p("09:27:26", "0.0"),
        ];
        let s = summarize_history(&pts, end);
        assert_eq!(s["runs"]["count"], 3);
        assert_eq!(s["runs"]["last"][0]["from"], "06:58");
        assert_eq!(s["runs"]["last"][0]["seconds"], 126);
        assert_eq!(s["runs"]["total_minutes"], 3.4); // 126 + 48 + 28 s
        // A temperature has no "runs".
        let temp = summarize_history(&[p("06:00:00", "29.5"), p("08:00:00", "31.0")], end);
        assert!(temp.get("runs").is_none());
    }

    #[test]
    fn brief_light_and_climate() {
        let b = brief_from_state(&json!({
            "entity_id": "light.bedroom", "state": "on",
            "attributes": {"friendly_name": "ไฟห้องนอน", "brightness": 128}
        }));
        assert_eq!(b.name, "ไฟห้องนอน");
        assert_eq!(b.detail, "ความสว่าง 50%");
        let b = brief_from_state(&json!({
            "entity_id": "light.lamp", "state": "on",
            "attributes": {"brightness": 255, "color_mode": "color_temp",
                           "color_temp_kelvin": 4000, "rgb_color": [255, 206, 166]}
        }));
        assert_eq!(b.detail, "ความสว่าง 100%, โหมดแสงขาว 4000K");
        let b = brief_from_state(&json!({
            "entity_id": "climate.ac", "state": "cool",
            "attributes": {"temperature": 26, "current_temperature": 28.5}
        }));
        assert_eq!(b.name, "climate.ac");
        assert!(b.detail.contains("ตั้งไว้ 26°"));
        assert!(b.detail.contains("ห้อง 28.5°"));
        let b = brief_from_state(&json!({
            "entity_id": "sensor.t", "state": "29.1",
            "attributes": {"unit_of_measurement": "°C"}
        }));
        assert_eq!(b.state, "29.1 °C");
    }

    #[test]
    fn rejects_bad_config() {
        assert!(HaClient::new("homeassistant.local", "x").is_err());
        assert!(HaClient::new("http://ha:8123", " ").is_err());
        assert!(HaClient::new("http://ha:8123/", "t").is_ok());
    }

    /// Talks to a real Home Assistant. Run with:
    /// `HA_URL=... HA_TOKEN=... cargo test -p jarvis-desktop live_ha -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_ha_snapshot_includes_registry_aliases() {
        let (Ok(url), Ok(token)) = (std::env::var("HA_URL"), std::env::var("HA_TOKEN")) else {
            return;
        };
        let ha = HaClient::new(&url, &token).unwrap();
        let (snap, _) = ha.snapshot().await.unwrap();
        let cfg = jarvis_core::config::HomeAssistant::default();
        let text = snap.clone().filtered(&cfg).to_prompt_text(&cfg);
        let with_alias = snap
            .areas
            .iter()
            .flat_map(|a| a.entities.iter())
            .chain(snap.unassigned.iter())
            .filter(|e| !e.aliases.is_empty())
            .count();
        println!("entities with aliases: {with_alias}");
        for line in text.lines().filter(|l| l.contains("(หรือ")) {
            println!("{line}");
        }
        assert!(with_alias > 0);
    }

    #[test]
    fn history_summary_for_temperature() {
        let end = chrono::DateTime::parse_from_rfc3339("2026-12-17T06:00:00+00:00").unwrap().with_timezone(&chrono::Utc);
        let pts: Vec<(String, String)> = [
            ("30.0", "2026-12-17T00:00:00+00:00"),
            ("29.5", "2026-12-17T01:00:00+00:00"),
            ("31.5", "2026-12-17T05:00:00+00:00"),
            ("unavailable", "2026-12-17T05:30:00+00:00"),
        ]
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        let s = summarize_history(&pts, end);
        assert_eq!(s["kind"], "numeric");
        assert_eq!(s["max"]["value"], 31.5);
        assert_eq!(s["min"]["value"], 29.5);
        // 30 for 1 h, 29.5 for 4 h, 31.5 for 0.5 h (then unavailable) -> 29.77
        assert_eq!(s["average"], 29.8);
        assert_eq!(s["samples"], 3);
    }

    #[test]
    fn history_summary_for_on_off() {
        let end = chrono::Utc::now();
        let pts = vec![("off".to_string(), "2026-12-17T00:00:00+00:00".to_string()), ("on".to_string(), "2026-12-17T10:00:00+00:00".to_string())];
        let s = summarize_history(&pts, end);
        assert_eq!(s["kind"], "states");
        assert_eq!(s["changes"].as_array().unwrap().len(), 2);
    }

    /// `HA_URL=... HA_TOKEN=... HA_ENTITY=sensor.x cargo test -p jarvis-desktop live_ha_history -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_ha_history() {
        let (Ok(url), Ok(token), Ok(id)) = (std::env::var("HA_URL"), std::env::var("HA_TOKEN"), std::env::var("HA_ENTITY")) else {
            return;
        };
        let ha = HaClient::new(&url, &token).unwrap();
        let end = chrono::Utc::now();
        let series = ha.history(&[id], end - chrono::Duration::hours(24), end).await.unwrap();
        for (id, pts) in &series {
            println!("{id}: {} points -> {}", pts.len(), summarize_history(pts, end));
        }
        assert!(!series.is_empty());
    }

    /// `HA_URL=... HA_TOKEN=... HA_ENTITY=sensor.x cargo test -p jarvis-desktop live_ha_statistics -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_ha_statistics() {
        let (Ok(url), Ok(token), Ok(id)) = (std::env::var("HA_URL"), std::env::var("HA_TOKEN"), std::env::var("HA_ENTITY")) else {
            return;
        };
        let ha = HaClient::new(&url, &token).unwrap();
        let end = chrono::Utc::now();
        let _ = end;
        for (range, period) in [("this_month", "day"), ("last_month", "month"), ("last_7_days", "hour"), ("today", "hour")] {
            let (start, stop) = range_bounds(range, chrono::Local::now(), 1).unwrap();
            let v = ha.statistics(&[id.clone()], start, stop, period).await.unwrap();
            let mut sum = summarize_statistics(v[&id].as_array().unwrap(), period, "kWh", Some(4.5));
            if let Some(o) = sum.as_object_mut() {
                o.remove("values");
            }
            println!("{range}/{period}: {sum}");
        }
    }

    #[test]
    fn statistics_summary_energy_with_cost_and_profile() {
        use chrono::{Local, TimeZone};
        // 48 hourly buckets: 0.5 kWh normally, 2 kWh at 19:00 local, 0.1 at 03:00.
        let day0 = Local.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();
        let buckets: Vec<Value> = (0..48)
            .map(|i| {
                let t = day0 + chrono::Duration::hours(i);
                let v = match i % 24 { 19 => 2.0, 3 => 0.1, _ => 0.5 };
                json!({"start": t.timestamp_millis(), "change": v})
            })
            .collect();
        let s = summarize_statistics(&buckets, "hour", "kWh", Some(4.5));
        assert_eq!(s["kind"], "total");
        assert_eq!(s["total"], 26.2); // 2*(22*0.5 + 2.0 + 0.1)
        assert_eq!(s["estimated_cost_baht"], 118.0);
        assert_eq!(s["typical_day"]["peak_hour"], "19:00-20:00");
        assert_eq!(s["typical_day"]["lowest_hour"], "03:00-04:00");
        assert_eq!(s["highest"]["value"], 2.0);
        // Wh is converted; no cost for non-energy units.
        let wh = summarize_statistics(&[json!({"start": 0, "change": 1500.0})], "day", "Wh", Some(4.0));
        assert_eq!(wh["total"], 1.5);
        assert_eq!(wh["estimated_cost_baht"], 6.0);
        let l = summarize_statistics(&[json!({"start": 0, "change": 3.0})], "day", "L", Some(4.0));
        assert!(l.get("estimated_cost_baht").is_none());
    }

    #[test]
    fn statistics_summary_measurement_and_ranges() {
        let s = summarize_statistics(
            &[json!({"start": 0, "mean": 29.0, "min": 27.0, "max": 31.0}), json!({"start": 3600000, "mean": 30.0, "min": 29.5, "max": 30.5})],
            "hour", "°C", None,
        );
        assert_eq!(s["kind"], "measurement");
        assert_eq!(s["max"]["value"], 31.0);
        assert_eq!(s["min"]["value"], 27.0);
        assert_eq!(s["average"], 29.5);

        use chrono::{Local, TimeZone};
        let now = Local.with_ymd_and_hms(2026, 1, 15, 10, 0, 0).unwrap();
        let (a, b) = range_bounds("last_month", now, 1).unwrap();
        assert_eq!(a.with_timezone(&Local).format("%Y-%m-%d").to_string(), "2025-12-01");
        assert_eq!(b.with_timezone(&Local).format("%Y-%m-%d").to_string(), "2026-01-01");
        let (a, _) = range_bounds("this_month", now, 1).unwrap();
        assert_eq!(a.with_timezone(&Local).format("%Y-%m-%d %H").to_string(), "2026-01-01 00");
        assert!(range_bounds("next_year", now, 1).is_none());
        // Billing cycle starting on the 25th: on 15 Jan the cycle began 25 Dec.
        let d = |r: &str| {
            let (a, b) = range_bounds(r, now, 25).unwrap();
            (a.with_timezone(&Local).format("%Y-%m-%d").to_string(), b.with_timezone(&Local).format("%Y-%m-%d").to_string())
        };
        assert_eq!(d("billing_cycle").0, "2025-12-25");
        assert_eq!(d("last_billing_cycle"), ("2025-11-25".to_string(), "2025-12-25".to_string()));
        let late = Local.with_ymd_and_hms(2026, 1, 26, 10, 0, 0).unwrap();
        let (a, _) = range_bounds("billing_cycle", late, 25).unwrap();
        assert_eq!(a.with_timezone(&Local).format("%Y-%m-%d").to_string(), "2026-01-25");
    }
}
