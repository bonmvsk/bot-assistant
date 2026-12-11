//! Loads/saves settings: TOML for normal settings, the OS keyring
//! (Windows Credential Manager) for secrets.

use anyhow::{Context, Result};
use jarvis_core::config::{Config, Secrets};
use std::path::PathBuf;

const KEYRING_SERVICE: &str = "jarvis-assistant";

/// `%APPDATA%\Jarvis\config\config.toml`, or `$JARVIS_CONFIG_DIR/config.toml` when set.
pub fn config_path() -> Result<PathBuf> {
    if let Ok(dir) = std::env::var("JARVIS_CONFIG_DIR") {
        return Ok(PathBuf::from(dir).join("config.toml"));
    }
    let dirs = directories::ProjectDirs::from("", "", "Jarvis")
        .context("cannot find the user's config directory")?;
    Ok(dirs.config_dir().join("config.toml"))
}

/// Where recordings and other app data go (`%LOCALAPPDATA%\Jarvis\data`,
/// or `$JARVIS_CONFIG_DIR` when set).
pub fn data_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("JARVIS_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    directories::ProjectDirs::from("", "", "Jarvis")
        .map(|d| d.data_local_dir().to_path_buf())
        .unwrap_or_else(std::env::temp_dir)
}

pub fn load_config() -> Config {
    let Ok(path) = config_path() else {
        return Config::default();
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => toml::from_str(&text).unwrap_or_else(|e| {
            tracing::warn!("config at {} is invalid, using defaults: {e}", path.display());
            Config::default()
        }),
        Err(_) => Config::default(),
    }
}

pub fn save_config(cfg: &Config) -> Result<()> {
    let path = config_path()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = toml::to_string_pretty(cfg)?;
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

fn mcp_key(server: &str) -> String {
    format!("mcp::{server}")
}

pub fn load_secrets(cfg: &Config) -> Secrets {
    let mut mcp = std::collections::BTreeMap::new();
    for server in &cfg.mcp {
        let raw = read_secret(&mcp_key(&server.name));
        if !raw.is_empty() {
            match serde_json::from_str(&raw) {
                Ok(v) => {
                    mcp.insert(server.name.clone(), v);
                }
                Err(e) => tracing::warn!("MCP secret for {} is invalid: {e}", server.name),
            }
        }
    }
    Secrets {
        gemini_api_key: read_secret(Secrets::GEMINI_API_KEY),
        ha_token: read_secret(Secrets::HA_TOKEN),
        mcp,
    }
}

/// `old` is the previous config, so secrets of removed MCP servers get deleted.
pub fn save_secrets(s: &Secrets, cfg: &Config, old: &Config) -> Result<()> {
    write_secret(Secrets::GEMINI_API_KEY, &s.gemini_api_key)?;
    write_secret(Secrets::HA_TOKEN, &s.ha_token)?;
    for server in &cfg.mcp {
        let value = s
            .mcp
            .get(&server.name)
            .filter(|v| !v.is_empty())
            .map(serde_json::to_string)
            .transpose()?
            .unwrap_or_default();
        write_secret(&mcp_key(&server.name), &value)?;
    }
    for gone in old.mcp.iter().filter(|o| !cfg.mcp.iter().any(|n| n.name == o.name)) {
        write_secret(&mcp_key(&gone.name), "")?;
    }
    Ok(())
}

fn read_secret(name: &str) -> String {
    match keyring::Entry::new(KEYRING_SERVICE, name).and_then(|e| e.get_password()) {
        Ok(v) => v,
        Err(keyring::Error::NoEntry) => String::new(),
        Err(e) => {
            tracing::warn!("cannot read secret {name} from keyring: {e}");
            String::new()
        }
    }
}

fn write_secret(name: &str, value: &str) -> Result<()> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, name)?;
    let value = value.trim();
    if value.is_empty() {
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.into()),
        }
    } else {
        entry
            .set_password(value)
            .with_context(|| format!("cannot store {name} in Windows Credential Manager"))
    }
}
