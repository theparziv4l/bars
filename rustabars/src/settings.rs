//! Persistent application settings stored in `<data>/settings.json`.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const DEFAULT_TIMEOUT_SECS: i64 = 3600;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default = "default_timeout_secs")]
    pub default_timeout: i64,
}

fn default_timeout_secs() -> i64 {
    DEFAULT_TIMEOUT_SECS
}

impl Default for AppSettings {
    fn default() -> Self {
        Self { default_timeout: DEFAULT_TIMEOUT_SECS }
    }
}

pub fn settings_file(data: &Path) -> PathBuf {
    data.join("settings.json")
}

pub fn load(data: &Path) -> AppSettings {
    let parsed = std::fs::read_to_string(settings_file(data))
        .ok()
        .and_then(|s| serde_json::from_str::<AppSettings>(&s).ok());
    match parsed {
        Some(cfg) if cfg.default_timeout >= 1 => cfg,
        _ => AppSettings::default(),
    }
}

pub fn save(data: &Path, cfg: &AppSettings) -> Result<()> {
    if cfg.default_timeout < 1 {
        bail!("default_timeout must be at least 1 second");
    }
    std::fs::create_dir_all(data)?;
    let tmp = data.join("settings.json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(cfg)?)?;
    std::fs::rename(tmp, settings_file(data))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rustabars-settings-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_or_corrupt_file_returns_default() {
        let dir = tmp_dir("missing");
        assert_eq!(load(&dir).default_timeout, DEFAULT_TIMEOUT_SECS);
        std::fs::write(settings_file(&dir), "not json").unwrap();
        assert_eq!(load(&dir).default_timeout, DEFAULT_TIMEOUT_SECS);
        std::fs::write(settings_file(&dir), r#"{"default_timeout": 0}"#).unwrap();
        assert_eq!(load(&dir).default_timeout, DEFAULT_TIMEOUT_SECS);
        std::fs::write(settings_file(&dir), r#"{"default_timeout": -10}"#).unwrap();
        assert_eq!(load(&dir).default_timeout, DEFAULT_TIMEOUT_SECS);
    }

    #[test]
    fn save_and_load_roundtrip_and_validation() {
        let dir = tmp_dir("roundtrip");
        assert!(save(&dir, &AppSettings { default_timeout: 0 }).is_err());
        assert!(save(&dir, &AppSettings { default_timeout: -5 }).is_err());
        save(&dir, &AppSettings { default_timeout: 900 }).unwrap();
        assert_eq!(load(&dir), AppSettings { default_timeout: 900 });
    }
}
