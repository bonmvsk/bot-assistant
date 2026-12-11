//! Remembers what a command actually changed, so "put it back" can restore exactly
//! those devices (not e.g. a scene that turns *everything* on).

use std::collections::BTreeMap;

/// Domains whose state is plain "on"/"off" and can be restored with turn_on/turn_off.
pub const RESTORABLE: &[&str] = &["light", "switch", "fan", "input_boolean", "humidifier"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub entity_id: String,
    pub from: String,
    pub to: String,
}

fn domain(id: &str) -> &str {
    id.split('.').next().unwrap_or("")
}

/// Entities (restorable domains only) whose on/off state differs between snapshots.
pub fn diff(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>) -> Vec<Change> {
    before
        .iter()
        .filter(|(id, _)| RESTORABLE.contains(&domain(id)))
        .filter_map(|(id, from)| {
            let to = after.get(id)?;
            let both_known = matches!(from.as_str(), "on" | "off") && matches!(to.as_str(), "on" | "off");
            (both_known && from != to).then(|| Change {
                entity_id: id.clone(),
                from: from.clone(),
                to: to.clone(),
            })
        })
        .collect()
}

/// Service calls that undo `changes`: (domain, service, entity_ids), grouped.
/// If an entity changed several times, its earliest `from` wins.
pub fn restore_calls(changes: &[Change]) -> Vec<(String, String, Vec<String>)> {
    let mut first: BTreeMap<&str, &str> = BTreeMap::new();
    for c in changes {
        first.entry(c.entity_id.as_str()).or_insert(c.from.as_str());
    }
    let mut groups: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for (id, from) in first {
        let service = if from == "on" { "turn_on" } else { "turn_off" };
        groups
            .entry((domain(id).to_string(), service.to_string()))
            .or_default()
            .push(id.to_string());
    }
    groups.into_iter().map(|((d, s), ids)| (d, s, ids)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(v: &[(&str, &str)]) -> BTreeMap<String, String> {
        v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn diff_only_real_on_off_changes() {
        let before = snap(&[
            ("light.a", "on"),
            ("light.b", "off"),
            ("switch.c", "on"),
            ("sensor.t", "20"),
            ("light.d", "unavailable"),
        ]);
        let after = snap(&[
            ("light.a", "off"),
            ("light.b", "off"),
            ("switch.c", "off"),
            ("sensor.t", "21"),
            ("light.d", "off"),
        ]);
        let d = diff(&before, &after);
        assert_eq!(d.len(), 2);
        assert_eq!(d[0], Change { entity_id: "light.a".into(), from: "on".into(), to: "off".into() });
        assert_eq!(d[1].entity_id, "switch.c");
    }

    #[test]
    fn restores_only_what_was_on_before() {
        // "turn off floor 1" changed a and c (b was already off) -> undo turns on a and c only.
        let changes = vec![
            Change { entity_id: "light.a".into(), from: "on".into(), to: "off".into() },
            Change { entity_id: "switch.c".into(), from: "on".into(), to: "off".into() },
            Change { entity_id: "switch.e".into(), from: "off".into(), to: "on".into() },
            // a changed again later: the earliest state wins
            Change { entity_id: "light.a".into(), from: "off".into(), to: "on".into() },
        ];
        let calls = restore_calls(&changes);
        assert_eq!(
            calls,
            vec![
                ("light".into(), "turn_on".into(), vec!["light.a".into()]),
                ("switch".into(), "turn_off".into(), vec!["switch.e".into()]),
                ("switch".into(), "turn_on".into(), vec!["switch.c".into()]),
            ]
        );
    }
}
