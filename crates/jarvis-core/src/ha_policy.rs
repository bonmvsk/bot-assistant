//! Decides whether a Home Assistant service call may run.

use crate::config::HomeAssistant;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// The user must confirm by voice first; re-call with `confirmed: true`.
    NeedsConfirmation,
    Deny(String),
}

/// Check a service call against the user's settings.
///
/// * every target entity must belong to `domain` (or to `homeassistant`/`scene`/`script`
///   style generic services, which we do not allow here)
/// * hidden entities are never controllable
/// * the domain must be in `allowed_domains` or `confirm_domains`
pub fn check(
    cfg: &HomeAssistant,
    domain: &str,
    service: &str,
    entity_ids: &[String],
    confirmed: bool,
) -> Decision {
    if domain.is_empty() || service.is_empty() {
        return Decision::Deny("domain และ service ต้องไม่ว่าง".into());
    }
    if !is_identifier(domain) || !is_identifier(service) {
        return Decision::Deny(format!("ชื่อ domain/service ไม่ถูกต้อง: {domain}.{service}"));
    }
    if entity_ids.is_empty() {
        return Decision::Deny("ต้องระบุ entity_id อย่างน้อย 1 ตัว".into());
    }
    for id in entity_ids {
        let Some((ent_domain, _)) = id.split_once('.') else {
            return Decision::Deny(format!("entity_id ไม่ถูกต้อง: {id}"));
        };
        if ent_domain != domain {
            return Decision::Deny(format!(
                "{id} ไม่ได้อยู่ใน domain {domain}; ให้เรียกแยกตาม domain"
            ));
        }
        if cfg.is_hidden(id) {
            return Decision::Deny(format!("{id} ถูกซ่อนไว้ในการตั้งค่า"));
        }
    }
    let in_list = |list: &[String]| list.iter().any(|d| d == domain);
    if in_list(&cfg.confirm_domains) {
        return if confirmed {
            Decision::Allow
        } else {
            Decision::NeedsConfirmation
        };
    }
    if in_list(&cfg.allowed_domains) {
        return Decision::Allow;
    }
    Decision::Deny(format!("domain '{domain}' ไม่ได้รับอนุญาตในการตั้งค่า"))
}

fn is_identifier(s: &str) -> bool {
    s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Makes sure a risky action (unlock a door, disarm an alarm) only runs after the
/// *user* answered, not just because the model passed `confirmed: true`.
///
/// The model must first call without confirmation (we record the request with the
/// current user-turn counter), the user must say something afterwards (counter
/// goes up), and only then a confirmed call for the same action is allowed.
#[derive(Debug, Default)]
pub struct ConfirmGate {
    pending: Option<(String, u64)>,
}

impl ConfirmGate {
    pub fn action_key(domain: &str, service: &str, entity_ids: &[String]) -> String {
        let mut ids = entity_ids.to_vec();
        ids.sort();
        format!("{domain}.{service}:{}", ids.join(","))
    }

    /// Returns true if the action may run now. Otherwise records it as pending.
    pub fn check(&mut self, key: &str, confirmed: bool, user_turn: u64) -> bool {
        if confirmed {
            if let Some((k, turn)) = &self.pending {
                if k == key && user_turn > *turn {
                    self.pending = None;
                    return true;
                }
            }
        }
        self.pending = Some((key.to_string(), user_turn));
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn allows_lights() {
        let cfg = HomeAssistant::default();
        assert_eq!(
            check(&cfg, "light", "turn_on", &ids(&["light.bedroom", "light.kitchen"]), false),
            Decision::Allow
        );
    }

    #[test]
    fn locks_need_confirmation() {
        let cfg = HomeAssistant::default();
        let t = ids(&["lock.front_door"]);
        assert_eq!(check(&cfg, "lock", "unlock", &t, false), Decision::NeedsConfirmation);
        assert_eq!(check(&cfg, "lock", "unlock", &t, true), Decision::Allow);
    }

    #[test]
    fn denies_unknown_domain_mismatch_hidden_and_injection() {
        let mut cfg = HomeAssistant::default();
        cfg.hidden_entities.push("light.secret".into());
        assert!(matches!(
            check(&cfg, "shell_command", "run", &ids(&["shell_command.x"]), true),
            Decision::Deny(_)
        ));
        assert!(matches!(
            check(&cfg, "light", "turn_on", &ids(&["lock.front_door"]), true),
            Decision::Deny(_)
        ));
        assert!(matches!(
            check(&cfg, "light", "turn_on", &ids(&["light.secret"]), false),
            Decision::Deny(_)
        ));
        assert!(matches!(
            check(&cfg, "light", "../api", &ids(&["light.a"]), false),
            Decision::Deny(_)
        ));
        assert!(matches!(check(&cfg, "light", "turn_on", &[], false), Decision::Deny(_)));
    }

    #[test]
    fn confirm_gate_needs_a_user_turn_in_between() {
        let mut g = ConfirmGate::default();
        let k = ConfirmGate::action_key("lock", "unlock", &ids(&["lock.front"]));
        // Model tries to skip the question.
        assert!(!g.check(&k, true, 5));
        // Same turn, confirmed again: still no (user has not spoken).
        assert!(!g.check(&k, true, 5));
        // User answered (turn 6) -> allowed once.
        assert!(g.check(&k, true, 6));
        // Not reusable.
        assert!(!g.check(&k, true, 7));
    }

    #[test]
    fn confirm_gate_is_per_action() {
        let mut g = ConfirmGate::default();
        let front = ConfirmGate::action_key("lock", "unlock", &ids(&["lock.front"]));
        let back = ConfirmGate::action_key("lock", "unlock", &ids(&["lock.back"]));
        assert!(!g.check(&front, false, 1));
        assert!(!g.check(&back, true, 2));
    }
}
