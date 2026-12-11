//! "Power source" pairs: a smart bulb that only works while a smart switch feeds it.
//!
//! * turning the bulb on / changing colour while the switch is off → switch on first,
//!   wait for the bulb to come back online, then send the bulb command;
//! * turning the bulb off → cut power at the switch instead.

use std::collections::BTreeMap;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct PowerPlan {
    /// Switches to turn off instead of the bulbs they feed.
    pub switch_off: Vec<String>,
    /// (bulb, switch) pairs whose switch must be on before the command.
    pub ensure_on: Vec<(String, String)>,
    /// Targets that still get the original `domain.service` call.
    pub direct: Vec<String>,
}

/// `sources` maps bulb entity_id → switch entity_id.
pub fn plan(
    sources: &BTreeMap<String, String>,
    domain: &str,
    service: &str,
    entity_ids: &[String],
    off_at_switch: bool,
) -> PowerPlan {
    let mut p = PowerPlan::default();
    for id in entity_ids {
        match sources.get(id) {
            Some(sw) if service == "turn_off" && off_at_switch => {
                if !p.switch_off.contains(sw) {
                    p.switch_off.push(sw.clone());
                }
            }
            // Anything else on the bulb (turn_on, toggle, colour …) needs power.
            Some(_) if service == "turn_off" => p.direct.push(id.clone()),
            Some(sw) if domain != "switch" => {
                p.ensure_on.push((id.clone(), sw.clone()));
                p.direct.push(id.clone());
            }
            _ => p.direct.push(id.clone()),
        }
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources() -> BTreeMap<String, String> {
        [("light.lamp".to_string(), "switch.lamp_power".to_string())]
            .into_iter()
            .collect()
    }
    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn turning_bulb_off_cuts_power_at_switch() {
        let p = plan(&sources(), "light", "turn_off", &ids(&["light.lamp", "light.other"]), true);
        assert_eq!(p.switch_off, ids(&["switch.lamp_power"]));
        assert_eq!(p.direct, ids(&["light.other"]));
        assert!(p.ensure_on.is_empty());
    }

    #[test]
    fn colour_change_needs_power_first() {
        let p = plan(&sources(), "light", "turn_on", &ids(&["light.lamp"]), true);
        assert_eq!(p.ensure_on, vec![("light.lamp".into(), "switch.lamp_power".into())]);
        assert_eq!(p.direct, ids(&["light.lamp"]));
        assert!(p.switch_off.is_empty());
    }

    #[test]
    fn unrelated_entities_pass_through() {
        let p = plan(&sources(), "switch", "turn_on", &ids(&["switch.fan"]), true);
        assert_eq!(p, PowerPlan { direct: ids(&["switch.fan"]), ..Default::default() });
    }

    #[test]
    fn bulb_only_mode_turns_off_the_bulb_and_keeps_power() {
        let p = plan(&sources(), "light", "turn_off", &ids(&["light.lamp"]), false);
        assert_eq!(p, PowerPlan { direct: ids(&["light.lamp"]), ..Default::default() });
    }
}

/// "White" colour names → colour temperature in kelvin (white LEDs instead of RGB mix).
pub fn white_kelvin(name: &str) -> Option<u32> {
    match name.trim().to_lowercase().replace([' ', '_'], "").as_str() {
        "white" | "snow" | "neutralwhite" => Some(4000),
        "warmwhite" | "warm" => Some(2700),
        "coolwhite" | "daylight" => Some(6000),
        _ => None,
    }
}

/// RGB of common colour names (HA's `color_name` uses CSS names).
pub fn named_rgb(name: &str) -> Option<[u8; 3]> {
    Some(match name.trim().to_lowercase().as_str() {
        "red" => [255, 0, 0],
        "green" | "lime" => [0, 255, 0],
        "blue" => [0, 0, 255],
        "yellow" => [255, 255, 0],
        "orange" => [255, 165, 0],
        "purple" | "violet" => [128, 0, 128],
        "magenta" | "fuchsia" => [255, 0, 255],
        "pink" | "hotpink" => [255, 105, 180],
        "cyan" | "aqua" => [0, 255, 255],
        "lightblue" | "skyblue" => [135, 206, 235],
        "white" | "warmwhite" | "snow" => [255, 255, 255],
        _ => return None,
    })
}

fn hue_sat(c: [u8; 3]) -> (f32, f32) {
    let [r, g, b] = c.map(|v| v as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let sat = if max <= 0.0 { 0.0 } else { d / max };
    if d == 0.0 {
        return (0.0, sat);
    }
    let h = if max == r {
        60.0 * (((g - b) / d) % 6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    ((h + 360.0) % 360.0, sat)
}

/// Does the bulb's reported colour look like the requested one?
/// Compares hue (bulbs quantise and normalise brightness, so exact RGB rarely matches).
/// Whites/greys are not checked (returns true).
pub fn colour_matches(actual: [u8; 3], expected: [u8; 3]) -> bool {
    let (eh, es) = hue_sat(expected);
    if es < 0.2 {
        return true;
    }
    let (ah, asat) = hue_sat(actual);
    if asat < 0.25 {
        return false;
    }
    let diff = (ah - eh).abs();
    diff.min(360.0 - diff) <= 35.0
}

#[cfg(test)]
mod colour_tests {
    use super::*;

    #[test]
    fn red_is_not_blue() {
        assert!(!colour_matches([255, 0, 0], named_rgb("blue").unwrap()));
        assert!(colour_matches([0, 0, 255], named_rgb("blue").unwrap()));
        assert!(colour_matches([10, 20, 250], named_rgb("Blue").unwrap()));
        // CSS green is (0,128,0) but a bulb reports full-brightness green.
        assert!(colour_matches([0, 255, 0], [0, 128, 0]));
        assert!(colour_matches([255, 8, 0], named_rgb("red").unwrap()));
        assert!(colour_matches([255, 2, 10], named_rgb("red").unwrap()));
        assert!(colour_matches([1, 2, 3], named_rgb("white").unwrap()));
        assert!(named_rgb("chartreuse-ish").is_none());
    }

    #[test]
    fn white_names_map_to_kelvin() {
        assert_eq!(white_kelvin("white"), Some(4000));
        assert_eq!(white_kelvin("Warm White"), Some(2700));
        assert_eq!(white_kelvin("daylight"), Some(6000));
        assert_eq!(white_kelvin("blue"), None);
    }
}
