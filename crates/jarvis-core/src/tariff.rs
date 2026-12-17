//! Thai residential electricity bill: progressive (tiered) energy charge + Ft per unit
//! + monthly service charge, then VAT. Same formula as the MEA tariff sensors / the
//! user's 3D house card, so the assistant and the dashboard always agree.

/// One step of the progressive tariff. `upto` = last unit of this step (None = no limit).
#[derive(Debug, Clone, PartialEq)]
pub struct Tier {
    pub rate: f64,
    pub upto: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tariff {
    pub tiers: Vec<Tier>,
    /// Fuel adjustment, baht per unit.
    pub ft: f64,
    /// Monthly service charge, baht.
    pub service: f64,
    /// VAT in percent.
    pub vat: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Bill {
    /// (label, baht) lines as printed on a bill.
    pub lines: Vec<(String, f64)>,
    pub total: f64,
}

impl Tariff {
    /// Flat price per unit (used when no tariff sensors exist). No service charge / VAT.
    pub fn flat(rate: f64) -> Self {
        Self {
            tiers: vec![Tier { rate, upto: None }],
            ft: 0.0,
            service: 0.0,
            vat: 0.0,
        }
    }

    pub fn bill(&self, kwh: f64) -> Bill {
        let kwh = kwh.max(0.0);
        let mut lines = Vec::new();
        let mut from = 0.0;
        for (i, t) in self.tiers.iter().enumerate() {
            let to = if i + 1 == self.tiers.len() { f64::INFINITY } else { t.upto.unwrap_or(f64::INFINITY) };
            let units = (kwh.min(to) - from).max(0.0);
            if units > 0.0 {
                let range = if to.is_infinite() {
                    format!("หน่วยที่ {} ขึ้นไป", from as i64 + 1)
                } else {
                    format!("หน่วยที่ {}–{}", from as i64 + 1, to as i64)
                };
                lines.push((format!("{range}: {units:.2} × {:.4}", t.rate), units * t.rate));
            }
            from = to;
            if to.is_infinite() {
                break;
            }
        }
        if self.ft != 0.0 {
            lines.push((format!("Ft: {kwh:.2} × {:.4}", self.ft), kwh * self.ft));
        }
        if self.service != 0.0 {
            lines.push(("ค่าบริการรายเดือน".into(), self.service));
        }
        let net: f64 = lines.iter().map(|l| l.1).sum();
        if self.vat != 0.0 {
            lines.push((format!("VAT {}%", self.vat), net * self.vat / 100.0));
        }
        Bill {
            lines,
            total: net * (1.0 + self.vat / 100.0),
        }
    }

    /// Cost of `extra` units used on top of `already` units in the same cycle
    /// (what one more day / one appliance really adds to the bill).
    pub fn marginal_cost(&self, already: f64, extra: f64) -> f64 {
        self.bill(already + extra).total - self.bill(already).total
    }
}

/// Parse tier bounds from an MEA tariff sensor id such as
/// `sensor.mea_thailand_grid_tariff_type_1_2_greater_150_tier2_201_400` → (2, Some(400))
/// or `..._tier3_401_onward` → (3, None).
pub fn parse_mea_tier(entity_id: &str) -> Option<(u32, Option<f64>)> {
    let pos = entity_id.rfind("_tier")?;
    let rest = &entity_id[pos + 5..];
    let mut parts = rest.split('_');
    let index: u32 = parts.next()?.parse().ok()?;
    let _start = parts.next()?;
    let end = parts.next()?;
    Some((index, end.parse::<f64>().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mea() -> Tariff {
        Tariff {
            tiers: vec![
                Tier { rate: 3.0, upto: Some(200.0) },
                Tier { rate: 4.1584, upto: Some(400.0) },
                Tier { rate: 4.3583, upto: None },
            ],
            ft: 0.1623,
            service: 24.62,
            vat: 7.0,
        }
    }

    #[test]
    fn matches_the_dashboard_figure() {
        // 345.694 + 153.409 + 21.827 kWh on the user's meters showed 2,213 baht.
        let b = mea().bill(520.93);
        assert!((b.total - 2212.6).abs() < 1.5, "{}", b.total);
        assert_eq!(b.lines.len(), 6); // 3 tiers + Ft + service + VAT
    }

    #[test]
    fn small_usage_stays_in_first_tier() {
        let b = mea().bill(100.0);
        // (100*3 + 100*0.1623 + 24.62) * 1.07
        assert!((b.total - 364.71).abs() < 0.01, "{}", b.total);
        assert_eq!(b.lines[0].1, 300.0);
    }

    #[test]
    fn marginal_cost_uses_the_current_tier() {
        let t = mea();
        // Already at 450 units: 10 more cost 10 * (4.3583 + 0.1623) * 1.07
        assert!((t.marginal_cost(450.0, 10.0) - 48.37).abs() < 0.01);
        assert!((Tariff::flat(4.5).bill(10.0).total - 45.0).abs() < 1e-9);
    }

    #[test]
    fn parses_mea_entity_ids() {
        assert_eq!(parse_mea_tier("sensor.mea_thailand_grid_tariff_type_1_2_greater_150_tier1_1_200"), Some((1, Some(200.0))));
        assert_eq!(parse_mea_tier("sensor.mea_thailand_grid_tariff_type_1_2_greater_150_tier3_401_onward"), Some((3, None)));
        assert_eq!(parse_mea_tier("sensor.x_ft_rate"), None);
    }
}
