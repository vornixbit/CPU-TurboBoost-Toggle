use std::path::PathBuf;

use crate::hotkeys;
use crate::json::{self, Json};
use crate::safe_file;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    pub mods: u32,
    pub vk: u32,
}

impl Default for Hotkey {
    fn default() -> Self {
        Self {
            mods: hotkeys::MOD_CONTROL | hotkeys::MOD_ALT,
            vk: 0x42,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TemperatureUnit {
    #[default]
    Celsius,
    Fahrenheit,
}

impl TemperatureUnit {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Celsius => "c",
            Self::Fahrenheit => "f",
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Self::Celsius => "C",
            Self::Fahrenheit => "F",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "c" | "celsius" => Some(Self::Celsius),
            "f" | "fahrenheit" => Some(Self::Fahrenheit),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub lang: String,
    pub hotkey: Hotkey,
    pub hotkey_enabled: bool,
    pub restore_on_exit: bool,
    pub notifications: bool,
    pub auto_update: bool,
    pub show_temperature: bool,
    pub temperature_unit: TemperatureUnit,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            lang: String::new(),
            hotkey: Hotkey::default(),
            hotkey_enabled: true,
            restore_on_exit: false,
            notifications: true,
            auto_update: true,
            show_temperature: false,
            temperature_unit: TemperatureUnit::Celsius,
        }
    }
}

pub fn settings_path() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("TurboToggle")
        .join("settings.json")
}

pub fn load() -> AppConfig {
    let path = settings_path();
    let Some(text) = safe_file::read_text(&path) else {
        if let Some(config) = recover_tmp(&path) {
            return config;
        }
        return AppConfig::default();
    };
    match parse(&text) {
        Some(config) => {
            cleanup_stale_tmps(&path);
            config
        }
        None => {
            crate::log::error(format!(
                "invalid configuration at {}; preserving the corrupt file",
                path.display()
            ));
            preserve_corrupt(&path);
            if let Some(config) = recover_tmp(&path) {
                return config;
            }
            AppConfig::default()
        }
    }
}

pub fn save(config: &AppConfig) -> bool {
    let ok = safe_file::write_atomic(&settings_path(), serialize(config).as_bytes());
    if !ok {
        crate::log::error("failed to save the configuration");
    }
    ok
}

fn serialize(config: &AppConfig) -> String {
    Json::Object(vec![
        ("schema".to_owned(), Json::Number(1.0)),
        ("lang".to_owned(), Json::String(config.lang.clone())),
        (
            "hotkey".to_owned(),
            Json::Object(vec![
                ("mods".to_owned(), Json::Number(config.hotkey.mods as f64)),
                ("vk".to_owned(), Json::Number(config.hotkey.vk as f64)),
            ]),
        ),
        (
            "hotkey_enabled".to_owned(),
            Json::Bool(config.hotkey_enabled),
        ),
        (
            "restore_on_exit".to_owned(),
            Json::Bool(config.restore_on_exit),
        ),
        ("notifications".to_owned(), Json::Bool(config.notifications)),
        ("auto_update".to_owned(), Json::Bool(config.auto_update)),
        (
            "show_temperature".to_owned(),
            Json::Bool(config.show_temperature),
        ),
        (
            "temperature_unit".to_owned(),
            Json::String(config.temperature_unit.as_str().to_owned()),
        ),
    ])
    .to_json_string()
}

pub fn parse(text: &str) -> Option<AppConfig> {
    let value = json::parse(text)?;
    if !matches!(value, Json::Object(_)) {
        return None;
    }
    if let Some(schema) = value.get("schema").and_then(Json::as_u32) {
        if schema != 1 {
            return None;
        }
    }
    let mut config = AppConfig::default();
    if let Some(lang) = value.get("lang").and_then(Json::as_str) {
        config.lang = lang.to_owned();
    }
    if let Some(hotkey) = value.get("hotkey") {
        let mods = hotkey.get("mods").and_then(Json::as_u32);
        let vk = hotkey.get("vk").and_then(Json::as_u32);
        if let (Some(mods), Some(vk)) = (mods, vk) {
            if hotkeys::is_supported_combo(mods, vk) {
                config.hotkey = Hotkey { mods, vk };
            }
        }
    }
    if let Some(value) = value.get("hotkey_enabled").and_then(Json::as_boolish) {
        config.hotkey_enabled = value;
    }
    if let Some(value) = value.get("restore_on_exit").and_then(Json::as_boolish) {
        config.restore_on_exit = value;
    }
    if let Some(value) = value.get("notifications").and_then(Json::as_boolish) {
        config.notifications = value;
    }
    if let Some(value) = value.get("auto_update").and_then(Json::as_boolish) {
        config.auto_update = value;
    }
    if let Some(value) = value.get("show_temperature").and_then(Json::as_boolish) {
        config.show_temperature = value;
    }
    if let Some(value) = value.get("temperature_unit").and_then(Json::as_str) {
        if let Some(unit) = TemperatureUnit::parse(value) {
            config.temperature_unit = unit;
        }
    }
    Some(config)
}

fn cleanup_stale_tmps(path: &std::path::Path) {
    let Some(parent) = path.parent() else {
        return;
    };
    let Some(name) = path.file_name() else {
        return;
    };
    let prefix = format!("{}.", name.to_string_lossy());
    let Ok(entries) = std::fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        if !file_name.starts_with(&prefix) || !file_name.ends_with(".tmp") {
            continue;
        }
        if entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > std::time::Duration::from_secs(15 * 60))
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn recover_tmp(path: &std::path::Path) -> Option<AppConfig> {
    let parent = path.parent()?;
    let prefix = format!("{}.", path.file_name()?.to_string_lossy());
    let mut candidates: Vec<(std::time::SystemTime, std::path::PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(parent).ok()?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(&prefix) || !name.ends_with(".tmp") {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        candidates.push((modified, entry.path()));
    }
    candidates.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    for (modified, candidate) in candidates {
        if modified
            .elapsed()
            .map(|age| age > std::time::Duration::from_secs(30))
            .unwrap_or(false)
        {
            let _ = std::fs::remove_file(&candidate);
            continue;
        }
        let Some(text) = safe_file::read_text(&candidate) else {
            continue;
        };
        let Some(config) = parse(&text) else {
            continue;
        };
        if !path.exists() {
            let _ = std::fs::rename(&candidate, path);
        }
        return Some(config);
    }
    None
}

fn preserve_corrupt(path: &std::path::Path) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let name = path
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings.json".to_owned());
    let target = path.with_file_name(format!("{name}.corrupt-{stamp}-{}", std::process::id()));
    if std::fs::rename(path, &target).is_err() {
        crate::log::error(format!(
            "failed to preserve the corrupt configuration at {}",
            path.display()
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_new_schema() {
        let config = parse(
            r#"{"schema":1,"lang":"ru","hotkey":{"mods":3,"vk":66},"hotkey_enabled":false,"restore_on_exit":true,"notifications":false,"auto_update":true,"show_temperature":true,"temperature_unit":"f"}"#,
        )
        .unwrap();
        assert_eq!(config.lang, "ru");
        assert_eq!(config.hotkey, Hotkey { mods: 3, vk: 66 });
        assert!(!config.hotkey_enabled);
        assert!(config.restore_on_exit);
        assert!(!config.notifications);
        assert!(config.auto_update);
        assert!(config.show_temperature);
        assert_eq!(config.temperature_unit, TemperatureUnit::Fahrenheit);
    }

    #[test]
    fn legacy_config_uses_temperature_defaults() {
        let config = parse(r#"{"schema":1,"lang":"en"}"#).unwrap();
        assert!(!config.show_temperature);
        assert_eq!(config.temperature_unit, TemperatureUnit::Celsius);
    }

    #[test]
    fn invalid_temperature_unit_falls_back_to_celsius() {
        let config = parse(r#"{"temperature_unit":"kelvin"}"#).unwrap();
        assert_eq!(config.temperature_unit, TemperatureUnit::Celsius);
    }

    #[test]
    fn serialized_config_round_trips_temperature_fields() {
        let mut config = AppConfig::default();
        config.show_temperature = true;
        config.temperature_unit = TemperatureUnit::Fahrenheit;
        let parsed = parse(&serialize(&config)).unwrap();
        assert!(parsed.show_temperature);
        assert_eq!(parsed.temperature_unit, TemperatureUnit::Fahrenheit);
    }

    #[test]
    fn rejects_invalid_hotkeys_and_bad_documents() {
        let config = parse(r#"{"hotkey":{"mods":8,"vk":66}}"#).unwrap();
        assert_eq!(config.hotkey, Hotkey::default());
        assert!(parse("not json").is_none());
        assert!(parse("[]").is_none());
        assert!(parse("").is_none());
    }

    #[test]
    fn recovers_newest_temporary_configuration() {
        let dir = std::env::temp_dir().join(format!("tt-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let destination = dir.join("settings.json");
        let candidate = dir.join("settings.json.123.456.tmp");
        std::fs::write(
            &candidate,
            r#"{"schema":1,"lang":"uk","hotkey":{"mods":3,"vk":75}}"#,
        )
        .unwrap();
        let config = recover_tmp(&destination).unwrap();
        assert_eq!(config.lang, "uk");
        assert_eq!(config.hotkey.vk, 75);
        assert!(destination.is_file());
        assert!(!candidate.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_unknown_schema() {
        assert!(parse(r#"{"schema":2,"lang":"en"}"#).is_none());
        assert!(parse(r#"{"schema":1,"lang":"en"}"#).is_some());
    }

    #[test]
    fn accepts_boolish_values() {
        let config = parse(r#"{"notifications":0,"auto_update":"false"}"#).unwrap();
        assert!(!config.notifications);
        assert!(!config.auto_update);
    }
}
