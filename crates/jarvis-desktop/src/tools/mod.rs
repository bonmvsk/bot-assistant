//! Function tools exposed to the voice model.

pub mod home_assistant;
pub mod mcp;
pub mod system;

use gemini_live::{FunctionDeclaration, Tool};
use home_assistant::{HaClient, brief_from_state};
use jarvis_core::config::Config;
use jarvis_core::ha_policy::{self, ConfirmGate, Decision};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Tools available to one session (built from the settings at connect time).
#[derive(Clone)]
pub struct ToolRegistry {
    cfg: Arc<Config>,
    ha: Option<HaClient>,
    /// entity_id -> area name, from the last snapshot.
    area_of: HashMap<String, String>,
    /// Counts user turns (typed or spoken); bumped by the session.
    user_turns: Arc<AtomicU64>,
    confirm: Arc<Mutex<ConfirmGate>>,
    /// Tools from MCP servers (shared across sessions).
    mcp: Option<Arc<mcp::McpHub>>,
    /// Recent state changes caused by our commands, for `ha_undo_last_change`.
    history: Arc<Mutex<Vec<(std::time::Instant, Vec<jarvis_core::changes::Change>)>>>,
}

/// Service-data fields the model may pass (Gemini rejects free-form OBJECT schemas,
/// so the common ones are spelled out and anything else goes in `extra_json`).
/// Upper bound on entities returned by `ha_get_states` (keeps tokens and latency down).
const MAX_STATES: usize = 60;
/// Domains whose state is literally "on"/"off" after turn_on/turn_off.
const ONOFF_DOMAINS: &[&str] = &["light", "switch", "fan", "input_boolean", "humidifier"];
/// Longest delay accepted for a scheduled command.
const MAX_DELAY_S: u64 = 3600;

const SERVICE_FIELDS: &[(&str, &str, &str)] = &[
    ("brightness_pct", "INTEGER", "ความสว่าง 0-100 (light.turn_on)"),
    ("brightness_step_pct", "INTEGER", "ปรับความสว่างขึ้น/ลงแบบสัมพัทธ์ เช่น -20"),
    ("color_name", "STRING", "ชื่อสีภาษาอังกฤษ เช่น red, warmwhite"),
    ("color_temp_kelvin", "INTEGER", "อุณหภูมิสีแสง เช่น 2700-6500"),
    ("temperature", "NUMBER", "อุณหภูมิเป้าหมาย (climate.set_temperature)"),
    ("hvac_mode", "STRING", "off, cool, heat, auto, dry, fan_only"),
    ("fan_mode", "STRING", "โหมดพัดลมของแอร์ เช่น low, medium, high, auto"),
    ("percentage", "INTEGER", "ความแรงพัดลม 0-100 (fan.set_percentage)"),
    ("position", "INTEGER", "ตำแหน่งม่าน 0-100 (cover.set_cover_position)"),
    ("volume_level", "NUMBER", "ระดับเสียง 0.0-1.0 (media_player.volume_set)"),
];

impl ToolRegistry {
    pub fn new(
        cfg: Arc<Config>,
        ha: Option<HaClient>,
        area_of: HashMap<String, String>,
        mcp: Option<Arc<mcp::McpHub>>,
    ) -> Self {
        Self {
            cfg,
            ha,
            area_of,
            mcp,
            user_turns: Arc::default(),
            confirm: Arc::default(),
            history: Arc::default(),
        }
    }

    /// Shared counter the session increments whenever the user says or types something.
    pub fn user_turns(&self) -> Arc<AtomicU64> {
        self.user_turns.clone()
    }

    pub fn gemini_tools(&self) -> Vec<Tool> {
        let mut decls = Vec::new();
        if self.cfg.tools.system_tools {
            decls.push(FunctionDeclaration {
                name: "get_time".into(),
                description: "วันที่และเวลาปัจจุบันของเครื่อง".into(),
                parameters: None,
            });
            decls.push(FunctionDeclaration {
                name: "get_system_info".into(),
                description: "สถานะคอมพิวเตอร์: CPU %, RAM, เวลาเปิดเครื่อง, ระบบปฏิบัติการ".into(),
                parameters: None,
            });
            decls.push(FunctionDeclaration {
                name: "get_volume".into(),
                description: "อ่านระดับเสียงลำโพงของคอมพิวเตอร์ (0-100) และสถานะปิดเสียง".into(),
                parameters: None,
            });
            decls.push(FunctionDeclaration {
                name: "set_volume".into(),
                description: "ปรับเสียงลำโพงของคอมพิวเตอร์ (ไม่ใช่ลำโพงใน Home Assistant): level = ค่าแน่นอน 0-100, change = ปรับขึ้นลงแบบสัมพัทธ์ เช่น -10, mute = ปิด/เปิดเสียง".into(),
                parameters: Some(json!({
                    "type": "OBJECT",
                    "properties": {
                        "level": {"type": "INTEGER"},
                        "change": {"type": "INTEGER"},
                        "mute": {"type": "BOOLEAN"}
                    }
                })),
            });
            decls.push(FunctionDeclaration {
                name: "media_control".into(),
                description: "ควบคุมเพลง/วิดีโอที่เล่นอยู่บนคอมพิวเตอร์".into(),
                parameters: Some(json!({
                    "type": "OBJECT",
                    "properties": {
                        "action": {"type": "STRING", "enum": ["play_pause", "next", "previous", "stop"]}
                    },
                    "required": ["action"]
                })),
            });
            if !self.cfg.tools.apps.is_empty() {
                let names: Vec<&String> = self.cfg.tools.apps.keys().collect();
                decls.push(FunctionDeclaration {
                    name: "open_app".into(),
                    description: "เปิดโปรแกรม/เว็บบนคอมพิวเตอร์ เฉพาะชื่อในรายการเท่านั้น".into(),
                    parameters: Some(json!({
                        "type": "OBJECT",
                        "properties": {"name": {"type": "STRING", "enum": names}},
                        "required": ["name"]
                    })),
                });
            }
        }
        if self.ha.is_some() {
            decls.push(FunctionDeclaration {
                name: "ha_get_states".into(),
                description: "อ่านสถานะล่าสุดของอุปกรณ์ใน Home Assistant กรองด้วย entity_ids, domain หรือ area (ชื่อห้อง) ได้; ไม่ใส่อะไรเลย = ทุกอุปกรณ์".into(),
                parameters: Some(json!({
                    "type": "OBJECT",
                    "properties": {
                        "entity_ids": {"type": "ARRAY", "items": {"type": "STRING"}},
                        "domain": {"type": "STRING", "description": "เช่น light, climate, sensor"},
                        "area": {"type": "STRING", "description": "ชื่อห้องตามรายการ"},
                        "query": {"type": "STRING", "description": "คำค้นในชื่อหรือ entity_id เช่น อุณหภูมิ, temp, humidity"},
                        "only_on": {"type": "BOOLEAN", "description": "เฉพาะตัวที่เปิด/ทำงานอยู่"}
                    }
                })),
            });
            let mut props = Map::new();
            props.insert("domain".into(), json!({"type": "STRING", "description": "เช่น light, switch, climate"}));
            props.insert("service".into(), json!({"type": "STRING", "description": "เช่น turn_on, turn_off, toggle, set_temperature"}));
            props.insert("entity_ids".into(), json!({"type": "ARRAY", "items": {"type": "STRING"}, "description": "entity ทั้งหมดใน domain เดียวกันที่ต้องการสั่ง"}));
            for (name, ty, desc) in SERVICE_FIELDS {
                props.insert((*name).into(), json!({"type": ty, "description": desc}));
            }
            props.insert("extra_json".into(), json!({"type": "STRING", "description": "service data อื่นๆ เป็น JSON object string (ใช้เมื่อจำเป็นเท่านั้น)"}));
            props.insert("confirmed".into(), json!({"type": "BOOLEAN", "description": "true เฉพาะหลังผู้ใช้ยืนยันด้วยวาจาแล้ว"}));
            props.insert("delay_seconds".into(), json!({"type": "INTEGER", "description": "หน่วงเวลาก่อนสั่ง (วินาที, สูงสุด 3600) เช่น 'อีก 10 วินาทีปิดไฟ' = 10; ตอบกลับทันทีว่าตั้งเวลาแล้ว"}));
            decls.push(FunctionDeclaration {
                name: "ha_call_service".into(),
                description: "สั่งงานอุปกรณ์ใน Home Assistant (เปิด/ปิด/ปรับค่า) หลายตัวพร้อมกันได้ใน domain เดียวกัน; ผลลัพธ์มีสถานะจริงหลังสั่ง".into(),
                parameters: Some(json!({
                    "type": "OBJECT",
                    "properties": Value::Object(props),
                    "required": ["domain", "service", "entity_ids"]
                })),
            });
            decls.push(FunctionDeclaration {
                name: "ha_undo_last_change".into(),
                description: "คืนสถานะอุปกรณ์ที่คำสั่งล่าสุด (รวมคำสั่งที่ทำพร้อมกัน) เปลี่ยนไป กลับเป็นเหมือนก่อนสั่ง เช่น 'เปิดไฟที่ปิดไปเมื่อกี้กลับมา'".into(),
                parameters: None,
            });
            decls.push(FunctionDeclaration {
                name: "ha_assist".into(),
                description: "ทางสำรอง: ส่งประโยคคำสั่งให้ Assist ของ Home Assistant ประมวลผลเอง ใช้เมื่อหา entity ไม่เจอเท่านั้น".into(),
                parameters: Some(json!({
                    "type": "OBJECT",
                    "properties": {"text": {"type": "STRING"}},
                    "required": ["text"]
                })),
            });
        }
        if let Some(hub) = &self.mcp {
            decls.extend(hub.declarations());
        }
        let mut tools = Vec::new();
        if !decls.is_empty() {
            tools.push(Tool {
                function_declarations: decls,
                google_search: None,
            });
        }
        if self.cfg.tools.google_search {
            tools.push(Tool {
                google_search: Some(gemini_live::Empty {}),
                ..Default::default()
            });
        }
        tools
    }

    /// Short human summary of a call for the HUD tool card.
    pub fn summarize(name: &str, args: &Value) -> String {
        match name {
            "ha_call_service" => {
                let ids = args["entity_ids"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "))
                    .unwrap_or_default();
                format!(
                    "{}.{} → {}",
                    args["domain"].as_str().unwrap_or("?"),
                    args["service"].as_str().unwrap_or("?"),
                    ids
                )
            }
            "ha_get_states" => format!("อ่านสถานะ {}", compact(args)),
            "ha_assist" => format!("Assist: {}", args["text"].as_str().unwrap_or("")),
            _ => compact(args),
        }
    }

    /// Run a tool. Always returns a JSON object; failures are `{"ok": false, "error": ...}`
    /// so the model can tell the user honestly.
    pub async fn call(&self, name: &str, args: &Value) -> Value {
        let result = match name {
            "get_time" => Ok(json!({
                "ok": true,
                "now": chrono::Local::now().format("%Y-%m-%d %H:%M:%S (%A)").to_string()
            })),
            "ha_get_states" => self.ha_get_states(args).await,
            "ha_call_service" => self.ha_call_service(args).await,
            "ha_assist" => self.ha_assist(args).await,
            "ha_undo_last_change" => self.ha_undo_last_change().await,
            n if self.mcp.as_ref().is_some_and(|h| h.handles(n)) => {
                self.mcp.as_ref().unwrap().call(n, args).await
            }
            "get_system_info" | "get_volume" | "set_volume" | "media_control" | "open_app"
                if self.cfg.tools.system_tools =>
            {
                let (name, args, apps) = (name.to_string(), args.clone(), self.cfg.tools.apps.clone());
                tokio::task::spawn_blocking(move || match name.as_str() {
                    "get_system_info" => system::system_info(),
                    "get_volume" => system::get_volume(),
                    "set_volume" => system::set_volume(&args),
                    "media_control" => system::media_control(&args),
                    _ => system::open_app(&apps, &args),
                })
                .await
                .map_err(|e| anyhow::anyhow!("{e}"))
                .and_then(|r| r)
            }
            other => Err(anyhow::anyhow!("ไม่รู้จักเครื่องมือ {other}")),
        };
        result.unwrap_or_else(|e| json!({"ok": false, "error": format!("{e:#}")}))
    }

    fn ha(&self) -> anyhow::Result<&HaClient> {
        self.ha
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("ยังไม่ได้ตั้งค่า Home Assistant"))
    }

    async fn ha_get_states(&self, args: &Value) -> anyhow::Result<Value> {
        let ha = self.ha()?;
        let cfg = &self.cfg.home_assistant;
        let ids: Vec<&str> = args["entity_ids"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let domain = args["domain"].as_str().filter(|s| !s.is_empty());
        let area = args["area"].as_str().filter(|s| !s.is_empty());
        let only_on = args["only_on"].as_bool().unwrap_or(false);
        let query = args["query"]
            .as_str()
            .map(|q| q.trim().to_lowercase())
            .filter(|q| !q.is_empty());
        let states = ha.states().await?;
        let mut out = Vec::new();
        let mut truncated = false;
        for s in &states {
            let b = brief_from_state(s);
            if cfg.is_hidden(&b.entity_id) {
                continue;
            }
            if !ids.is_empty() && !ids.contains(&b.entity_id.as_str()) {
                continue;
            }
            if let Some(d) = domain {
                if b.domain() != d {
                    continue;
                }
            }
            let entity_area = self.area_of.get(&b.entity_id).map(String::as_str);
            if let Some(a) = area {
                if entity_area.map(|x| !x.contains(a) && !a.contains(x)).unwrap_or(true) {
                    continue;
                }
            }
            if let Some(q) = &query {
                if !b.name.to_lowercase().contains(q.as_str())
                    && !b.entity_id.to_lowercase().contains(q.as_str())
                {
                    continue;
                }
            }
            if only_on && matches!(b.state.as_str(), "off" | "closed" | "idle" | "unavailable" | "standby") {
                continue;
            }
            // Without a filter, skip noisy internal domains.
            if ids.is_empty() && domain.is_none() && area.is_none() && query.is_none() && !is_interesting(b.domain()) {
                continue;
            }
            // Sensors are many and rarely wanted: only when asked for explicitly.
            let sensor = matches!(b.domain(), "sensor" | "binary_sensor");
            let asked_for_sensors = !ids.is_empty()
                || query.is_some()
                || domain.is_some_and(|d| d == "sensor" || d == "binary_sensor");
            if sensor && (!asked_for_sensors || matches!(b.state.as_str(), "unknown" | "unavailable" | "unknown min")) {
                continue;
            }
            if out.len() >= MAX_STATES {
                truncated = true;
                break;
            }
            let mut item = Map::new();
            item.insert("entity_id".into(), json!(b.entity_id));
            item.insert("name".into(), json!(b.name));
            if let Some(a) = entity_area {
                item.insert("area".into(), json!(a));
            }
            item.insert("state".into(), json!(b.state));
            if !b.detail.is_empty() {
                item.insert("detail".into(), json!(b.detail));
            }
            out.push(Value::Object(item));
        }
        let mut res = json!({"ok": true, "count": out.len(), "entities": out});
        if truncated {
            res["note"] = json!(format!("แสดง {MAX_STATES} รายการแรก ใส่ area/domain/query ให้แคบลง"));
        }
        Ok(res)
    }

    async fn ha_call_service(&self, args: &Value) -> anyhow::Result<Value> {
        self.ha()?;
        let domain = args["domain"].as_str().unwrap_or_default().trim().to_string();
        let service = args["service"].as_str().unwrap_or_default().trim().to_string();
        let ids: Vec<String> = args["entity_ids"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();

        // Scheduled command: validate now, run later in the background, answer at once.
        if let Some(delay) = args["delay_seconds"].as_u64().filter(|d| *d > 0) {
            let delay = delay.min(MAX_DELAY_S);
            match ha_policy::check(&self.cfg.home_assistant, &domain, &service, &ids, false) {
                Decision::Allow => {}
                Decision::NeedsConfirmation => {
                    return Ok(json!({"ok": false, "error": "คำสั่งที่ต้องยืนยัน (เช่นกลอนประตู) ตั้งเวลาล่วงหน้าไม่ได้"}));
                }
                Decision::Deny(reason) => return Ok(json!({"ok": false, "error": reason})),
            }
            let mut later = args.clone();
            if let Some(o) = later.as_object_mut() {
                o.remove("delay_seconds");
            }
            let me = self.clone();
            let label = format!("{domain}.{service} {}", ids.join(", "));
            tracing::info!("scheduled in {delay} s: {label}");
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(delay)).await;
                match me.ha_call_service_now(&later).await {
                    Ok(v) => tracing::info!("scheduled {label} done: ok={}", v["ok"]),
                    Err(e) => tracing::warn!("scheduled {label} failed: {e:#}"),
                }
            });
            return Ok(json!({"ok": true, "scheduled_in_seconds": delay, "will_call": format!("{domain}.{service}"), "entity_ids": ids}));
        }
        self.ha_call_service_now(args).await
    }

    /// Execute a call and record which on/off devices it really changed.
    async fn ha_call_service_now(&self, args: &Value) -> anyhow::Result<Value> {
        let ha = self.ha()?;
        let domain = args["domain"].as_str().unwrap_or_default().to_string();
        let service = args["service"].as_str().unwrap_or_default().to_string();
        let tracks = matches!(domain.as_str(), "scene" | "script")
            || matches!(service.as_str(), "turn_on" | "turn_off" | "toggle");
        let before = if tracks { self.onoff_snapshot(ha).await.ok() } else { None };
        let mut result = self.ha_call_service_exec(args).await?;
        if let Some(before) = before.filter(|_| result["ok"] == true) {
            // Scenes/scripts fan out to many cloud devices that report late.
            if matches!(domain.as_str(), "scene" | "script") {
                tokio::time::sleep(Duration::from_millis(2500)).await;
            }
            if let Ok(after) = self.onoff_snapshot(ha).await {
                let changes = jarvis_core::changes::diff(&before, &after);
                if !changes.is_empty() {
                    let list: Vec<Value> = changes
                        .iter()
                        .take(40)
                        .map(|c| json!({"entity_id": c.entity_id, "from": c.from, "to": c.to}))
                        .collect();
                    result["changed"] = json!(list);
                    let mut h = self.history.lock().unwrap();
                    h.push((std::time::Instant::now(), changes));
                    if h.len() > 20 {
                        h.remove(0);
                    }
                }
            }
        }
        Ok(result)
    }

    async fn onoff_snapshot(&self, ha: &HaClient) -> anyhow::Result<std::collections::BTreeMap<String, String>> {
        Ok(ha
            .states()
            .await?
            .iter()
            .filter_map(|s| {
                let id = s["entity_id"].as_str()?;
                let d = id.split('.').next()?;
                jarvis_core::changes::RESTORABLE
                    .contains(&d)
                    .then(|| (id.to_string(), s["state"].as_str().unwrap_or("").to_string()))
            })
            .collect())
    }

    /// Undo the most recent command batch (records within 15 s of the newest one).
    async fn ha_undo_last_change(&self) -> anyhow::Result<Value> {
        let ha = self.ha()?;
        let batch: Vec<jarvis_core::changes::Change> = {
            let mut h = self.history.lock().unwrap();
            let Some(newest) = h.last().map(|(t, _)| *t) else {
                return Ok(json!({"ok": false, "error": "ยังไม่มีคำสั่งก่อนหน้าให้ย้อนกลับ"}));
            };
            let keep = h
                .iter()
                .position(|(t, _)| newest.duration_since(*t) <= Duration::from_secs(15))
                .unwrap_or(h.len());
            h.drain(keep..).flat_map(|(_, c)| c).collect()
        };
        let mut done = Vec::new();
        let mut errors = Vec::new();
        for (domain, service, ids) in jarvis_core::changes::restore_calls(&batch) {
            if let Decision::Deny(r) = ha_policy::check(&self.cfg.home_assistant, &domain, &service, &ids, false) {
                errors.push(format!("{domain}.{service}: {r}"));
                continue;
            }
            match ha.call_service(&domain, &service, &json!({"entity_id": ids})).await {
                Ok(_) => done.push(json!({"called": format!("{domain}.{service}"), "entity_ids": ids})),
                Err(e) => errors.push(format!("{domain}.{service}: {e:#}")),
            }
        }
        Ok(json!({"ok": errors.is_empty(), "restored": done, "errors": errors}))
    }

    /// Execute a service call immediately (policy, power sources, verification).
    async fn ha_call_service_exec(&self, args: &Value) -> anyhow::Result<Value> {
        let ha = self.ha()?;
        let domain = args["domain"].as_str().unwrap_or_default().trim().to_string();
        let service = args["service"].as_str().unwrap_or_default().trim().to_string();
        let ids: Vec<String> = args["entity_ids"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let confirmed = args["confirmed"].as_bool().unwrap_or(false);

        match ha_policy::check(&self.cfg.home_assistant, &domain, &service, &ids, false) {
            Decision::Allow => {}
            Decision::NeedsConfirmation => {
                let key = ConfirmGate::action_key(&domain, &service, &ids);
                let turn = self.user_turns.load(Ordering::Relaxed);
                let allowed = self.confirm.lock().unwrap().check(&key, confirmed, turn);
                if !allowed {
                    return Ok(json!({
                        "ok": false,
                        "needs_confirmation": true,
                        "message": format!(
                            "{domain}.{service} กับ {} ต้องให้ผู้ใช้ยืนยันก่อน: ถามผู้ใช้ให้ชัดเจน รอคำตอบ \
แล้วค่อยเรียกซ้ำด้วย confirmed=true (ถ้าเรียกซ้ำโดยผู้ใช้ยังไม่ตอบ จะถูกปฏิเสธ)",
                            ids.join(", ")
                        )
                    }));
                }
            }
            Decision::Deny(reason) => return Ok(json!({"ok": false, "error": reason})),
        }

        // Bulbs fed by a smart switch: power them up first / cut power at the switch.
        let power = jarvis_core::power::plan(
            &self.cfg.home_assistant.power_sources,
            &domain,
            &service,
            &ids,
            self.cfg.home_assistant.power_off_at_switch,
        );
        let mut notes = Vec::new();
        let check = Expect::from_args(args);
        let has_settings = SERVICE_FIELDS.iter().any(|(f, _, _)| !args[*f].is_null())
            || args["extra_json"].as_str().is_some_and(|s| !s.trim().is_empty());
        let mut just_powered = false;
        let mut skip: Vec<String> = Vec::new();
        for (bulb, sw) in &power.ensure_on {
            let powered_at = self.power_on_switch(ha, bulb, sw).await?;
            let Some(powered_at) = powered_at else { continue }; // already powered & online
            if service == "turn_on" && !has_settings {
                // Bulbs light up by themselves when power returns: nothing else to send.
                skip.push(bulb.clone());
                notes.push(format!("เปิดสวิตช์ไฟเลี้ยง {sw} แล้ว หลอดจะติดเองเมื่อบูตเสร็จ"));
            } else if check.is_some() {
                // Send as soon as possible and keep resending until the bulb takes it.
                just_powered = true;
                notes.push(format!("เปิดสวิตช์ไฟเลี้ยง {sw} แล้ว"));
            } else if let Some(note) = self.wait_for_bulb(ha, bulb, sw, &powered_at).await? {
                notes.push(note);
            }
        }
        if !power.switch_off.is_empty() {
            if let Decision::Deny(reason) = ha_policy::check(
                &self.cfg.home_assistant,
                "switch",
                "turn_off",
                &power.switch_off,
                false,
            ) {
                return Ok(json!({"ok": false, "error": format!("ตัดไฟที่สวิตช์ไม่ได้: {reason}")}));
            }
            ha.call_service("switch", "turn_off", &json!({"entity_id": power.switch_off}))
                .await?;
            notes.push(format!("ตัดไฟที่สวิตช์ {}", power.switch_off.join(", ")));
        }
        let ids: Vec<String> = power.direct.into_iter().filter(|id| !skip.contains(id)).collect();
        if ids.is_empty() {
            // Everything was handled through power switches (cut, or just powered up).
            tokio::time::sleep(Duration::from_millis(700)).await;
            let mut results = Vec::new();
            let powered: Vec<&String> = power
                .ensure_on
                .iter()
                .filter(|(b, _)| skip.contains(b))
                .map(|(_, sw)| sw)
                .collect();
            for sw in power.switch_off.iter().chain(powered.iter().copied()) {
                if let Ok(s) = ha.state(sw).await {
                    results.push(json!({"entity_id": sw, "state": brief_from_state(&s).state}));
                }
            }
            let called = if power.switch_off.is_empty() { "switch.turn_on" } else { "switch.turn_off" };
            return Ok(json!({"ok": true, "called": called, "notes": notes, "results": results}));
        }

        let mut body = Map::new();
        body.insert("entity_id".into(), json!(ids));
        for (field, _, _) in SERVICE_FIELDS {
            if let Some(v) = args.get(*field).filter(|v| !v.is_null()) {
                body.insert((*field).into(), v.clone());
            }
        }
        // RGB "white" on colour bulbs often looks bluish; use the white LEDs instead.
        if let Some(k) = args["color_name"]
            .as_str()
            .and_then(jarvis_core::power::white_kelvin)
            .filter(|_| domain == "light")
        {
            body.remove("color_name");
            body.insert("color_temp_kelvin".into(), json!(k));
            notes.push(format!("สีขาวใช้โหมดแสงขาว {k}K"));
        }
        if let Some(extra) = args["extra_json"].as_str().filter(|s| !s.trim().is_empty()) {
            match serde_json::from_str::<Value>(extra) {
                Ok(Value::Object(m)) => {
                    for (k, v) in m {
                        if k != "entity_id" {
                            body.insert(k, v);
                        }
                    }
                }
                _ => return Ok(json!({"ok": false, "error": "extra_json ต้องเป็น JSON object"})),
            }
        }
        let body = Value::Object(body);
        if just_powered {
            // WiFi bulbs need ~2 s minimum after power before they can accept anything.
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let started = std::time::Instant::now();
        ha.call_service(&domain, &service, &body).await?;

        // Read back the real state so the answer reflects what actually happened.
        // Cloud devices (Tuya…) can take a few seconds to report, so poll for on/off.
        let want_state = match service.as_str() {
            "turn_on" => Some("on"),
            "turn_off" => Some("off"),
            _ => None,
        }
        .filter(|_| ONOFF_DOMAINS.contains(&domain.as_str()));
        let mut states = match want_state {
            Some(want) => self.poll_states(ha, &ids, want, Duration::from_secs(3)).await,
            None => {
                tokio::time::sleep(Duration::from_millis(700)).await;
                self.read_states(ha, &ids).await
            }
        };
        let mut state_error = None;
        if let Some(want) = want_state.filter(|_| check.is_none() || service != "turn_on") {
            let bad = |st: &[(String, Option<Value>)]| -> Vec<String> {
                st.iter()
                    .filter(|(_, s)| s.as_ref().is_none_or(|s| s["state"] != want))
                    .map(|(id, _)| id.clone())
                    .collect()
            };
            let first = bad(&states);
            if !first.is_empty() {
                tracing::warn!("{first:?} not {want} after 3 s, resending");
                let mut retry = body.as_object().cloned().unwrap_or_default();
                retry.insert("entity_id".into(), json!(first));
                if let Err(e) = ha.call_service(&domain, &service, &Value::Object(retry)).await {
                    tracing::debug!("resend failed: {e:#}");
                }
                states = self.poll_states(ha, &ids, want, Duration::from_secs(3)).await;
                let still = bad(&states);
                if still.is_empty() {
                    notes.push("ครั้งแรกอุปกรณ์ไม่ตอบสนอง ส่งซ้ำแล้วสำเร็จ".into());
                } else {
                    state_error = Some(format!(
                        "{} ยังไม่เป็น {want} หลังสั่งซ้ำ (อุปกรณ์อาจออฟไลน์หรือไม่ตอบสนอง)",
                        still.join(", ")
                    ));
                }
            }
        }

        // Colour / white / brightness requested? Check the bulbs really took it and resend
        // if not (a bulb that was just powered keeps getting resends until it is up).
        let mut colour_error = None;
        if let Some(expect) = check.filter(|_| domain == "light" && service == "turn_on") {
            let wrong = |states: &[(String, Option<Value>)]| -> Vec<String> {
                states
                    .iter()
                    .filter(|(_, s)| !s.as_ref().is_some_and(|s| expect.met_by(s)))
                    .map(|(id, _)| id.clone())
                    .collect()
            };
            let max_resends = if just_powered { 10 } else { 2 };
            let mut bad = wrong(&states);
            let mut resends = 0;
            while !bad.is_empty() && resends < max_resends {
                resends += 1;
                tokio::time::sleep(Duration::from_millis(if just_powered { 800 } else { 1500 })).await;
                let mut retry = body.as_object().cloned().unwrap_or_default();
                retry.insert("entity_id".into(), json!(bad));
                // A bulb still booting makes HA return an error; just try again.
                if let Err(e) = ha.call_service(&domain, &service, &Value::Object(retry)).await {
                    tracing::debug!("resend #{resends} failed: {e:#}");
                }
                tokio::time::sleep(Duration::from_millis(700)).await;
                states = self.read_states(ha, &ids).await;
                bad = wrong(&states);
            }
            let secs = started.elapsed().as_secs_f32();
            if resends > 0 {
                tracing::info!("light settings applied after {resends} resend(s), {secs:.1} s");
            }
            if !bad.is_empty() {
                notes.push(format!("ส่งคำสั่งซ้ำแล้ว {resends} ครั้ง"));
                colour_error = Some(format!(
                    "หลอด {} ยังไม่เปลี่ยนตามที่สั่ง (ดูค่าจริงใน results)",
                    bad.join(", ")
                ));
            } else if resends > 0 {
                notes.push(format!("หลอดรับคำสั่งหลังส่งซ้ำ {resends} ครั้ง ({secs:.0} วินาที)"));
            }
        }
        let mut results = Vec::new();
        for (id, s) in &states {
            match s {
                Some(s) => {
                    let b = brief_from_state(s);
                    results.push(json!({"entity_id": id, "state": b.state, "detail": b.detail}));
                }
                None => results.push(json!({"entity_id": id, "error": "อ่านสถานะไม่ได้"})),
            }
        }
        if let Some(err) = state_error.or(colour_error) {
            return Ok(json!({"ok": false, "error": err, "notes": notes, "results": results}));
        }
        for sw in &power.switch_off {
            if let Ok(s) = ha.state(sw).await {
                results.push(json!({"entity_id": sw, "state": brief_from_state(&s).state}));
            }
        }
        Ok(json!({"ok": true, "called": format!("{domain}.{service}"), "notes": notes, "results": results}))
    }

    /// Read states every 500 ms until every entity reports `want` or `timeout` passes.
    async fn poll_states(&self, ha: &HaClient, ids: &[String], want: &str, timeout: Duration) -> Vec<(String, Option<Value>)> {
        let start = std::time::Instant::now();
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let states = self.read_states(ha, ids).await;
            let done = states.iter().all(|(_, s)| s.as_ref().is_some_and(|s| s["state"] == want));
            if done || start.elapsed() >= timeout {
                return states;
            }
        }
    }

    async fn read_states(&self, ha: &HaClient, ids: &[String]) -> Vec<(String, Option<Value>)> {
        let mut out = Vec::new();
        for id in ids {
            out.push((id.clone(), ha.state(id).await.ok()));
        }
        out
    }

    /// Make sure the switch feeding `bulb` is on. Returns `None` when nothing had to be
    /// done (switch on, bulb online), else the switch's `last_changed` after power-up.
    async fn power_on_switch(&self, ha: &HaClient, bulb: &str, sw: &str) -> anyhow::Result<Option<String>> {
        let sw_state = ha.state(sw).await?;
        let bulb_online = ha
            .state(bulb)
            .await
            .ok()
            .and_then(|s| s["state"].as_str().map(str::to_string))
            .is_some_and(|s| s != "unavailable" && s != "unknown");
        if sw_state["state"] == "on" {
            return Ok(if bulb_online {
                None
            } else {
                sw_state["last_changed"].as_str().map(str::to_string)
            });
        }
        if let Decision::Deny(reason) =
            ha_policy::check(&self.cfg.home_assistant, "switch", "turn_on", &[sw.to_string()], false)
        {
            anyhow::bail!("เปิดสวิตช์ไฟเลี้ยง {sw} ไม่ได้: {reason}");
        }
        ha.call_service("switch", "turn_on", &json!({"entity_id": [sw]})).await?;
        for _ in 0..10 {
            if let Ok(s) = ha.state(sw).await {
                if s["state"] == "on" {
                    return Ok(Some(s["last_changed"].as_str().unwrap_or_default().to_string()));
                }
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        Ok(Some(String::new()))
    }

    /// Wait until `bulb` reports a state newer than `powered_at` (or a boot timeout).
    /// Used only when there is nothing we can verify after sending the command.
    async fn wait_for_bulb(&self, ha: &HaClient, bulb: &str, sw: &str, powered_at: &str) -> anyhow::Result<Option<String>> {
        // Some bulbs never report after power returns (HA did not notice the outage),
        // so after BOOT we go ahead anyway.
        const BOOT: Duration = Duration::from_secs(8);
        const GIVE_UP: Duration = Duration::from_secs(20);
        let start = std::time::Instant::now();
        while start.elapsed() < GIVE_UP {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let Ok(s) = ha.state(bulb).await else { continue };
            let ok = s["state"].as_str().is_some_and(|st| st != "unavailable" && st != "unknown");
            if !ok {
                continue;
            }
            let newest = [&s["last_updated"], &s["last_reported"]]
                .iter()
                .filter_map(|v| v.as_str())
                .max()
                .unwrap_or("");
            // Same ISO-8601 UTC format, so string order is time order.
            let secs = start.elapsed().as_secs();
            if newest > powered_at || start.elapsed() >= BOOT {
                tracing::info!("{bulb} ready after powering {sw} ({secs} s)");
                return Ok(Some(format!("เปิดสวิตช์ {sw} แล้วรอหลอดบูต {secs} วินาที")));
            }
        }
        anyhow::bail!("เปิดสวิตช์ {sw} แล้ว แต่หลอด {bulb} ยังไม่ออนไลน์ภายใน 20 วินาที")
    }

    async fn ha_assist(&self, args: &Value) -> anyhow::Result<Value> {
        let ha = self.ha()?;
        let text = args["text"].as_str().unwrap_or_default();
        let lang = self
            .cfg
            .general
            .language
            .split('-')
            .next()
            .unwrap_or("th")
            .to_string();
        let v = ha.assist(text, &lang).await?;
        let speech = v["response"]["speech"]["plain"]["speech"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let kind = v["response"]["response_type"].as_str().unwrap_or_default();
        Ok(json!({"ok": kind != "error", "response_type": kind, "speech": speech}))
    }
}

/// What a light should look like after `light.turn_on`, for verification.
#[derive(Clone, Copy)]
struct Expect {
    rgb: Option<[u8; 3]>,
    kelvin: Option<u32>,
    brightness_pct: Option<u32>,
}

impl Expect {
    fn from_args(args: &Value) -> Option<Self> {
        let name = args["color_name"].as_str().unwrap_or_default();
        let kelvin = args["color_temp_kelvin"]
            .as_u64()
            .map(|k| k as u32)
            .or_else(|| jarvis_core::power::white_kelvin(name));
        let rgb = if kelvin.is_some() { None } else { jarvis_core::power::named_rgb(name) };
        let brightness_pct = args["brightness_pct"].as_u64().map(|b| b as u32);
        (rgb.is_some() || kelvin.is_some() || brightness_pct.is_some()).then_some(Self {
            rgb,
            kelvin,
            brightness_pct,
        })
    }

    fn met_by(&self, state: &Value) -> bool {
        if state["state"] != "on" {
            return false;
        }
        let a = &state["attributes"];
        if let Some(want) = self.rgb {
            if !rgb_of(state).is_some_and(|c| jarvis_core::power::colour_matches(c, want)) {
                return false;
            }
        }
        if let Some(k) = self.kelvin {
            let ok = a["color_mode"] == "color_temp"
                && a["color_temp_kelvin"].as_f64().is_some_and(|v| (v - k as f64).abs() <= 500.0);
            if !ok {
                return false;
            }
        }
        if let Some(b) = self.brightness_pct {
            let ok = a["brightness"]
                .as_f64()
                .is_some_and(|v| (v / 255.0 * 100.0 - b as f64).abs() <= 6.0);
            if !ok {
                return false;
            }
        }
        true
    }
}

fn rgb_of(state: &Value) -> Option<[u8; 3]> {
    let a = state["attributes"]["rgb_color"].as_array()?;
    if a.len() != 3 {
        return None;
    }
    Some([
        a[0].as_u64()? as u8,
        a[1].as_u64()? as u8,
        a[2].as_u64()? as u8,
    ])
}

fn is_interesting(domain: &str) -> bool {
    matches!(
        domain,
        "light" | "switch" | "fan" | "climate" | "cover" | "media_player" | "lock"
            | "alarm_control_panel" | "sensor" | "binary_sensor" | "vacuum" | "scene"
            | "humidifier" | "water_heater" | "input_boolean" | "weather"
    )
}

fn compact(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() > 80 {
        format!("{}…", s.chars().take(80).collect::<String>())
    } else {
        s
    }
}
