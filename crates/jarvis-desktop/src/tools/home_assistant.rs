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
            .timeout(Duration::from_secs(10))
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

    pub async fn states(&self) -> Result<Vec<Value>> {
        let v = self.get("/api/states").await?;
        Ok(v.as_array().cloned().unwrap_or_default())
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
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;

        let ws_url = if let Some(rest) = self.base.strip_prefix("https://") {
            format!("wss://{rest}/api/websocket")
        } else if let Some(rest) = self.base.strip_prefix("http://") {
            format!("ws://{rest}/api/websocket")
        } else {
            bail!("URL ไม่ถูกต้อง");
        };
        let work = async {
            let (mut ws, _) = tokio_tungstenite::connect_async(ws_url.as_str()).await?;
            // Read text frames until one matches `pred`.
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
            ws.send(Message::text(
                json!({"id": 1, "type": "config/entity_registry/get_entries", "entity_ids": entity_ids})
                    .to_string(),
            ))
            .await?;
            let reply = loop {
                let m = next_json(&mut ws).await?;
                if m["id"] == 1 {
                    break m;
                }
            };
            let _ = ws.close(None).await;
            if reply["success"] != true {
                bail!("HA ไม่ยอมให้อ่าน entity registry: {}", reply["error"]["message"]);
            }
            let mut out = HashMap::new();
            if let Some(map) = reply["result"].as_object() {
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
            Ok::<_, anyhow::Error>(out)
        };
        tokio::time::timeout(Duration::from_secs(10), work)
            .await
            .context("อ่าน alias จาก HA นานเกินไป")?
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
