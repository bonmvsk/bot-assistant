//! Watches Home Assistant in the background: feeds the HUD's house panel and raises
//! alerts by itself (the assistant does not have to be asked first).

use super::session::Emit;
use crate::messages::{AppEvent, ClimateRow, HomeSnapshot, PowerRow, Service};
use crate::tools::energy::{self, EnergySetup, HomeLayout};
use crate::tools::home_assistant::HaClient;
use crate::tools::timers::Notice;
use chrono::{Local, TimeZone, Timelike};
use jarvis_core::config::Config;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::UnboundedSender;

/// What the monitor learned about the house; sessions reuse it instead of asking again.
#[derive(Default)]
pub struct Shared {
    pub energy: Mutex<Option<EnergySetup>>,
}

const POLL: Duration = Duration::from_secs(10);
const REDISCOVER: Duration = Duration::from_secs(30 * 60);
const CHART_RELOAD: Duration = Duration::from_secs(5 * 60);
/// A reading older than this is flagged as approximate.
const STALE_SECS: i64 = 120;
/// Below this the "rest of the house" figure cannot be real.
const MIN_REST_WATTS: f64 = 60.0;
/// Do not repeat the same alert more often than this.
const ALERT_EVERY: Duration = Duration::from_secs(45 * 60);

pub fn spawn(
    cfg: Arc<Config>,
    token: String,
    emit: Emit,
    shared: Arc<Shared>,
    notices: UnboundedSender<Notice>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Ok(ha) = HaClient::new(&cfg.home_assistant.url, &token) else { return };
        let hcfg = &cfg.home_assistant;
        let mut setup: Option<EnergySetup> = None;
        let mut layout: Option<HomeLayout> = None;
        let mut discovered: Option<Instant> = None;
        let mut hist: Vec<(i64, f64)> = Vec::new();
        let mut hist_at: Option<Instant> = None;
        let mut live: Vec<(i64, f64)> = Vec::new();
        let mut last_ok: Option<bool> = None;
        let mut over_since: Option<Instant> = None;
        let mut last_power_alert: Option<Instant> = None;
        let mut last_bill_alert: Option<Instant> = None;
        loop {
            if discovered.is_none_or(|t| t.elapsed() > REDISCOVER) {
                if let Ok(d) = ha.dashboards().await {
                    setup = EnergySetup::from_dashboards(&d);
                    layout = HomeLayout::from_dashboards(&d);
                    discovered = Some(Instant::now());
                }
            }
            let states = match ha.states().await {
                Ok(s) => s,
                Err(e) => {
                    if last_ok != Some(false) {
                        emit(AppEvent::Status {
                            service: Service::HomeAssistant,
                            ok: false,
                            message: format!("{e:#}"),
                        });
                        last_ok = Some(false);
                    }
                    tokio::time::sleep(POLL * 3).await;
                    continue;
                }
            };
            if last_ok == Some(false) {
                emit(AppEvent::Status {
                    service: Service::HomeAssistant,
                    ok: true,
                    message: "เชื่อมต่อแล้ว".into(),
                });
            }
            last_ok = Some(true);
            if setup.is_none() {
                setup = EnergySetup::from_states(&states, &hcfg.main_energy_entity);
            }
            *shared.energy.lock().unwrap() = setup.clone();
            let lay = layout
                .clone()
                .unwrap_or_else(|| HomeLayout::from_states(&states, &|id| hcfg.is_hidden(id)));

            // Today's power curve: 5-minute means from the recorder, live readings after.
            let day0 = Local::now().date_naive().and_hms_opt(0, 0, 0).and_then(|d| Local.from_local_datetime(&d).earliest());
            let power_ids = setup.as_ref().map(|s| s.power.clone()).unwrap_or_default();
            if let (Some(day0), false) = (day0, power_ids.is_empty()) {
                if hist_at.is_none_or(|t| t.elapsed() > CHART_RELOAD) {
                    let by_id: HashMap<&str, &Value> =
                        states.iter().filter_map(|s| Some((s["entity_id"].as_str()?, s))).collect();
                    if let Ok(v) = ha
                        .statistics(&power_ids, day0.with_timezone(&chrono::Utc), chrono::Utc::now(), "5minute")
                        .await
                    {
                        let mut sum: std::collections::BTreeMap<i64, f64> = Default::default();
                        for id in &power_ids {
                            let k = if by_id.get(id.as_str()).is_some_and(|s| s["attributes"]["unit_of_measurement"] == "kW") { 1000.0 } else { 1.0 };
                            for b in v[id].as_array().into_iter().flatten() {
                                if let (Some(t), Some(m)) = (b["start"].as_i64(), b["mean"].as_f64()) {
                                    *sum.entry(t + 150_000).or_default() += m * k;
                                }
                            }
                        }
                        hist = sum.into_iter().collect();
                        hist_at = Some(Instant::now());
                    }
                }
                let d0 = day0.timestamp_millis();
                live.retain(|p| p.0 >= d0);
            }

            let snap = build_snapshot(&cfg, setup.as_ref(), &lay, &states, &hist, &mut live);

            // Alerts raised without being asked.
            let a = &cfg.alerts;
            if a.power_watts > 0 {
                let over = snap.power_w.is_some_and(|w| w >= a.power_watts as f64);
                over_since = if over { over_since.or(Some(Instant::now())) } else { None };
                // Sustained (not a kettle switching on) and not repeated too often.
                if over_since.is_some_and(|t| t.elapsed() >= Duration::from_secs(60))
                    && last_power_alert.is_none_or(|t| t.elapsed() > ALERT_EVERY)
                {
                    last_power_alert = Some(Instant::now());
                    let top = snap
                        .devices
                        .iter()
                        .filter(|d| d.watts >= 200.0)
                        .map(|d| format!("{} {:.0} วัตต์", d.name, d.watts))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let _ = notices.send(Notice::Alert(format!(
                        "ตอนนี้บ้านใช้ไฟ {:.1} กิโลวัตต์ สูงกว่าที่ตั้งไว้ {:.1} กิโลวัตต์{}",
                        snap.power_w.unwrap_or(0.0) / 1000.0,
                        a.power_watts as f64 / 1000.0,
                        if top.is_empty() { String::new() } else { format!(" ({top})") }
                    )));
                }
            }
            if a.bill_baht > 0
                && snap.projected_baht.is_some_and(|b| b >= a.bill_baht as f64)
                && last_bill_alert.is_none_or(|t| t.elapsed() > Duration::from_secs(20 * 3600))
            {
                last_bill_alert = Some(Instant::now());
                let _ = notices.send(Notice::Alert(format!(
                    "ถ้าใช้ไฟในอัตรานี้ต่อไป ค่าไฟรอบบิลนี้จะอยู่ที่ประมาณ {:.0} บาท เกินงบที่ตั้งไว้ {} บาท",
                    snap.projected_baht.unwrap_or(0.0),
                    a.bill_baht
                )));
            }

            emit(AppEvent::Home(Box::new(snap)));
            tokio::time::sleep(POLL).await;
        }
    })
}

fn friendly(s: &Value, id: &str) -> String {
    s["attributes"]["friendly_name"].as_str().unwrap_or(id).to_string()
}

/// Pure: turn Home Assistant states into the HUD snapshot.
pub fn build_snapshot(
    cfg: &Config,
    setup: Option<&EnergySetup>,
    layout: &HomeLayout,
    states: &[Value],
    hist: &[(i64, f64)],
    live: &mut Vec<(i64, f64)>,
) -> HomeSnapshot {
    let by_id: HashMap<&str, &Value> = states.iter().filter_map(|s| Some((s["entity_id"].as_str()?, s))).collect();
    let now = chrono::Utc::now();
    let hcfg = &cfg.home_assistant;
    let mut snap = HomeSnapshot {
        warn_watts: if cfg.alerts.power_watts > 0 { cfg.alerts.power_watts as f64 } else { 4500.0 },
        ..Default::default()
    };
    let stale = |id: &str| by_id.get(id).and_then(|s| energy::age_secs(s, now)).is_some_and(|a| a > STALE_SECS);

    if let Some(s) = setup {
        snap.power_w = energy::sum_of(&s.power, &by_id, energy::watts_of);
        // A cloud sensor that is drawing real power but has not reported lately.
        snap.power_approx = s.power.iter().any(|id| {
            stale(id) && by_id.get(id.as_str()).and_then(|st| energy::watts_of(st)).is_some_and(|w| w > 50.0)
        });
        snap.today_kwh = energy::sum_of(&s.today, &by_id, energy::kwh_of);
        snap.cycle_kwh = energy::sum_of(&s.billing, &by_id, energy::kwh_of);
        snap.cycle_day = energy::billing_day(Some(s), &by_id, hcfg.billing_day);
        let (tariff, tiered) = s.tariff(&by_id, hcfg.electricity_rate);
        snap.tiered = tiered;
        if let Some(k) = snap.cycle_kwh {
            snap.bill_baht = Some(tariff.bill(k).total);
            if let Some((c0, _)) = crate::tools::home_assistant::range_bounds("billing_cycle", Local::now(), snap.cycle_day) {
                let days = ((now - c0).num_minutes() as f64 / 1440.0).max(0.5);
                snap.projected_baht = Some(tariff.bill(k / days * 30.4).total);
            }
        }
        let mut listed = 0.0;
        for (id, name) in &s.devices {
            if let Some(w) = by_id.get(id.as_str()).and_then(|st| energy::watts_of(st)) {
                listed += w;
                let unsure = (stale(id) && w > 50.0) || energy::still_settling(id, &by_id, now);
                snap.devices.push(PowerRow { name: name.clone(), watts: w, stale: unsure });
            }
        }
        if let (Some(total), false) = (snap.power_w, snap.devices.is_empty()) {
            // A house never idles at zero (fridge, router, standby). When the listed
            // appliances add up to the whole meter, one of them is reporting an old,
            // higher figure: say so instead of showing "0 W" for everything else.
            let rest = total - listed;
            let impossible = rest < MIN_REST_WATTS;
            if impossible {
                for d in snap.devices.iter_mut().filter(|d| d.watts > 100.0) {
                    d.stale = true;
                }
            }
            snap.devices.push(PowerRow { name: "อื่นๆ ในบ้าน".into(), watts: rest.max(0.0), stale: impossible });
        }
        snap.devices.sort_by(|a, b| b.watts.total_cmp(&a.watts));
    }

    snap.lights_total = layout.lights.len();
    for (id, name) in &layout.lights {
        if let Some(s) = by_id.get(id.as_str()) {
            if s["state"] == "on" {
                // Prefer the name the user gave it (dashboard, then spoken alias).
                let alias = hcfg.aliases.iter().find(|(_, e)| e.as_str() == id.as_str()).map(|(a, _)| a.clone());
                snap.lights_on.push(name.clone().or(alias).unwrap_or_else(|| friendly(s, id)));
            }
        }
    }
    for id in &layout.climates {
        let Some(s) = by_id.get(id.as_str()).filter(|s| energy::is_air_conditioner(s)) else { continue };
        let state = s["state"].as_str().unwrap_or("");
        snap.climates.push(ClimateRow {
            name: friendly(s, id),
            running: !matches!(state, "off" | "unavailable" | "unknown"),
            target: s["attributes"]["temperature"].as_f64(),
            room_temp: s["attributes"]["current_temperature"].as_f64(),
        });
    }

    // Chart: recorder history, then the live readings taken after it.
    if let Some(w) = snap.power_w {
        let t = now.timestamp_millis();
        if live.last().is_none_or(|p| t - p.0 >= 20_000) {
            live.push((t, w));
        }
    }
    let last_hist = hist.last().map(|p| p.0).unwrap_or(0);
    let hours = |ms: i64| {
        Local
            .timestamp_millis_opt(ms)
            .earliest()
            .map(|d| d.hour() as f64 + d.minute() as f64 / 60.0 + d.second() as f64 / 3600.0)
            .unwrap_or(0.0)
    };
    let pts: Vec<(i64, f64)> = hist.iter().copied().chain(live.iter().copied().filter(|p| p.0 > last_hist)).collect();
    if let Some(p) = pts.iter().max_by(|a, b| a.1.total_cmp(&b.1)) {
        if let Some(d) = Local.timestamp_millis_opt(p.0).earliest() {
            snap.peak = Some((d.format("%H:%M").to_string(), p.1));
        }
    }
    snap.chart = pts.iter().map(|p| [hours(p.0), p.1 / 1000.0]).collect();
    snap
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn snapshot_adds_meters_and_prices_the_cycle() {
        let dash = json!({"cards": [{"energy": {
            "power": ["sensor.main_w", "sensor.ac_w"], "today": ["sensor.main_today"], "month": ["sensor.m"],
            "cost": {"kwh": ["sensor.bill_a", "sensor.bill_b"],
                "tiers": [{"rate": "sensor.t1", "upto": 200}, {"rate": "sensor.t2", "upto": 400}, {"rate": "sensor.t3"}],
                "ft": "sensor.ft", "service": "sensor.svc", "vat": 7},
            "devices": [{"entity": "sensor.ac_w", "name": "แอร์"}]
        }, "rooms": {"a": {"entity": ["switch.l1", "switch.l2"], "devices": ["climate.ac", "climate.fridge"]}}}]});
        let setup = EnergySetup::from_dashboards(&[dash.clone()]).unwrap();
        let layout = HomeLayout::from_dashboards(&[dash]).unwrap();
        let now = chrono::Utc::now().to_rfc3339();
        let st = |id: &str, v: &str, unit: &str| json!({"entity_id": id, "state": v, "last_updated": now, "attributes": {"unit_of_measurement": unit}});
        let states = vec![
            st("sensor.main_w", "0.8", "kW"),
            st("sensor.ac_w", "1700", "W"),
            st("sensor.main_today", "11.5", "kWh"),
            st("sensor.bill_a", "367.52", "kWh"),
            st("sensor.bill_b", "153.41", "kWh"),
            st("sensor.t1", "3.0", ""), st("sensor.t2", "4.1584", ""), st("sensor.t3", "4.3583", ""),
            st("sensor.ft", "0.1623", ""), st("sensor.svc", "24.62", ""),
            json!({"entity_id": "switch.l1", "state": "on", "attributes": {"friendly_name": "ไฟโต๊ะ"}}),
            json!({"entity_id": "switch.l2", "state": "off", "attributes": {}}),
            json!({"entity_id": "climate.ac", "state": "cool", "attributes": {"friendly_name": "แอร์", "hvac_modes": ["off", "cool"], "temperature": 25.0, "current_temperature": 27.0}}),
            json!({"entity_id": "climate.fridge", "state": "auto", "attributes": {"hvac_modes": ["auto"]}}),
        ];
        let mut live = Vec::new();
        let s = build_snapshot(&Config::default(), Some(&setup), &layout, &states, &[], &mut live);
        assert_eq!(s.power_w, Some(2500.0));
        assert!(!s.power_approx);
        assert_eq!(s.today_kwh, Some(11.5));
        assert!((s.bill_baht.unwrap() - 2212.6).abs() < 1.5);
        assert!(s.tiered);
        assert_eq!(s.devices[0].name, "แอร์");
        assert_eq!(s.devices[1].watts, 800.0); // the rest of the house
        assert_eq!((s.lights_on.clone(), s.lights_total), (vec!["ไฟโต๊ะ".to_string()], 2));
        assert_eq!(s.climates.len(), 1); // the fridge is not an air conditioner
        assert!(s.climates[0].running);
        assert!(!s.devices[1].stale);
        // The AC still reports 1,700 W after its compressor stopped: the rest cannot be 0.
        let mut states2 = states.clone();
        states2[0] = st("sensor.main_w", "0.3", "kW");
        states2[1] = st("sensor.ac_w", "1700", "W");
        let mut setup2 = setup.clone();
        setup2.power = vec!["sensor.main_w".into()]; // AC wired behind the main meter
        let s2 = build_snapshot(&Config::default(), Some(&setup2), &layout, &states2, &[], &mut Vec::new());
        let rest = s2.devices.iter().find(|d| d.name == "อื่นๆ ในบ้าน").unwrap();
        assert!(rest.stale && rest.watts == 0.0);
        assert!(s2.devices.iter().find(|d| d.name == "แอร์").unwrap().stale);
        assert_eq!(live.len(), 1);
        assert_eq!(s.chart.len(), 1);
    }

    /// Real house, threshold lowered to 100 W: the monitor must raise the alert by
    /// itself after the load has stayed above it for a minute.
    /// `cargo test -p jarvis-desktop live_power_alert -- --ignored --nocapture`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn live_power_alert() {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let mut cfg = crate::config_store::load_config();
        let secrets = crate::config_store::load_secrets(&cfg);
        if secrets.ha_token.trim().is_empty() {
            return;
        }
        cfg.alerts.power_watts = 100;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let snaps = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let emit: Emit = {
            let snaps = snaps.clone();
            Arc::new(move |e| {
                if let AppEvent::Home(h) = e {
                    if snaps.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                        println!("first snapshot: {:?} W, bill {:?}, lights {}/{}, {} chart points", h.power_w, h.bill_baht.map(|b| b.round()), h.lights_on.len(), h.lights_total, h.chart.len());
                    }
                }
            })
        };
        let task = spawn(Arc::new(cfg), secrets.ha_token.clone(), emit, Arc::default(), tx);
        let got = tokio::time::timeout(Duration::from_secs(100), rx.recv()).await;
        task.abort();
        println!("snapshots: {}", snaps.load(std::sync::atomic::Ordering::SeqCst));
        match got {
            Ok(Some(Notice::Alert(text))) => println!("ALERT: {text}"),
            other => panic!("no alert: {other:?}"),
        }
    }
}
