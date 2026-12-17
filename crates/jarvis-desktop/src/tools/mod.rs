//! Function tools exposed to the voice model.

pub mod energy;
pub mod geolocation;
pub mod home_assistant;
pub mod info;
pub mod mcp;
pub mod search;
pub mod system;
pub mod timers;
pub mod weather;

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
    /// Timers and reminders (owned by the backend so they outlive the session).
    timers: Option<timers::TimerHub>,
    /// Whole-house meters and tariff, discovered from Home Assistant at session start.
    energy: Option<Arc<energy::EnergySetup>>,
    /// Web search through a second Live model (see `search.rs`).
    search: Option<search::WebSearch>,
    /// Fuel / gold / news client when that tool group is enabled.
    info: Option<info::InfoClient>,
    /// Open-Meteo client when the weather tool is enabled.
    weather: Option<weather::WeatherClient>,
}

/// Service-data fields the model may pass (Gemini rejects free-form OBJECT schemas,
/// so the common ones are spelled out and anything else goes in `extra_json`).
/// Upper bound on entities returned by `ha_get_states` (keeps tokens and latency down).
const MAX_STATES: usize = 60;
/// Domains whose state is literally "on"/"off" after turn_on/turn_off.
const ONOFF_DOMAINS: &[&str] = &["light", "switch", "fan", "input_boolean", "humidifier"];
/// Longest delay accepted for a scheduled command.
const MAX_DELAY_S: u64 = 3600;

/// A resolved "here" for weather/location questions.
struct Here {
    place: weather::Place,
    source: &'static str,
    accuracy_m: Option<f64>,
}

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
        let weather = cfg
            .tools
            .weather
            .then(|| {
                weather::WeatherClient::new()
                    .inspect_err(|e| tracing::warn!("weather client: {e:#}"))
                    .ok()
            })
            .flatten();
        let info = cfg
            .tools
            .daily_info
            .then(|| info::InfoClient::new().inspect_err(|e| tracing::warn!("info client: {e:#}")).ok())
            .flatten();
        Self {
            cfg,
            ha,
            info,
            search: None,
            weather,
            energy: None,
            timers: None,
            area_of,
            mcp,
            user_turns: Arc::default(),
            confirm: Arc::default(),
            history: Arc::default(),
        }
    }

    /// Attach the whole-house energy setup discovered from Home Assistant.
    pub fn with_energy(mut self, setup: Option<energy::EnergySetup>) -> Self {
        self.energy = setup.map(Arc::new);
        self
    }

    /// Enable `web_search` (needs the API key; off when the main model searches itself).
    pub fn with_search(mut self, api_key: &str) -> Self {
        let t = &self.cfg.tools;
        if t.web_search && !t.google_search && !api_key.trim().is_empty() {
            self.search = Some(search::WebSearch::new(api_key, &t.web_search_model));
        }
        self
    }

    pub fn with_timers(mut self, hub: timers::TimerHub) -> Self {
        self.timers = Some(hub);
        self
    }

    /// Shared counter the session increments whenever the user says or types something.
    pub fn user_turns(&self) -> Arc<AtomicU64> {
        self.user_turns.clone()
    }

    pub fn gemini_tools(&self) -> Vec<Tool> {
        let mut decls = Vec::new();
        if self.timers.is_some() {
            decls.push(FunctionDeclaration {
                name: "set_timer".into(),
                description: "ตั้งตัวจับเวลาหรือเตือนความจำ เมื่อครบเวลาแอปจะส่งเสียงและบอกผู้ใช้เอง (ใช้ได้แม้ปิดบทสนทนาไปแล้ว) \
ใส่ minutes และ/หรือ seconds รวมกันไม่เกิน 24 ชั่วโมง; label = สิ่งที่ต้องเตือน เช่น \"ไข่ต้ม\", \"ไปรับลูก\"".into(),
                parameters: Some(json!({
                    "type": "OBJECT",
                    "properties": {
                        "minutes": {"type": "NUMBER"},
                        "seconds": {"type": "NUMBER"},
                        "label": {"type": "STRING"}
                    },
                    "required": ["label"]
                })),
            });
            decls.push(FunctionDeclaration {
                name: "list_timers".into(),
                description: "ดูตัวจับเวลา/การเตือนที่ยังเดินอยู่และเวลาที่เหลือ".into(),
                parameters: None,
            });
            decls.push(FunctionDeclaration {
                name: "cancel_timer".into(),
                description: "ยกเลิกตัวจับเวลาที่ชื่อมีคำว่า label (ไม่ใส่ = ยกเลิกทั้งหมด)".into(),
                parameters: Some(json!({
                    "type": "OBJECT",
                    "properties": {"label": {"type": "STRING"}}
                })),
            });
        }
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
        if self.search.is_some() {
            decls.push(FunctionDeclaration {
                name: "web_search".into(),
                description: "ค้นหาข้อมูลล่าสุดบนเว็บด้วย Google Search (ใช้เวลา 5-15 วินาที): ผลกีฬา ราคาหุ้น เหตุการณ์ \
ข่าวเชิงลึก ข้อมูลทั่วไปที่ต้องเป็นปัจจุบัน; ได้คำตอบสรุป (answer) และแหล่งอ้างอิง (sources)".into(),
                parameters: Some(json!({
                    "type": "OBJECT",
                    "properties": {
                        "query": {"type": "STRING", "description": "คำถามที่จะค้น เขียนให้ครบในตัว เช่น ผลฟุตบอลพรีเมียร์ลีกนัดล่าสุด, ราคาหุ้น PTT วันนี้"}
                    },
                    "required": ["query"]
                })),
            });
        }
        if self.info.is_some() {
            decls.push(FunctionDeclaration {
                name: "get_oil_prices".into(),
                description: "ราคาน้ำมันขายปลีกวันนี้และพรุ่งนี้ (บาท/ลิตร ปั๊มบางจาก กทม.) ทุกชนิด: ดีเซล แก๊สโซฮอล์ 91/95 E20 E85 เบนซินพรีเมียม".into(),
                parameters: None,
            });
            decls.push(FunctionDeclaration {
                name: "get_gold_price".into(),
                description: "ราคาทองคำ 96.5% ตามประกาศสมาคมค้าทองคำล่าสุด: ทองคำแท่งรับซื้อ/ขายออก, ทองรูปพรรณ, การเปลี่ยนแปลงจากเมื่อวาน".into(),
                parameters: None,
            });
            decls.push(FunctionDeclaration {
                name: "get_news".into(),
                description: "พาดหัวข่าวล่าสุดภาษาไทย (Google News) พร้อมชื่อสำนักข่าวและเวลา; ใส่ query เพื่อหาข่าวเรื่องนั้น".into(),
                parameters: Some(json!({
                    "type": "OBJECT",
                    "properties": {
                        "query": {"type": "STRING", "description": "หัวข้อข่าว เช่น เศรษฐกิจ, ฟุตบอล, ราคาทอง; ว่าง = ข่าวเด่น"},
                        "limit": {"type": "INTEGER", "description": "จำนวนข่าว 1-8 (ค่าเริ่มต้น 5)"}
                    }
                })),
            });
        }
        if self.weather.is_some() {
            decls.push(FunctionDeclaration {
                name: "get_weather".into(),
                description: "สภาพอากาศปัจจุบันและพยากรณ์รายวัน (Open-Meteo): อุณหภูมิ, ความชื้น, โอกาสฝน, ลม, UV; ไม่ระบุ location = ตำแหน่งบ้าน".into(),
                parameters: Some(json!({
                    "type": "OBJECT",
                    "properties": {
                        "location": {"type": "STRING", "description": "ชื่อเมือง/จังหวัด ไทยหรืออังกฤษ เช่น เชียงใหม่, Tokyo; เว้นว่าง = บ้าน"},
                        "days": {"type": "INTEGER", "description": "จำนวนวันพยากรณ์ 1-7 (1 = วันนี้, 2 = ถึงพรุ่งนี้)"},
                        "hourly": {"type": "BOOLEAN", "description": "true เมื่อถามช่วงเวลา เช่น ฝนจะตกกี่โมง, คืนนี้, บ่ายนี้ (ได้รายชั่วโมง 24 ชม.ข้างหน้า)"}
                    }
                })),
            });
            decls.push(FunctionDeclaration {
                name: "get_location".into(),
                description: "ตำแหน่งปัจจุบันของบ้าน/เครื่อง: ตำบล อำเภอ จังหวัด และความแม่นยำ".into(),
                parameters: None,
            });
            decls.push(FunctionDeclaration {
                name: "set_home_location".into(),
                description: "บันทึกตำแหน่งบ้านตามที่ผู้ใช้บอก (ใช้กับอากาศและ get_location ครั้งต่อไป) เช่น ผู้ใช้แก้ว่า 'บ้านอยู่ตำบลพะวง อำเภอเมืองสงขลา'".into(),
                parameters: Some(json!({
                    "type": "OBJECT",
                    "properties": {
                        "place": {"type": "STRING", "description": "ตำบล อำเภอ จังหวัด ตามที่ผู้ใช้พูด เช่น ตำบลพะวง อำเภอเมืองสงขลา จังหวัดสงขลา; ว่าง = ลบแล้วกลับไปหาอัตโนมัติ"}
                    },
                    "required": ["place"]
                })),
            });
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
                name: "ha_history".into(),
                description: "ประวัติย้อนหลังจาก Home Assistant เช่น อุณหภูมิห้องสูงสุด/ต่ำสุดวันนี้และกี่โมง, ไฟเปิดตอนไหน, ประตูเปิดกี่ครั้ง; \
ต้องรู้ entity_id ก่อน (หาด้วย ha_get_states เช่น domain=sensor, query=temperature, area=ห้อง) \
ถามว่าอุปกรณ์ (ปั๊มน้ำ แอร์ เครื่องซักผ้า) ทำงานกี่ครั้ง/นานเท่าไร ให้ใช้เซนเซอร์กำลังไฟ (หน่วย W) ของอุปกรณ์นั้น แล้วอ่านจาก runs — ไม่ใช่สวิตช์ ซึ่งมักเปิดค้างตลอด; \
ค่าเริ่มต้นคือตั้งแต่เที่ยงคืนวันนี้".into(),
                parameters: Some(json!({
                    "type": "OBJECT",
                    "properties": {
                        "entity_ids": {"type": "ARRAY", "items": {"type": "STRING"}},
                        "hours": {"type": "NUMBER", "description": "ย้อนหลังกี่ชั่วโมง (ไม่ใส่ = ตั้งแต่เที่ยงคืนวันนี้, สูงสุด 168)"}
                    },
                    "required": ["entity_ids"]
                })),
            });
            decls.push(FunctionDeclaration {
                name: "ha_power_now".into(),
                description: "กำลังไฟฟ้าที่บ้านใช้อยู่ตอนนี้ (วัตต์): ยอดรวมทั้งบ้าน และอุปกรณ์ไหนกินไฟเท่าไร".into(),
                parameters: None,
            });
            decls.push(FunctionDeclaration {
                name: "ha_statistics".into(),
                description: "สถิติระยะยาวจาก Home Assistant (เก็บไว้หลายเดือน): การใช้ไฟฟ้าเป็นหน่วย (kWh) และค่าไฟโดยประมาณ, \
ชั่วโมง/วัน/เดือนที่ใช้มากสุด-น้อยสุด, ช่วงเวลาของวันที่ใช้ไฟมากสุดโดยเฉลี่ย (typical_day), \
หรือค่าเฉลี่ย/สูงสุด/ต่ำสุดของเซนเซอร์ (อุณหภูมิ ความชื้น) ย้อนหลังหลายวัน; \
ไม่ใส่ entity_ids = มิเตอร์ไฟฟ้าหลักของบ้าน".into(),
                parameters: Some(json!({
                    "type": "OBJECT",
                    "properties": {
                        "entity_ids": {"type": "ARRAY", "items": {"type": "STRING"}},
                        "range": {"type": "STRING", "enum": ["today", "yesterday", "last_7_days", "last_30_days", "billing_cycle", "last_billing_cycle", "this_month", "last_month", "last_12_months"], "description": "billing_cycle = รอบบิลค่าไฟปัจจุบัน; this_month = เดือนปฏิทิน"},
                        "period": {"type": "STRING", "enum": ["hour", "day", "month"], "description": "ขนาดช่วง: hour = รายชั่วโมง (หาช่วงเวลาที่ใช้มากสุด), day = รายวัน, month = รายเดือน"}
                    },
                    "required": ["range", "period"]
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
            "get_weather" => format!("อากาศ {}", args["location"].as_str().filter(|s| !s.is_empty()).unwrap_or("บ้าน")),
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
            "get_weather" => self.get_weather(args).await,
            "web_search" => match &self.search {
                None => Err(anyhow::anyhow!("การค้นเว็บถูกปิดอยู่")),
                Some(s) => s.search(args["query"].as_str().unwrap_or("")).await,
            },
            "get_oil_prices" | "get_gold_price" | "get_news" => match &self.info {
                None => Err(anyhow::anyhow!("เครื่องมือข้อมูลประจำวันถูกปิดอยู่")),
                Some(c) => match name {
                    "get_oil_prices" => c.oil_prices().await,
                    "get_gold_price" => c.gold_price().await,
                    _ => {
                        let limit = args["limit"].as_u64().unwrap_or(5) as usize;
                        c.news(args["query"].as_str().unwrap_or(""), limit).await
                    }
                },
            },
            "get_location" => self.get_location().await,
            "set_home_location" => self.set_home_location(args).await,
            "ha_get_states" => self.ha_get_states(args).await,
            "ha_history" => self.ha_history(args).await,
            "ha_statistics" => self.ha_statistics(args).await,
            "ha_power_now" => self.ha_power_now().await,
            "ha_call_service" => self.ha_call_service(args).await,
            "ha_assist" => self.ha_assist(args).await,
            "ha_undo_last_change" => self.ha_undo_last_change().await,
            "set_timer" | "list_timers" | "cancel_timer" => self.timer_tool(name, args),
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

    fn weather_client(&self) -> anyhow::Result<&weather::WeatherClient> {
        self.weather
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("เครื่องมืออากาศ/ตำแหน่งถูกปิดอยู่"))
    }

    async fn get_weather(&self, args: &Value) -> anyhow::Result<Value> {
        let w = self.weather_client()?;
        let days = args["days"].as_u64().unwrap_or(1);
        let hourly = args["hourly"].as_bool().unwrap_or(false);
        let named = args["location"].as_str().map(str::trim).filter(|s| !s.is_empty());
        let (place, here) = match named {
            Some(loc) => (w.place(loc).await?, None),
            None => {
                let h = self.where_am_i().await?;
                (h.place.clone(), Some(h))
            }
        };
        let mut v = w.weather_at(&place, days, hourly).await?;
        if let Some(h) = here {
            v["location_source"] = json!(h.source);
        }
        Ok(v)
    }

    /// Remember where home is, from what the user said (empty `place` = forget it).
    async fn set_home_location(&self, args: &Value) -> anyhow::Result<Value> {
        let w = self.weather_client()?;
        let q = args["place"].as_str().unwrap_or_default().trim();
        if q.is_empty() {
            geolocation::save_home(None)?;
            return Ok(json!({"ok": true, "cleared": true, "note": "กลับไปหาตำแหน่งอัตโนมัติ"}));
        }
        let p = w.place(q).await?;
        let home = geolocation::SavedHome {
            name: p.label(),
            latitude: p.latitude,
            longitude: p.longitude,
        };
        geolocation::save_home(Some(&home))?;
        tracing::info!("home location saved: {} ({:.4},{:.4})", home.name, home.latitude, home.longitude);
        Ok(json!({
            "ok": true,
            "saved": home.name,
            "latitude": home.latitude,
            "longitude": home.longitude,
            "note": "อ่านชื่อที่บันทึกให้ผู้ใช้ฟัง ถ้าไม่ตรงให้ผู้ใช้บอกใหม่พร้อมอำเภอ/จังหวัด"
        }))
    }

    async fn get_location(&self) -> anyhow::Result<Value> {
        let h = self.where_am_i().await?;
        Ok(json!({
            "ok": true,
            "address": h.place.name,
            "source": h.source,
            "latitude": h.place.latitude,
            "longitude": h.place.longitude,
            "accuracy_m": h.accuracy_m,
        }))
    }

    /// Home/here: the configured place name, else Home Assistant's home coordinates,
    /// else this computer's position. Coordinates get a Thai address when possible.
    async fn where_am_i(&self) -> anyhow::Result<Here> {
        let w = self.weather_client()?;
        if let Some(h) = geolocation::load_saved_home() {
            return Ok(Here {
                place: weather::Place::at(h.name, h.latitude, h.longitude),
                source: "ตำแหน่งบ้านที่ผู้ใช้บอกไว้",
                accuracy_m: None,
            });
        }
        let home_name = self.cfg.tools.weather_location.trim();
        if !home_name.is_empty() {
            return Ok(Here {
                place: w.place(home_name).await?,
                source: "ตำแหน่งบ้านที่ตั้งไว้ในแอป",
                accuracy_m: None,
            });
        }
        let mut why = Vec::new();
        let mut found = None;
        if let Some(ha) = &self.ha {
            // HA may be unreachable (it already failed at connect); don't stall the reply.
            match tokio::time::timeout(Duration::from_secs(3), ha.home_location()).await {
                Ok(Ok((name, lat, lon))) => {
                    found = Some((format!("บ้าน ({name})"), lat, lon, "พิกัดบ้านใน Home Assistant", None))
                }
                Ok(Err(e)) => why.push(format!("Home Assistant: {e:#}")),
                Err(_) => why.push("Home Assistant: ไม่ตอบภายใน 3 วินาที".into()),
            }
        }
        if found.is_none() && self.cfg.tools.weather_device_location {
            match geolocation::device_position().await {
                Ok(p) => {
                    found = Some((
                        "ตำแหน่งปัจจุบันของเครื่อง".into(),
                        p.latitude,
                        p.longitude,
                        "ตำแหน่งเครื่องจาก Windows Location",
                        Some(p.accuracy_m.round()),
                    ))
                }
                Err(e) => why.push(format!("ตำแหน่งเครื่อง: {e:#}")),
            }
        }
        let Some((fallback, lat, lon, source, accuracy_m)) = found else {
            anyhow::bail!(
                "ไม่รู้ตำแหน่ง ให้ถามผู้ใช้ว่าเมืองไหน ({})",
                if why.is_empty() { "ไม่มีแหล่งตำแหน่ง".to_string() } else { why.join("; ") }
            );
        };
        for w in &why {
            tracing::info!("location: {w}");
        }
        let name = match w.reverse(lat, lon).await {
            Ok(addr) => addr,
            Err(e) => {
                tracing::warn!("reverse geocode: {e:#}");
                fallback
            }
        };
        Ok(Here {
            place: weather::Place::at(name, lat, lon),
            source,
            accuracy_m,
        })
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

    fn timer_tool(&self, name: &str, args: &Value) -> anyhow::Result<Value> {
        let Some(hub) = &self.timers else {
            return Ok(json!({"ok": false, "error": "ตัวจับเวลาใช้ไม่ได้ในตอนนี้"}));
        };
        let remaining = |at: chrono::DateTime<chrono::Local>| (at - chrono::Local::now()).num_seconds().max(0);
        Ok(match name {
            "set_timer" => {
                let secs = args["minutes"].as_f64().unwrap_or(0.0) * 60.0 + args["seconds"].as_f64().unwrap_or(0.0);
                if !(1.0..=timers::MAX_TIMER_SECS as f64).contains(&secs) {
                    return Ok(json!({"ok": false, "error": "ต้องระบุเวลา 1 วินาที ถึง 24 ชั่วโมง"}));
                }
                let label = args["label"].as_str().unwrap_or("");
                let at = hub.set(secs.round() as u64, label);
                json!({"ok": true, "label": label, "fires_at": at.format("%H:%M:%S").to_string(), "in_seconds": secs.round()})
            }
            "cancel_timer" => {
                let removed = hub.cancel(args["label"].as_str().unwrap_or(""));
                json!({"ok": !removed.is_empty(), "cancelled": removed})
            }
            _ => json!({"ok": true, "timers": hub.list().iter().map(|(l, at)| json!({
                "label": l, "fires_at": at.format("%H:%M:%S").to_string(), "seconds_left": remaining(*at)
            })).collect::<Vec<_>>()}),
        })
    }

    /// The whole-house energy setup: discovered at session start, else built from states.
    fn energy_setup(&self, states: &[Value]) -> Option<Arc<energy::EnergySetup>> {
        self.energy.clone().or_else(|| {
            energy::EnergySetup::from_states(states, &self.cfg.home_assistant.main_energy_entity).map(Arc::new)
        })
    }

    async fn ha_statistics(&self, args: &Value) -> anyhow::Result<Value> {
        use chrono::{Datelike, Local};
        let ha = self.ha()?;
        let hcfg = &self.cfg.home_assistant;
        let mut ids: Vec<String> = args["entity_ids"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        ids.retain(|id| !hcfg.is_hidden(id));
        ids.truncate(6);
        let range = args["range"].as_str().unwrap_or("today");
        let period = match args["period"].as_str().unwrap_or("day") {
            p @ ("hour" | "day" | "month") => p,
            _ => "day",
        };
        let states = ha.states().await?;
        let by_id: HashMap<&str, &Value> = states.iter().filter_map(|s| Some((s["entity_id"].as_str()?, s))).collect();
        let setup = self.energy_setup(&states);
        let r2 = |x: f64| (x * 100.0).round() / 100.0;

        // Billing cycle: from the billing meters' last reset when they have one.
        let billing_day = setup
            .as_ref()
            .and_then(|s| s.billing.first())
            .and_then(|id| by_id.get(id.as_str()))
            .and_then(|s| s["attributes"]["last_reset"].as_str())
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.with_timezone(&Local).day())
            .unwrap_or(hcfg.billing_day);
        let Some((start, end)) = home_assistant::range_bounds(range, Local::now(), billing_day) else {
            return Ok(json!({"ok": false, "error": format!("ไม่รู้จักช่วงเวลา {range}")}));
        };
        let fmt = |t: chrono::DateTime<chrono::Utc>| t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string();

        // What the bill of the current cycle looks like right now (same figure as the dashboard).
        let (tariff, tiered) = match &setup {
            Some(s) => s.tariff(&by_id, hcfg.electricity_rate),
            None => (jarvis_core::tariff::Tariff::flat(hcfg.electricity_rate), false),
        };
        let cycle_kwh: Option<f64> = setup.as_ref().and_then(|s| {
            let v: Vec<f64> = s.billing.iter().filter_map(|id| by_id.get(id.as_str()).and_then(|st| energy::kwh_of(st))).collect();
            (!v.is_empty()).then(|| v.iter().sum())
        });
        // Price of "one more unit" at today's position in the tiers (for days / appliances).
        let marginal_rate = cycle_kwh.map(|k| tariff.marginal_cost(k, 1.0)).unwrap_or_else(|| tariff.marginal_cost(0.0, 1.0));

        if !ids.is_empty() {
            // Specific sensors.
            let stats = ha.statistics(&ids, start, end, period).await?;
            let mut out = Vec::new();
            for id in &ids {
                let st = by_id.get(id.as_str());
                let unit = st.and_then(|s| s["attributes"]["unit_of_measurement"].as_str()).unwrap_or("");
                let buckets = stats[id].as_array().cloned().unwrap_or_default();
                let mut s = home_assistant::summarize_statistics(&buckets, period, unit, Some(r2(marginal_rate)));
                s["entity_id"] = json!(id);
                s["name"] = json!(st.and_then(|s| s["attributes"]["friendly_name"].as_str()).unwrap_or(id));
                out.push(s);
            }
            return Ok(json!({"ok": true, "range": range, "from": fmt(start), "to": fmt(end), "statistics": out,
                "cost_note": "estimated_cost_baht = หน่วย × ราคาหน่วยถัดไปของรอบบิลนี้ (รวม Ft และ VAT)"}));
        }

        // Whole house: add up the meters on separate circuits.
        let Some(setup) = setup.filter(|s| !s.month.is_empty()) else {
            return Ok(json!({"ok": false, "error": "ไม่พบมิเตอร์ไฟฟ้าใน Home Assistant"}));
        };
        // A billing cycle does not line up with calendar months: use daily buckets.
        let period = if period == "month" && range.contains("billing_cycle") { "day" } else { period };
        let mut combined: std::collections::BTreeMap<i64, f64> = Default::default();
        let mut per_meter = Vec::new();
        // Hourly/daily detail comes from the live power meters (mean W × time): every
        // meter is sampled continuously, whereas some energy counters (cloud air
        // conditioners) only post yesterday's total once a day, in one lump.
        let from_power = !setup.power.is_empty() && matches!(period, "hour" | "day");
        if from_power {
            use chrono::TimeZone;
            let stats = ha.statistics(&setup.power, start, end, "hour").await?;
            let end_ms = end.timestamp_millis();
            for id in &setup.power {
                let st = by_id.get(id.as_str());
                let to_kw = if st.is_some_and(|s| s["attributes"]["unit_of_measurement"] == "kW") { 1.0 } else { 0.001 };
                let mut total = 0.0;
                for b in stats[id].as_array().into_iter().flatten() {
                    let (Some(t), Some(mean)) = (b["start"].as_i64(), b["mean"].as_f64()) else { continue };
                    // The running hour only counts for the part that has passed.
                    let hours = ((end_ms.min(t + 3_600_000) - t) as f64 / 3_600_000.0).clamp(0.0, 1.0);
                    let kwh = mean * to_kw * hours;
                    let key = if period == "day" {
                        Local
                            .timestamp_millis_opt(t)
                            .earliest()
                            .and_then(|d| Local.from_local_datetime(&d.date_naive().and_hms_opt(0, 0, 0)?).earliest())
                            .map(|d| d.timestamp_millis())
                            .unwrap_or(t)
                    } else {
                        t
                    };
                    *combined.entry(key).or_default() += kwh;
                    total += kwh;
                }
                per_meter.push(json!({
                    "name": st.and_then(|s| s["attributes"]["friendly_name"].as_str()).unwrap_or(id),
                    "entity_id": id,
                    "kwh": r2(total),
                }));
            }
        } else {
            let stats = ha.statistics(&setup.month, start, end, period).await?;
            for id in &setup.month {
                let st = by_id.get(id.as_str());
                let scale = match st.and_then(|s| s["attributes"]["unit_of_measurement"].as_str()).unwrap_or("") {
                    "Wh" => 0.001,
                    "MWh" => 1000.0,
                    _ => 1.0,
                };
                let mut total = 0.0;
                for b in stats[id].as_array().into_iter().flatten() {
                    if let (Some(t), Some(c)) = (b["start"].as_i64(), b["change"].as_f64()) {
                        *combined.entry(t).or_default() += c * scale;
                        total += c * scale;
                    }
                }
                per_meter.push(json!({
                    "name": st.and_then(|s| s["attributes"]["friendly_name"].as_str()).unwrap_or(id),
                    "entity_id": id,
                    "kwh": r2(total),
                }));
            }
        }
        let buckets: Vec<Value> = combined.iter().map(|(t, c)| json!({"start": t, "change": c})).collect();
        let mut house = home_assistant::summarize_statistics(&buckets, period, "kWh", None);
        house["name"] = json!("ทั้งบ้าน (รวมทุกมิเตอร์)");
        house["meters"] = json!(per_meter);
        if from_power {
            house["source"] = json!("คำนวณจากกำลังไฟเฉลี่ยรายชั่วโมงของทุกมิเตอร์");
        }
        let total = house["total"].as_f64().unwrap_or(0.0);
        let whole_bill = matches!(range, "billing_cycle" | "last_billing_cycle" | "this_month" | "last_month");
        if whole_bill {
            house["bill"] = energy::bill_json(&tariff, tiered, total);
        } else {
            house["estimated_cost_baht"] = json!((total * marginal_rate).round());
            house["cost_note"] = json!(format!(
                "คิดจากราคาหน่วยถัดไปของรอบบิลนี้ {:.2} บาท/หน่วย (รวม Ft และ VAT)", marginal_rate
            ));
        }
        let mut res = json!({"ok": true, "range": range, "from": fmt(start), "to": fmt(end), "statistics": [house]});
        if let Some(k) = cycle_kwh {
            let mut now = energy::bill_json(&tariff, tiered, k);
            now["note"] = json!("ยอดสะสมของรอบบิลปัจจุบันจากมิเตอร์รอบบิล (ตรงกับแดชบอร์ด) ใช้ตัวเลขนี้เมื่อถามค่าไฟ/หน่วยไฟรอบบิลนี้หรือเดือนนี้");
            now["cycle_starts_on_day"] = json!(billing_day);
            // Simple projection to the end of the cycle from the daily average so far.
            if let Some((c0, _)) = home_assistant::range_bounds("billing_cycle", Local::now(), billing_day) {
                let days = ((chrono::Utc::now() - c0).num_minutes() as f64 / 1440.0).max(0.5);
                let projected = k / days * 30.4;
                now["projected_full_cycle"] = json!({
                    "kwh": projected.round(),
                    "estimated_baht": tariff.bill(projected).total.round(),
                    "based_on_days": r2(days),
                });
            }
            res["billing_cycle_now"] = now;
        }
        Ok(res)
    }

    /// Live power: house total (meters on separate circuits added up) and what is using it.
    async fn ha_power_now(&self) -> anyhow::Result<Value> {
        let ha = self.ha()?;
        let states = ha.states().await?;
        let by_id: HashMap<&str, &Value> = states.iter().filter_map(|s| Some((s["entity_id"].as_str()?, s))).collect();
        let setup = self.energy_setup(&states);
        let now = chrono::Utc::now();
        let hcfg = &self.cfg.home_assistant;
        let row = |id: &str, name: Option<&str>| -> Option<Value> {
            let st = by_id.get(id)?;
            let w = energy::watts_of(st)?;
            let age = energy::age_secs(st, now).unwrap_or(0);
            let mut v = json!({
                "name": name.or(st["attributes"]["friendly_name"].as_str()).unwrap_or(id),
                "watts": w.round(),
                "updated_seconds_ago": age,
            });
            // Cloud-polled sensors (e.g. air conditioners) report every few minutes.
            // Sensors that only report on change sit at 0 W for hours: that is not stale.
            if age > 90 && w > 50.0 {
                v["stale"] = json!(true);
            }
            // Just switched on: the appliance's own figure lags the real draw.
            if energy::still_settling(id, &by_id, now) {
                v["stale"] = json!(true);
                v["note"] = json!("เพิ่งเปิดไม่ถึง 15 นาที ค่าที่อุปกรณ์รายงานยังต่ำกว่าความจริง ส่วนต่างไปรวมอยู่ใน other_untracked_watts");
            }
            Some(v)
        };
        let mut meters = Vec::new();
        let mut total = None;
        if let Some(s) = setup.as_ref().filter(|s| !s.power.is_empty()) {
            for id in &s.power {
                if let Some(r) = row(id, None) {
                    total = Some(total.unwrap_or(0.0) + r["watts"].as_f64().unwrap_or(0.0));
                    meters.push(r);
                }
            }
        }
        // Device breakdown: the dashboard's list, else every named power sensor.
        let mut devices = Vec::new();
        match setup.as_ref().filter(|s| !s.devices.is_empty()) {
            Some(s) => {
                for (id, name) in &s.devices {
                    if let Some(r) = row(id, Some(name)) {
                        devices.push(r);
                    }
                }
            }
            None => {
                for s in &states {
                    let id = s["entity_id"].as_str().unwrap_or("");
                    if s["attributes"]["device_class"] == "power" && !hcfg.is_hidden(id) {
                        if let Some(r) = row(id, None) {
                            devices.push(r);
                        }
                    }
                }
                devices.truncate(20);
            }
        }
        let Some(total) = total.or_else(|| {
            // No setup: the largest power reading is the best guess for the main meter.
            devices.iter().filter_map(|d| d["watts"].as_f64()).max_by(|a, b| a.total_cmp(b))
        }) else {
            return Ok(json!({"ok": false, "error": "ไม่พบเซนเซอร์กำลังไฟใน Home Assistant"}));
        };
        let listed: f64 = devices.iter().filter_map(|d| d["watts"].as_f64()).sum();
        let mut res = json!({
            "ok": true,
            "total_watts": total.round(),
            "meters_added_up": meters,
            "devices": devices,
        });
        if setup.as_ref().is_some_and(|s| !s.devices.is_empty()) {
            let rest = total - listed;
            if rest < 60.0 {
                // The appliances add up to (or beyond) the whole meter: impossible, so
                // at least one appliance figure is an old, higher reading.
                res["other_untracked_watts"] = Value::Null;
                res["breakdown_unreliable"] = json!("ผลรวมอุปกรณ์เท่ากับหรือเกินมิเตอร์รวม แปลว่ามีอุปกรณ์ (มักเป็นแอร์) รายงานค่าเก่าที่สูงกว่าความจริง: เชื่อ total_watts ได้ แต่ตัวเลขรายอุปกรณ์เป็นค่าประมาณ");
            } else {
                res["other_untracked_watts"] = json!(rest.round());
            }
        }
        if res["meters_added_up"].as_array().into_iter().flatten().chain(res["devices"].as_array().into_iter().flatten()).any(|d| d["stale"] == true) {
            res["note"] = json!("ค่าที่ stale=true มาจากเซนเซอร์ที่รายงานทุกหลายนาที (เช่น แอร์) ตัวเลขรวมอาจคลาดเคลื่อนช่วงที่อุปกรณ์เพิ่งเปิด/ปิด ให้บอกว่าเป็นค่าประมาณ");
        }
        Ok(res)
    }

    async fn ha_history(&self, args: &Value) -> anyhow::Result<Value> {
        use chrono::{Local, TimeZone, Utc};
        let ha = self.ha()?;
        let ids: Vec<String> = args["entity_ids"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        let ids: Vec<String> = ids
            .into_iter()
            .filter(|id| !self.cfg.home_assistant.is_hidden(id))
            .take(10)
            .collect();
        if ids.is_empty() {
            return Ok(json!({"ok": false, "error": "ต้องระบุ entity_ids (หาด้วย ha_get_states ก่อน)"}));
        }
        let end = Utc::now();
        let start = match args["hours"].as_f64().filter(|h| *h > 0.0) {
            Some(h) => end - chrono::Duration::minutes((h.min(168.0) * 60.0) as i64),
            None => {
                let midnight = Local::now().date_naive().and_hms_opt(0, 0, 0).unwrap();
                Local
                    .from_local_datetime(&midnight)
                    .single()
                    .map(|t| t.with_timezone(&Utc))
                    .unwrap_or(end - chrono::Duration::hours(24))
            }
        };
        let series = ha.history(&ids, start, end).await?;
        let mut out = Vec::new();
        for (id, points) in &series {
            let mut s = home_assistant::summarize_history(points, end);
            s["entity_id"] = json!(id);
            out.push(s);
        }
        let fmt = |t: chrono::DateTime<Utc>| t.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string();
        Ok(json!({"ok": true, "from": fmt(start), "to": fmt(end), "history": out}))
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


#[cfg(test)]
mod live_tests {
    use super::*;

    /// Saves the real home location:
    /// `$env:JARVIS_HOME_PLACE="..."; cargo test -p jarvis-desktop live_set_home -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_set_home() {
        let Ok(place) = std::env::var("JARVIS_HOME_PLACE") else {
            return;
        };
        let cfg = crate::config_store::load_config();
        let reg = ToolRegistry::new(Arc::new(cfg), None, HashMap::new(), None);
        let v = reg.call("set_home_location", &json!({"place": place})).await;
        println!("{}", serde_json::to_string_pretty(&v).unwrap());
        assert_eq!(v["ok"], true);
    }

    /// Uses the real saved settings and keyring token:
    /// `cargo test -p jarvis-desktop live_home_weather -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_home_weather() {
        let cfg = crate::config_store::load_config();
        let secrets = crate::config_store::load_secrets(&cfg);
        let ha = HaClient::new(&cfg.home_assistant.url, &secrets.ha_token).ok();
        if let Some(ha) = &ha {
            println!("HA home: {:?}", ha.home_location().await);
        }
        println!("device: {:?}", geolocation::device_position().await);
        let reg = ToolRegistry::new(Arc::new(cfg), ha, HashMap::new(), None);
        let loc = reg.call("get_location", &json!({})).await;
        println!("{}", serde_json::to_string_pretty(&loc).unwrap());
        assert_eq!(loc["ok"], true);
        let v = reg.call("get_weather", &json!({"days": 2, "hourly": true})).await;
        println!("{}", serde_json::to_string(&v).unwrap());
        assert_eq!(v["ok"], true);
    }
}
#[cfg(test)]
mod live_energy_tests {
    use super::*;

    /// `HA_URL=... HA_TOKEN=... cargo test -p jarvis-desktop live_energy -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_energy_tools() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let (Ok(url), Ok(token)) = (std::env::var("HA_URL"), std::env::var("HA_TOKEN")) else {
            return;
        };
        let ha = HaClient::new(&url, &token).unwrap();
        let cfg = Arc::new(Config::default());
        let setup = energy::EnergySetup::discover(&ha, "").await;
        println!("setup: {setup:?}");
        let reg = ToolRegistry::new(cfg, Some(ha), HashMap::new(), None).with_energy(setup);
        for args in [
            json!({"range": "billing_cycle", "period": "month"}),
            json!({"range": "today", "period": "hour"}),
            json!({"range": "last_billing_cycle", "period": "month"}),
            json!({"range": "last_7_days", "period": "day"}),
            json!({"range": "last_7_days", "period": "hour"}),
        ] {
            let mut v = reg.call("ha_statistics", &args).await;
            if let Some(o) = v["statistics"][0].as_object_mut() {
                o.remove("values");
            }
            if let Some(o) = v["billing_cycle_now"].as_object_mut() {
                o.remove("lines");
            }
            println!("{args} ->\n{v}");
        }
        println!("power: {}", serde_json::to_string_pretty(&reg.call("ha_power_now", &json!({})).await).unwrap());
    }
}
