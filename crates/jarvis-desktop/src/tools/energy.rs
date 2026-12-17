//! Whole-house energy: which meters to add up and how to price them.
//!
//! The setup is discovered from Home Assistant so the assistant and the user's
//! dashboard always agree: first from a Lovelace card that has an `energy` block
//! (the 3D house card), else from the MEA tariff sensors plus the biggest energy meter.

use super::home_assistant::HaClient;
use jarvis_core::tariff::{Tariff, Tier, parse_mea_tier};
use serde_json::{Value, json};
use std::collections::HashMap;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EnergySetup {
    /// Live power sensors (W/kW) on separate circuits; their sum is the house total.
    pub power: Vec<String>,
    /// Today's energy meters (kWh), summed.
    pub today: Vec<String>,
    /// Calendar-month energy meters (kWh, long-term statistics), summed.
    pub month: Vec<String>,
    /// Billing-cycle energy meters (kWh), summed; what the bill is computed from.
    pub billing: Vec<String>,
    /// Tier rate sensors with their upper bound.
    pub tiers: Vec<(String, Option<f64>)>,
    pub ft: Option<String>,
    pub service: Option<String>,
    pub vat: f64,
    /// Named power sensors for the "what is using power" breakdown.
    pub devices: Vec<(String, String)>,
    /// Where the setup came from (for logs / answers).
    pub source: String,
}

fn ids(v: &Value) -> Vec<String> {
    let one = |x: &Value| x.as_str().map(str::to_string).or_else(|| x["entity"].as_str().map(str::to_string));
    match v {
        Value::Array(a) => a.iter().filter_map(one).collect(),
        other => one(other).into_iter().collect(),
    }
}

/// Find the first card config with `energy.power` / `energy.month` in a Lovelace tree.
fn find_energy(v: &Value) -> Option<&Value> {
    match v {
        Value::Object(o) => {
            if let Some(e) = o.get("energy").filter(|e| e.is_object() && (e.get("power").is_some() || e.get("month").is_some())) {
                return Some(e);
            }
            o.values().find_map(find_energy)
        }
        Value::Array(a) => a.iter().find_map(find_energy),
        _ => None,
    }
}

impl EnergySetup {
    /// Build from Lovelace dashboard configs (pure, for tests).
    pub fn from_dashboards(dashboards: &[Value]) -> Option<Self> {
        let e = dashboards.iter().find_map(find_energy)?;
        let cost = &e["cost"];
        let tiers = cost["tiers"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|t| {
                        let rate = t.as_str().or(t["rate"].as_str())?.to_string();
                        Some((rate, t["upto"].as_f64()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let month = ids(&e["month"]);
        let billing = match ids(&cost["kwh"]) {
            b if b.is_empty() => month.clone(),
            b => b,
        };
        Some(Self {
            power: ids(&e["power"]),
            today: ids(&e["today"]),
            month,
            billing,
            tiers,
            ft: cost["ft"].as_str().map(str::to_string),
            service: cost["service"].as_str().map(str::to_string),
            vat: cost["vat"].as_f64().unwrap_or(7.0),
            devices: e["devices"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|d| {
                            let id = d.as_str().or(d["entity"].as_str())?.to_string();
                            Some((id.clone(), d["name"].as_str().unwrap_or(&id).to_string()))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            source: "การ์ดพลังงานบนแดชบอร์ด Home Assistant".into(),
        })
    }

    /// Fallback: MEA tariff sensors + the largest `total_increasing` energy meter.
    pub fn from_states(states: &[Value], main_meter: &str) -> Option<Self> {
        let mut tiers: Vec<(u32, String, Option<f64>)> = Vec::new();
        let (mut ft, mut service) = (None, None);
        for s in states {
            let id = s["entity_id"].as_str().unwrap_or("");
            if !id.starts_with("sensor.mea_thailand_grid_tariff") {
                continue;
            }
            if let Some((i, upto)) = parse_mea_tier(id) {
                tiers.push((i, id.to_string(), upto));
            } else if id.ends_with("_ft_rate") {
                ft = Some(id.to_string());
            } else if id.ends_with("_service_charge") {
                service = Some(id.to_string());
            }
        }
        tiers.sort_by_key(|t| t.0);
        let meter = if !main_meter.trim().is_empty() {
            Some(main_meter.trim().to_string())
        } else {
            states
                .iter()
                .filter(|s| s["attributes"]["device_class"] == "energy" && s["attributes"]["state_class"] == "total_increasing")
                .filter_map(|s| Some((s["entity_id"].as_str()?.to_string(), s["state"].as_str()?.parse::<f64>().ok()?)))
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map(|m| m.0)
        };
        if meter.is_none() && tiers.is_empty() {
            return None;
        }
        let month: Vec<String> = meter.into_iter().collect();
        Some(Self {
            power: Vec::new(),
            today: Vec::new(),
            billing: month.clone(),
            month,
            tiers: tiers.into_iter().map(|t| (t.1, t.2)).collect(),
            ft,
            service,
            vat: 7.0,
            devices: Vec::new(),
            source: "เซนเซอร์ใน Home Assistant".into(),
        })
    }

    pub async fn discover(ha: &HaClient, main_meter: &str) -> Option<Self> {
        match ha.dashboards().await {
            Ok(d) => {
                if let Some(s) = Self::from_dashboards(&d) {
                    return Some(s);
                }
            }
            Err(e) => tracing::debug!("cannot read HA dashboards: {e:#}"),
        }
        let states = ha.states().await.ok()?;
        Self::from_states(&states, main_meter)
    }

    /// The tariff with current rates read from `states` (entity_id -> state object).
    /// Falls back to a flat rate when the rate sensors are missing/unavailable.
    pub fn tariff(&self, states: &HashMap<&str, &Value>, flat_rate: f64) -> (Tariff, bool) {
        let num = |id: &str| states.get(id).and_then(|s| s["state"].as_str()).and_then(|v| v.parse::<f64>().ok());
        let tiers: Option<Vec<Tier>> = self
            .tiers
            .iter()
            .map(|(id, upto)| Some(Tier { rate: num(id)?, upto: *upto }))
            .collect();
        match tiers.filter(|t| !t.is_empty()) {
            Some(tiers) => (
                Tariff {
                    tiers,
                    ft: self.ft.as_deref().and_then(num).unwrap_or(0.0),
                    service: self.service.as_deref().and_then(num).unwrap_or(0.0),
                    vat: self.vat,
                },
                true,
            ),
            None => (Tariff::flat(flat_rate), false),
        }
    }
}

/// Lights and air conditioners of the house, for the overview panel.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HomeLayout {
    /// (entity_id, name override)
    pub lights: Vec<(String, Option<String>)>,
    pub climates: Vec<String>,
}

impl HomeLayout {
    /// From a dashboard card that lists rooms (`rooms: { key: { entity, devices } }`).
    pub fn from_dashboards(dashboards: &[Value]) -> Option<Self> {
        fn find(v: &Value) -> Option<&serde_json::Map<String, Value>> {
            match v {
                Value::Object(o) => match o.get("rooms").and_then(|r| r.as_object()) {
                    Some(r) if o.get("energy").is_some() || o.get("light_groups").is_some() => Some(r),
                    _ => o.values().find_map(find),
                },
                Value::Array(a) => a.iter().find_map(find),
                _ => None,
            }
        }
        let rooms = dashboards.iter().find_map(find)?;
        let mut out = Self::default();
        let mut push_light = |v: &Value| {
            let id = v.as_str().or(v["entity"].as_str());
            if let Some(id) = id {
                if !out.lights.iter().any(|l| l.0 == id) {
                    out.lights.push((id.to_string(), v["name"].as_str().map(str::to_string)));
                }
            }
        };
        let mut climates = Vec::new();
        for room in rooms.values() {
            match &room["entity"] {
                Value::Array(a) => a.iter().for_each(&mut push_light),
                Value::Null => {}
                one => push_light(one),
            }
            for d in room["devices"].as_array().into_iter().flatten() {
                if let Some(id) = d.as_str().or(d["entity"].as_str()) {
                    if id.starts_with("climate.") && !climates.iter().any(|c| c == id) {
                        climates.push(id.to_string());
                    }
                }
            }
        }
        out.climates = climates;
        (!out.lights.is_empty() || !out.climates.is_empty()).then_some(out)
    }

    /// Fallback: every `light.*` entity and every climate entity.
    pub fn from_states(states: &[Value], hidden: &dyn Fn(&str) -> bool) -> Self {
        let mut out = Self::default();
        for s in states {
            let id = s["entity_id"].as_str().unwrap_or("");
            if hidden(id) {
                continue;
            }
            if id.starts_with("light.") {
                out.lights.push((id.to_string(), None));
            } else if id.starts_with("climate.") {
                out.climates.push(id.to_string());
            }
        }
        out
    }
}

/// Is this climate entity an air conditioner (not a fridge compartment etc.)?
pub fn is_air_conditioner(s: &Value) -> bool {
    s["attributes"]["hvac_modes"].as_array().is_some_and(|m| m.iter().any(|v| v == "cool"))
}

/// Day of month the billing cycle starts: from the billing meter's last reset, else `fallback`.
pub fn billing_day(setup: Option<&EnergySetup>, states: &HashMap<&str, &Value>, fallback: u32) -> u32 {
    use chrono::Datelike;
    setup
        .and_then(|s| s.billing.first())
        .and_then(|id| states.get(id.as_str()))
        .and_then(|s| s["attributes"]["last_reset"].as_str())
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map(|t| t.with_timezone(&chrono::Local).day())
        .unwrap_or(fallback)
}

/// Minutes an appliance's own power figure needs to catch up after it switches on
/// (measured on LG ThinQ air conditioners: the house meter jumps at once, the
/// appliance's figure follows 5-15 minutes later).
pub const SETTLE_MINUTES: i64 = 15;

/// True when `sensor_id` belongs to a climate device that started running less than
/// [`SETTLE_MINUTES`] ago, so its reading is still catching up.
pub fn still_settling(sensor_id: &str, states: &HashMap<&str, &Value>, now: chrono::DateTime<chrono::Utc>) -> bool {
    let Some(obj) = sensor_id.split_once('.').map(|p| p.1) else { return false };
    states.iter().any(|(id, s)| {
        let Some(c) = id.strip_prefix("climate.") else { return false };
        // climate.xyz or climate.xyz_2 next to sensor.xyz_energy_current
        let base = c.trim_end_matches(|ch: char| ch.is_ascii_digit()).trim_end_matches('_');
        if base.len() < 4 || !obj.starts_with(base) {
            return false;
        }
        let running = !matches!(s["state"].as_str().unwrap_or("off"), "off" | "unavailable" | "unknown");
        let since = s["last_changed"]
            .as_str()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .map(|t| (now - t.with_timezone(&chrono::Utc)).num_minutes());
        running && since.is_some_and(|m| (0..SETTLE_MINUTES).contains(&m))
    })
}

/// Sum of the readable values; `None` when none of the sensors has a value.
pub fn sum_of(ids: &[String], states: &HashMap<&str, &Value>, read: fn(&Value) -> Option<f64>) -> Option<f64> {
    let v: Vec<f64> = ids.iter().filter_map(|id| states.get(id.as_str()).and_then(|s| read(s))).collect();
    (!v.is_empty()).then(|| v.iter().sum())
}

/// kWh from a state object, converting Wh / MWh.
pub fn kwh_of(s: &Value) -> Option<f64> {
    let v = s["state"].as_str()?.parse::<f64>().ok()?;
    Some(match s["attributes"]["unit_of_measurement"].as_str().unwrap_or("") {
        "Wh" => v / 1000.0,
        "MWh" => v * 1000.0,
        _ => v,
    })
}

/// Watts from a state object, converting kW.
pub fn watts_of(s: &Value) -> Option<f64> {
    let v = s["state"].as_str()?.parse::<f64>().ok()?;
    Some(if s["attributes"]["unit_of_measurement"] == "kW" { v * 1000.0 } else { v })
}

/// Seconds since the sensor last reported.
pub fn age_secs(s: &Value, now: chrono::DateTime<chrono::Utc>) -> Option<i64> {
    let t = [&s["last_reported"], &s["last_updated"]]
        .iter()
        .filter_map(|v| v.as_str())
        .filter_map(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
        .max()?;
    Some((now - t.with_timezone(&chrono::Utc)).num_seconds().max(0))
}

/// The bill as JSON for the model: total, lines, and the units it was computed from.
pub fn bill_json(tariff: &Tariff, tiered: bool, kwh: f64) -> Value {
    let bill = tariff.bill(kwh);
    let r2 = |x: f64| (x * 100.0).round() / 100.0;
    json!({
        "kwh": r2(kwh),
        "estimated_baht": bill.total.round(),
        "method": if tiered { "อัตราก้าวหน้า (ขั้นบันได) + Ft + ค่าบริการ + VAT ตามเซนเซอร์อัตราค่าไฟใน Home Assistant" } else { "อัตราคงที่ต่อหน่วยที่ตั้งไว้ในแอป" },
        "lines": bill.lines.iter().map(|(l, v)| json!({"item": l, "baht": r2(*v)})).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card() -> Value {
        json!({"views": [{"cards": [{"type": "custom:house-3d-card", "energy": {
            "power": [{"entity": "sensor.main_power", "name": "มิเตอร์หลัก"}, "sensor.ac_power"],
            "month": ["sensor.main_month", "sensor.ac_month"],
            "cost": {
                "kwh": ["sensor.main_bill", "sensor.ac_bill"],
                "tiers": [{"rate": "sensor.t1", "upto": 200}, {"rate": "sensor.t2", "upto": 400}, {"rate": "sensor.t3"}],
                "ft": "sensor.ft", "service": "sensor.svc", "vat": 7
            },
            "devices": [{"entity": "sensor.ac_power", "name": "แอร์"}, {"name": "อื่นๆ", "rest": true}]
        }}]}]})
    }

    #[test]
    fn reads_setup_from_a_dashboard_card() {
        let s = EnergySetup::from_dashboards(&[json!({"views": []}), card()]).unwrap();
        assert_eq!(s.power, vec!["sensor.main_power", "sensor.ac_power"]);
        assert_eq!(s.billing, vec!["sensor.main_bill", "sensor.ac_bill"]);
        assert_eq!(s.tiers[1], ("sensor.t2".to_string(), Some(400.0)));
        assert_eq!(s.tiers[2].1, None);
        assert_eq!(s.devices, vec![("sensor.ac_power".to_string(), "แอร์".to_string())]);
        assert!(EnergySetup::from_dashboards(&[json!({"views": []})]).is_none());
    }

    #[test]
    fn appliance_that_just_started_is_still_settling() {
        let now = chrono::Utc::now();
        let ago = |m: i64| (now - chrono::Duration::minutes(m)).to_rfc3339();
        let on = json!({"entity_id": "climate.ac_small_2", "state": "cool", "last_changed": ago(4)});
        let old = json!({"entity_id": "climate.ac_big", "state": "cool", "last_changed": ago(90)});
        let off = json!({"entity_id": "climate.ac_off", "state": "off", "last_changed": ago(2)});
        let map: HashMap<&str, &Value> = [&on, &old, &off].into_iter().map(|s| (s["entity_id"].as_str().unwrap(), s)).collect();
        assert!(still_settling("sensor.ac_small_energy_current", &map, now));
        assert!(!still_settling("sensor.ac_big_energy_current", &map, now));
        assert!(!still_settling("sensor.ac_off_energy_current", &map, now));
        assert!(!still_settling("sensor.pump_power", &map, now));
    }

    #[test]
    fn layout_lists_lights_and_air_conditioners() {
        let dash = json!({"views": [{"cards": [{"type": "custom:house-3d-card", "energy": {"power": "sensor.p"}, "rooms": {
            "living": {"entity": ["switch.a", "switch.b"], "devices": ["climate.living", {"entity": "sensor.x"}]},
            "porch": {"entity": {"entity": "switch.c", "name": "ไฟหน้าบ้าน"}},
            "bath": {"entity": "switch.a"},
            "store": {}
        }}]}]});
        let l = HomeLayout::from_dashboards(&[dash]).unwrap();
        assert_eq!(l.lights.len(), 3);
        assert_eq!(l.lights[2], ("switch.c".to_string(), Some("ไฟหน้าบ้าน".to_string())));
        assert_eq!(l.climates, vec!["climate.living"]);
        assert!(is_air_conditioner(&json!({"attributes": {"hvac_modes": ["off", "cool"]}})));
        assert!(!is_air_conditioner(&json!({"attributes": {"hvac_modes": ["off", "auto"]}})));
    }

    #[test]
    fn tariff_from_rate_sensors_and_fallback() {
        let s = EnergySetup::from_dashboards(&[card()]).unwrap();
        let st = [
            json!({"entity_id": "sensor.t1", "state": "3.0"}),
            json!({"entity_id": "sensor.t2", "state": "4.1584"}),
            json!({"entity_id": "sensor.t3", "state": "4.3583"}),
            json!({"entity_id": "sensor.ft", "state": "0.1623"}),
            json!({"entity_id": "sensor.svc", "state": "24.62"}),
        ];
        let map: HashMap<&str, &Value> = st.iter().map(|s| (s["entity_id"].as_str().unwrap(), s)).collect();
        let (t, tiered) = s.tariff(&map, 4.5);
        assert!(tiered);
        assert!((t.bill(520.93).total - 2212.6).abs() < 1.5);
        // A rate sensor is unavailable -> flat fallback, flagged.
        let (t, tiered) = s.tariff(&HashMap::new(), 4.5);
        assert!(!tiered);
        assert_eq!(t.bill(10.0).total, 45.0);
    }

    #[test]
    fn falls_back_to_mea_sensors_in_states() {
        let states = vec![
            json!({"entity_id": "sensor.mea_thailand_grid_tariff_x_tier2_201_400", "state": "4.1"}),
            json!({"entity_id": "sensor.mea_thailand_grid_tariff_x_tier1_1_200", "state": "3.0"}),
            json!({"entity_id": "sensor.mea_thailand_grid_tariff_x_ft_rate", "state": "0.16"}),
            json!({"entity_id": "sensor.meter_energy", "state": "669.5", "attributes": {"device_class": "energy", "state_class": "total_increasing"}}),
        ];
        let s = EnergySetup::from_states(&states, "").unwrap();
        assert_eq!(s.tiers[0].0, "sensor.mea_thailand_grid_tariff_x_tier1_1_200");
        assert_eq!(s.month, vec!["sensor.meter_energy"]);
        assert!(s.ft.is_some());
    }
}
