//! A compact snapshot of the user's home, given to the model so it can map
//! phrases like "ไฟห้องนอน" to real entity ids.

use crate::config::HomeAssistant;
use std::fmt::Write as _;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EntityBrief {
    pub entity_id: String,
    pub name: String,
    pub state: String,
    /// Short extra info, e.g. "brightness 40%" or "target 26°C".
    pub detail: String,
    /// Other names set in Home Assistant (entity registry aliases).
    pub aliases: Vec<String>,
}

impl EntityBrief {
    pub fn domain(&self) -> &str {
        self.entity_id.split('.').next().unwrap_or("")
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AreaBrief {
    pub name: String,
    pub entities: Vec<EntityBrief>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct HomeSnapshot {
    pub areas: Vec<AreaBrief>,
    /// Controllable entities that are not assigned to an area.
    pub unassigned: Vec<EntityBrief>,
}

impl HomeSnapshot {
    pub fn entity_count(&self) -> usize {
        self.areas.iter().map(|a| a.entities.len()).sum::<usize>() + self.unassigned.len()
    }

    /// Keep only domains the user lets Jarvis see/control and drop hidden entities.
    pub fn filtered(mut self, cfg: &HomeAssistant) -> Self {
        let keep = |e: &EntityBrief| {
            let d = e.domain();
            !cfg.is_hidden(&e.entity_id)
                && (cfg.allowed_domains.iter().any(|x| x == d)
                    || cfg.confirm_domains.iter().any(|x| x == d)
                    || READ_ONLY_DOMAINS.contains(&d))
        };
        for a in &mut self.areas {
            a.entities.retain(keep);
        }
        self.areas.retain(|a| !a.entities.is_empty());
        self.unassigned.retain(keep);
        self
    }

    /// Render a compact device directory for the system prompt.
    ///
    /// Kept small on purpose: the free tier allows ~65K input tokens per minute and
    /// the whole prompt is sent at every connect. So no live states (the model reads
    /// them with `ha_get_states`), no read-only sensors (only a count per area), and
    /// entities are joined on one line per room as `entity_id=name`.
    pub fn to_prompt_text(&self, cfg: &HomeAssistant) -> String {
        let mut out = String::new();
        let room = |out: &mut String, title: &str, entities: &[EntityBrief]| {
            let mut items = Vec::new();
            let mut sensors = 0usize;
            for e in entities {
                if READ_ONLY_DOMAINS.contains(&e.domain()) {
                    sensors += 1;
                    continue;
                }
                let local = e.entity_id.split_once('.').map(|(_, l)| l).unwrap_or("");
                // The name adds nothing when it is just the id spelled out.
                let redundant = e.name == e.entity_id
                    || e.name.to_lowercase().replace([' ', '-'], "_") == local;
                let mut item = if redundant {
                    e.entity_id.clone()
                } else {
                    format!("{}={}", e.entity_id, e.name)
                };
                let extra: Vec<&str> = e
                    .aliases
                    .iter()
                    .map(|a| a.trim())
                    .filter(|a| !a.is_empty() && !e.name.contains(*a))
                    .collect();
                if !extra.is_empty() {
                    let _ = write!(item, " (หรือ {})", extra.join("/"));
                }
                items.push(item);
            }
            if items.is_empty() && sensors == 0 {
                return;
            }
            let _ = write!(out, "[{title}] {}", items.join("; "));
            if sensors > 0 {
                let _ = write!(out, " (+sensor {sensors} ตัว)");
            }
            out.push('\n');
        };
        for a in &self.areas {
            room(&mut out, &a.name, &a.entities);
        }
        if !self.unassigned.is_empty() {
            room(&mut out, "ไม่ระบุห้อง", &self.unassigned);
        }
        if !cfg.power_sources.is_empty() {
            out.push_str(
                "## หลอดที่ใช้ไฟจากสวิตช์ (หลอด <- สวิตช์ไฟเลี้ยง)\n\
สั่งที่หลอดได้เลย (เปิด/สี/ความสว่าง/ปิด) ระบบจัดการสวิตช์ไฟเลี้ยงให้เอง \
ถ้าหลอดเพิ่งได้ไฟ อาจใช้เวลาหลายวินาที ให้บอกผู้ใช้ว่ากำลังรอหลอดบูต\n",
            );
            for (bulb, sw) in &cfg.power_sources {
                let _ = writeln!(out, "- {bulb} <- {sw}");
            }
        }
        if !cfg.aliases.is_empty() {
            out.push_str("## ชื่อเรียกที่ผู้ใช้ตั้งเอง (alias -> entity_id)\n");
            for (alias, id) in &cfg.aliases {
                let _ = writeln!(out, "- \"{alias}\" -> {id}");
            }
        }
        out
    }
}

/// Sensors etc. that are useful to read ("ในบ้านกี่องศา") but cannot be controlled.
pub const READ_ONLY_DOMAINS: &[&str] = &["sensor", "binary_sensor", "weather", "person"];

#[cfg(test)]
mod tests {
    use super::*;

    fn e(id: &str, name: &str, state: &str) -> EntityBrief {
        EntityBrief {
            entity_id: id.into(),
            name: name.into(),
            state: state.into(),
            detail: String::new(),
            aliases: vec![],
        }
    }

    #[test]
    fn filters_hidden_and_disallowed_and_renders() {
        let mut cfg = HomeAssistant::default();
        cfg.hidden_entities.push("light.hidden".into());
        cfg.aliases.insert("ไฟโต๊ะ".into(), "light.desk".into());
        let snap = HomeSnapshot {
            areas: vec![
                AreaBrief {
                    name: "ห้องนอน".into(),
                    entities: vec![
                        e("light.bedroom", "Bedroom Light", "on"),
                        e("light.hidden", "Hidden", "off"),
                        e("automation.x", "Auto", "on"),
                    ],
                },
                AreaBrief {
                    name: "ว่าง".into(),
                    entities: vec![e("update.x", "u", "off")],
                },
            ],
            unassigned: vec![e("sensor.temp", "Temp", "29")],
        }
        .filtered(&cfg);
        assert_eq!(snap.entity_count(), 2);
        assert_eq!(snap.areas.len(), 1);
        let text = snap.to_prompt_text(&cfg);
        assert!(text.contains("[ห้องนอน] light.bedroom=Bedroom Light\n"));
        // Sensors are only counted, states are never included.
        assert!(text.contains("(+sensor 1 ตัว)"));
        assert!(!text.contains("sensor.temp"));
        assert!(!text.contains("| on"));
        assert!(!text.contains("light.hidden"));
        assert!(text.contains("\"ไฟโต๊ะ\" -> light.desk"));
    }

    #[test]
    fn renders_ha_aliases_but_not_duplicates_of_name() {
        let cfg = HomeAssistant::default();
        let mut light = e("switch.z2_gang_7_switch_1", "ไฟด้านใน", "on");
        light.aliases = vec!["ไฟด้านใน".into(), "ไฟโรงรถด้านใน".into()];
        let snap = HomeSnapshot {
            areas: vec![AreaBrief { name: "โรงรถ".into(), entities: vec![light] }],
            unassigned: vec![],
        };
        let text = snap.to_prompt_text(&cfg);
        assert!(text.contains("switch.z2_gang_7_switch_1=ไฟด้านใน (หรือ ไฟโรงรถด้านใน)"), "{text}");
    }
}
