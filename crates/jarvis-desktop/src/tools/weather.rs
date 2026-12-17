//! Weather via Open-Meteo (free for non-commercial use, no API key).
//! Data: Open-Meteo.com (CC BY 4.0); place names: GeoNames; reverse geocoding:
//! OpenStreetMap Nominatim (ODbL, max 1 request/s; we call it once per lookup).

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::time::Duration;

const GEOCODE_URL: &str = "https://geocoding-api.open-meteo.com/v1/search";
const FORECAST_URL: &str = "https://api.open-meteo.com/v1/forecast";
const REVERSE_URL: &str = "https://nominatim.openstreetmap.org/reverse";
const SEARCH_URL: &str = "https://nominatim.openstreetmap.org/search";
const MAX_DAYS: u64 = 7;
const HOURLY_HOURS: u32 = 24;

#[derive(Clone)]
pub struct WeatherClient {
    http: reqwest::Client,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub name: String,
    pub country: String,
    pub admin1: String,
    pub latitude: f64,
    pub longitude: f64,
}

impl Place {
    /// A place known only by coordinates; `name` is what the result calls it.
    pub fn at(name: String, latitude: f64, longitude: f64) -> Self {
        Self {
            name,
            country: String::new(),
            admin1: String::new(),
            latitude,
            longitude,
        }
    }

    pub fn label(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        for s in [&self.name, &self.admin1, &self.country] {
            if !s.is_empty() && !parts.contains(&s.as_str()) {
                parts.push(s);
            }
        }
        parts.join(", ")
    }
}

impl WeatherClient {
    pub fn new() -> Result<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent("jarvis-desktop")
            .build()?;
        Ok(Self { http })
    }

    /// Place for a name (geocoded).
    pub async fn place(&self, location: &str) -> Result<Place> {
        self.geocode(location.trim()).await
    }

    /// Weather at known coordinates. `days` = 1..=7 (1 = today only);
    /// `hourly` adds the next 24 hours hour by hour.
    pub async fn weather_at(&self, place: &Place, days: u64, hourly: bool) -> Result<Value> {
        let days = days.clamp(1, MAX_DAYS);
        let mut query: Vec<(&str, String)> = vec![
            ("latitude", place.latitude.to_string()),
            ("longitude", place.longitude.to_string()),
            (
                "current",
                "temperature_2m,relative_humidity_2m,apparent_temperature,precipitation,weather_code,wind_speed_10m".into(),
            ),
            (
                "daily",
                "weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max,precipitation_sum,uv_index_max".into(),
            ),
            ("timezone", "auto".into()),
            ("forecast_days", days.to_string()),
        ];
        if hourly {
            query.push(("hourly", "weather_code,temperature_2m,precipitation_probability,precipitation".into()));
            query.push(("forecast_hours", HOURLY_HOURS.to_string()));
        }
        let resp = self
            .http
            .get(FORECAST_URL)
            .query(&query)
            .send()
            .await
            .context("เชื่อมต่อ Open-Meteo ไม่ได้")?;
        if !resp.status().is_success() {
            bail!("Open-Meteo ตอบ HTTP {}", resp.status());
        }
        let v: Value = resp.json().await?;
        let mut out = summarize_forecast(place, &v);
        if hourly {
            out["hourly"] = summarize_hourly(&v);
        }
        Ok(out)
    }

    /// Thai address (ตำบล, อำเภอ, จังหวัด, ประเทศ) for coordinates, via OpenStreetMap Nominatim.
    pub async fn reverse(&self, lat: f64, lon: f64) -> Result<String> {
        let resp = self
            .http
            .get(REVERSE_URL)
            .query(&[
                ("format", "jsonv2".to_string()),
                ("lat", lat.to_string()),
                ("lon", lon.to_string()),
                ("zoom", "14".into()),
                ("accept-language", "th".into()),
            ])
            .send()
            .await
            .context("เชื่อมต่อ OpenStreetMap ไม่ได้")?;
        if !resp.status().is_success() {
            bail!("OpenStreetMap ตอบ HTTP {}", resp.status());
        }
        let v: Value = resp.json().await?;
        address_label(&v).ok_or_else(|| anyhow::anyhow!("ไม่พบชื่อสถานที่ของพิกัดนี้"))
    }

    async fn geocode(&self, name: &str) -> Result<Place> {
        // Thai names are often missing from GeoNames, so try Thai first, then English.
        for lang in ["th", "en"] {
            let resp = self
                .http
                .get(GEOCODE_URL)
                .query(&[("name", name), ("count", "1"), ("language", lang)])
                .send()
                .await
                .context("เชื่อมต่อ Open-Meteo geocoding ไม่ได้")?;
            if !resp.status().is_success() {
                bail!("Open-Meteo geocoding ตอบ HTTP {}", resp.status());
            }
            let v: Value = resp.json().await?;
            if let Some(p) = parse_place(&v) {
                return Ok(p);
            }
        }
        // GeoNames knows cities, not Thai sub-districts ("ตำบลพะวง อำเภอเมืองสงขลา"): ask OSM.
        if let Some(p) = self.search_osm(name).await? {
            return Ok(p);
        }
        bail!("หาตำแหน่ง \"{name}\" ไม่เจอ: ลองชื่อเมืองภาษาอังกฤษ เช่น Chiang Mai")
    }

    async fn search_osm(&self, q: &str) -> Result<Option<Place>> {
        let resp = self
            .http
            .get(SEARCH_URL)
            .query(&[
                ("format", "jsonv2"),
                ("q", q),
                ("limit", "1"),
                ("addressdetails", "1"),
                ("accept-language", "th"),
            ])
            .send()
            .await
            .context("เชื่อมต่อ OpenStreetMap ไม่ได้")?;
        if !resp.status().is_success() {
            bail!("OpenStreetMap ตอบ HTTP {}", resp.status());
        }
        let v: Value = resp.json().await?;
        Ok(parse_osm_search(&v))
    }
}

pub fn parse_place(v: &Value) -> Option<Place> {
    let r = v["results"].as_array()?.first()?;
    let s = |k: &str| r[k].as_str().unwrap_or_default().to_string();
    Some(Place {
        name: s("name"),
        country: s("country"),
        admin1: s("admin1"),
        latitude: r["latitude"].as_f64()?,
        longitude: r["longitude"].as_f64()?,
    })
}

/// Compact, speakable result for the model.
pub fn summarize_forecast(place: &Place, v: &Value) -> Value {
    let c = &v["current"];
    let current = json!({
        "time": c["time"],
        "condition": c["weather_code"].as_u64().map(wmo_th),
        "temperature_c": c["temperature_2m"],
        "feels_like_c": c["apparent_temperature"],
        "humidity_pct": c["relative_humidity_2m"],
        "precipitation_mm": c["precipitation"],
        "wind_kmh": c["wind_speed_10m"],
    });
    let d = &v["daily"];
    let n = d["time"].as_array().map_or(0, Vec::len);
    let at = |k: &str, i: usize| d[k].get(i).cloned().unwrap_or(Value::Null);
    let daily: Vec<Value> = (0..n)
        .map(|i| {
            json!({
                "date": at("time", i),
                "day": match i { 0 => "วันนี้", 1 => "พรุ่งนี้", _ => "" },
                "condition": at("weather_code", i).as_u64().map(wmo_th),
                "min_c": at("temperature_2m_min", i),
                "max_c": at("temperature_2m_max", i),
                "rain_chance_pct": at("precipitation_probability_max", i),
                "rain_mm": at("precipitation_sum", i),
                "uv_max": at("uv_index_max", i),
            })
        })
        .collect();
    json!({
        "ok": true,
        "location": place.label(),
        "current": current,
        "daily": daily,
        "source": "Open-Meteo",
    })
}

/// Next hours from `hourly` (time as HH:MM local).
pub fn summarize_hourly(v: &Value) -> Value {
    let h = &v["hourly"];
    let n = h["time"].as_array().map_or(0, Vec::len);
    let at = |k: &str, i: usize| h[k].get(i).cloned().unwrap_or(Value::Null);
    let rows: Vec<Value> = (0..n)
        .map(|i| {
            let t = at("time", i);
            let t = t.as_str().unwrap_or_default();
            json!({
                "time": t.get(11..16).unwrap_or(t),
                "condition": at("weather_code", i).as_u64().map(wmo_th),
                "temp_c": at("temperature_2m", i),
                "rain_chance_pct": at("precipitation_probability", i),
                "rain_mm": at("precipitation", i),
            })
        })
        .collect();
    Value::Array(rows)
}

/// First hit of a Nominatim search (coordinates come as strings).
pub fn parse_osm_search(v: &Value) -> Option<Place> {
    let r = v.as_array()?.first()?;
    let num = |k: &str| r[k].as_str().and_then(|s| s.parse::<f64>().ok());
    let name = address_label(r)
        .or_else(|| r["display_name"].as_str().map(str::to_string))
        .unwrap_or_default();
    Some(Place::at(name, num("lat")?, num("lon")?))
}

/// "ตำบล X, อำเภอ Y, จังหวัด Z, ประเทศไทย" from a Nominatim reverse result.
pub fn address_label(v: &Value) -> Option<String> {
    let a = v.get("address")?;
    let mut parts: Vec<&str> = Vec::new();
    for k in [
        "village", "hamlet", "suburb", "subdistrict", "town", "city_district", "municipality", "city", "county", "state_district",
        "state", "province", "country",
    ] {
        if let Some(s) = a[k].as_str().filter(|s| !s.is_empty()) {
            if !parts.contains(&s) {
                parts.push(s);
            }
        }
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// WMO weather interpretation code -> Thai.
pub fn wmo_th(code: u64) -> &'static str {
    match code {
        0 => "ท้องฟ้าแจ่มใส",
        1 => "ท้องฟ้าโปร่งเป็นส่วนใหญ่",
        2 => "มีเมฆบางส่วน",
        3 => "เมฆมาก",
        45 | 48 => "มีหมอก",
        51 | 53 | 55 => "ฝนปรอย",
        56 | 57 => "ฝนปรอยเยือกแข็ง",
        61 => "ฝนตกเล็กน้อย",
        63 => "ฝนตกปานกลาง",
        65 => "ฝนตกหนัก",
        66 | 67 => "ฝนเยือกแข็ง",
        71 | 73 | 75 | 77 => "หิมะตก",
        80 => "ฝนตกเป็นช่วงๆ เล็กน้อย",
        81 => "ฝนตกเป็นช่วงๆ",
        82 => "ฝนตกหนักเป็นช่วงๆ",
        85 | 86 => "หิมะตกเป็นช่วงๆ",
        95 => "พายุฝนฟ้าคะนอง",
        96 | 99 => "พายุฝนฟ้าคะนองมีลูกเห็บ",
        _ => "ไม่ทราบ",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_geocoding_result() {
        let v = json!({"results": [{"name": "Chiang Mai", "latitude": 18.79, "longitude": 98.98,
            "country": "Thailand", "admin1": "Chiang Mai"}]});
        let p = parse_place(&v).unwrap();
        assert_eq!(p.latitude, 18.79);
        assert_eq!(p.label(), "Chiang Mai, Thailand");
        assert!(parse_place(&json!({"generationtime_ms": 1.0})).is_none());
    }

    /// Hits the real API: `cargo test -p jarvis-desktop live_weather -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_weather() {
        let w = WeatherClient::new().unwrap();
        for (loc, days, hourly) in [("เชียงใหม่", 2, false), ("Tokyo", 1, true)] {
            let p = w.place(loc).await.unwrap();
            let v = w.weather_at(&p, days, hourly).await.unwrap();
            println!("{}", serde_json::to_string_pretty(&v).unwrap());
            assert_eq!(v["ok"], true);
            assert_eq!(v["hourly"].as_array().map(Vec::len), hourly.then_some(24));
        }
        assert!(w.place("zzqqxxnotaplace").await.is_err());
        let addr = w.reverse(7.002, 100.4573).await.unwrap();
        println!("{addr}");
        assert!(addr.contains("สงขลา"));
    }

    #[test]
    fn summarizes_hourly_and_address() {
        let v = json!({"hourly": {"time": ["2026-12-14T21:00", "2026-12-14T22:00"],
            "weather_code": [51, 95], "temperature_2m": [25.0, 24.5],
            "precipitation_probability": [40, 85], "precipitation": [0.1, 2.0]}});
        let h = summarize_hourly(&v);
        assert_eq!(h[1]["time"], "22:00");
        assert_eq!(h[1]["condition"], "พายุฝนฟ้าคะนอง");
        assert_eq!(h[0]["rain_chance_pct"], 40);

        let r = json!({"address": {"suburb": "ตำบลหาดใหญ่", "county": "อำเภอหาดใหญ่",
            "state": "จังหวัดสงขลา", "country": "ประเทศไทย", "postcode": "90110"}});
        assert_eq!(
            address_label(&r).unwrap(),
            "ตำบลหาดใหญ่, อำเภอหาดใหญ่, จังหวัดสงขลา, ประเทศไทย"
        );
        assert!(address_label(&json!({"error": "Unable to geocode"})).is_none());

        let s = json!([{"lat": "7.1405768", "lon": "100.5709787",
            "address": {"village": "บ้านบางดาน", "suburb": "พะวง", "county": "อำเภอเมืองสงขลา",
                "state": "จังหวัดสงขลา", "country": "ประเทศไทย"}}]);
        let p = parse_osm_search(&s).unwrap();
        assert_eq!(p.latitude, 7.1405768);
        assert_eq!(p.name, "บ้านบางดาน, พะวง, อำเภอเมืองสงขลา, จังหวัดสงขลา, ประเทศไทย");
        assert!(parse_osm_search(&json!([])).is_none());
    }

    #[test]
    fn summarizes_forecast() {
        let place = Place {
            name: "Bangkok".into(),
            country: "Thailand".into(),
            admin1: "Bangkok".into(),
            latitude: 13.75,
            longitude: 100.5,
        };
        let v = json!({
            "current": {"time": "2026-12-14T19:00", "temperature_2m": 27.1, "apparent_temperature": 29.0,
                "relative_humidity_2m": 70, "precipitation": 0.0, "weather_code": 2, "wind_speed_10m": 8.3},
            "daily": {"time": ["2026-12-14", "2026-12-15"], "weather_code": [2, 61],
                "temperature_2m_max": [32.0, 31.0], "temperature_2m_min": [23.0, 22.5],
                "precipitation_probability_max": [10, 60], "precipitation_sum": [0.0, 3.2],
                "uv_index_max": [8.1, 6.0]}
        });
        let s = summarize_forecast(&place, &v);
        assert_eq!(s["location"], "Bangkok, Thailand");
        assert_eq!(s["current"]["condition"], "มีเมฆบางส่วน");
        assert_eq!(s["daily"][1]["day"], "พรุ่งนี้");
        assert_eq!(s["daily"][1]["condition"], "ฝนตกเล็กน้อย");
        assert_eq!(s["daily"][1]["rain_chance_pct"], 60);
    }
}
