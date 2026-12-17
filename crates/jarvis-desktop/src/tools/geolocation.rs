//! This computer's position from the Windows Location service (Wi-Fi / GPS / IP,
//! whatever Windows has). Needs Settings → Privacy → Location → "Allow desktop apps
//! to access your location".

use anyhow::{Result, anyhow, bail};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Devices::Geolocation::{GeolocationAccessStatus, Geolocator, PositionAccuracy};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DevicePosition {
    pub latitude: f64,
    pub longitude: f64,
    /// Radius of uncertainty in metres.
    pub accuracy_m: f64,
}

/// The position barely changes for a desktop, so reuse it for a while.
const CACHE_FOR: Duration = Duration::from_secs(30 * 60);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(15);

static CACHE: Mutex<Option<(Instant, DevicePosition)>> = Mutex::new(None);

pub async fn device_position() -> Result<DevicePosition> {
    if let Some((at, p)) = *CACHE.lock().unwrap() {
        if at.elapsed() < CACHE_FOR {
            return Ok(p);
        }
    }
    let work = tokio::task::spawn_blocking(lookup_blocking);
    let p = tokio::time::timeout(LOOKUP_TIMEOUT, work)
        .await
        .map_err(|_| anyhow!("Windows Location ไม่ตอบภายใน {} วินาที", LOOKUP_TIMEOUT.as_secs()))?
        .map_err(|e| anyhow!("{e}"))??;
    tracing::info!("device location: {:.3},{:.3} (±{:.0} m)", p.latitude, p.longitude, p.accuracy_m);
    *CACHE.lock().unwrap() = Some((Instant::now(), p));
    Ok(p)
}

/// Home location the user told the assistant ("my house is in ตำบลพะวง ..."),
/// kept in `home_location.json` next to the app data so the settings screen
/// cannot overwrite it.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SavedHome {
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
}

fn saved_home_path() -> std::path::PathBuf {
    crate::config_store::data_dir().join("home_location.json")
}

pub fn load_saved_home() -> Option<SavedHome> {
    let text = std::fs::read_to_string(saved_home_path()).ok()?;
    serde_json::from_str(&text)
        .inspect_err(|e| tracing::warn!("home_location.json is invalid: {e}"))
        .ok()
}

/// `None` forgets the saved home.
pub fn save_home(home: Option<&SavedHome>) -> Result<()> {
    let path = saved_home_path();
    match home {
        Some(h) => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&path, serde_json::to_string_pretty(h)?)?;
        }
        None => {
            if path.exists() {
                std::fs::remove_file(&path)?;
            }
        }
    }
    Ok(())
}

fn lookup_blocking() -> Result<DevicePosition> {
    let access = Geolocator::RequestAccessAsync()?.join()?;
    if access != GeolocationAccessStatus::Allowed {
        bail!(
            "Windows ไม่อนุญาตให้อ่านตำแหน่งเครื่อง: เปิดที่ Settings → Privacy → Location \
(Location service และ \"Allow desktop apps to access your location\")"
        );
    }
    let g = Geolocator::new()?;
    g.SetDesiredAccuracy(PositionAccuracy::Default)?;
    let c = g.GetGeopositionAsync()?.join()?.Coordinate()?;
    let pos = c.Point()?.Position()?;
    Ok(DevicePosition {
        latitude: pos.Latitude,
        longitude: pos.Longitude,
        accuracy_m: c.Accuracy().unwrap_or(0.0),
    })
}
