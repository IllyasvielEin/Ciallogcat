use std::env;
use std::fs;
use std::io;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::i18n::Language;
use ciallogcat::{filter::FilterSpec, model::LogBuffer};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedFilter {
    pub name: String,
    #[serde(flatten)]
    pub filter: FilterSpec,
}

const APP_DIR: &str = if cfg!(windows) {
    "Ciallogcat"
} else {
    "ciallogcat"
};
const CONFIG_FILE: &str = "config.json";

/// Window theme. Absent in configs written before the settings panel; those
/// keep their legacy `dark` choice (see [`AppConfig::theme_choice`]).
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    System,
    Dark,
    Light,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct AppConfig {
    #[serde(flatten)]
    pub filter: FilterSpec,
    pub adb_path: String,
    pub dark: bool,
    pub theme: Option<ThemeChoice>,
    /// `None` only for configs written before the setting existed.
    pub language: Option<Language>,
    pub row_height: f32,
    pub show_details: bool,
    pub saved_filters: Vec<SavedFilter>,
    pub filter_history: Vec<String>,
    pub memory_limit_mib: usize,
    pub buffers: Vec<LogBuffer>,
    pub capture_scope: ciallogcat::capture_scope::CaptureScope,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            filter: FilterSpec::default(),
            adb_path: String::new(),
            dark: true,
            theme: None,
            language: None,
            row_height: 25.0,
            show_details: true,
            saved_filters: Vec::new(),
            filter_history: Vec::new(),
            memory_limit_mib: 300,
            buffers: LogBuffer::defaults(),
            capture_scope: ciallogcat::capture_scope::CaptureScope::default(),
        }
    }
}

impl AppConfig {
    pub fn adb(&self) -> Option<PathBuf> {
        if self.adb_path.is_empty() {
            ciallogcat::adb::find_adb()
        } else {
            Some(PathBuf::from(&self.adb_path))
        }
    }

    pub fn theme_choice(&self) -> ThemeChoice {
        self.theme.unwrap_or(if self.dark {
            ThemeChoice::Dark
        } else {
            ThemeChoice::Light
        })
    }

    pub fn language(&self) -> Language {
        self.language.unwrap_or_else(Language::legacy)
    }

    pub fn load() -> Self {
        Self::load_from(config_path())
    }

    fn load_from(path: Option<PathBuf>) -> Self {
        // A first run (no settings file yet) starts in English.
        let Some(contents) = path.and_then(|p| fs::read_to_string(p).ok()) else {
            return Self {
                language: Some(Language::En),
                ..Default::default()
            };
        };
        let mut config: Self = serde_json::from_str(&contents)
            .or_else(|_| {
                use serde_json::{Map, Value};

                // Retry independent preferences against the same schema (including
                // flattened filters) so saving won't reset unrelated settings.
                let mut fields: Map<String, Value> = serde_json::from_str(&contents)?;
                let prefer_regex = |filter: &mut Map<String, Value>| {
                    if filter.contains_key("regex") {
                        filter.remove("use_regex");
                    }
                };
                if let Some(Value::Array(filters)) = fields.get_mut("saved_filters") {
                    for filter in filters.iter_mut().filter_map(Value::as_object_mut) {
                        prefer_regex(filter);
                    }
                }
                fields.retain(|key, value| {
                    serde_json::from_value::<Self>(serde_json::json!({key: value})).is_ok()
                });
                prefer_regex(&mut fields);
                serde_json::from_value(fields.into())
            })
            .unwrap_or_default();
        // An existing file without the field predates the language setting.
        config.language.get_or_insert_with(Language::legacy);
        config.row_height = config.row_height.clamp(21.0, 34.0);
        config.memory_limit_mib = config.memory_limit_mib.clamp(16, 4096);
        LogBuffer::normalize(&mut config.buffers);
        config
    }

    pub fn save(&self) -> io::Result<()> {
        let path = config_path().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "no user configuration directory")
        })?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, serde_json::to_vec_pretty(self)?)
    }
}

pub fn config_path() -> Option<PathBuf> {
    if let Some(path) = env::var_os("CIALLOGCAT_CONFIG_DIR") {
        return Some(PathBuf::from(path).join(CONFIG_FILE));
    }

    #[cfg(windows)]
    let base = env::var_os("APPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(env::var_os("HOME")?).join(".config")));
    Some(base?.join(APP_DIR).join(CONFIG_FILE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trip_keeps_saved_filters() {
        let mut config = AppConfig {
            filter_history: vec!["timeout|失败".to_owned(), " error ".to_owned()],
            memory_limit_mib: 128,
            buffers: vec![LogBuffer::Events, LogBuffer::Crash],
            ..Default::default()
        };
        config.saved_filters.push(SavedFilter {
            name: "Network".to_owned(),
            filter: FilterSpec {
                package: "com.example.app".to_owned(),
                tag_include: "Network".to_owned(),
                tag_exclude: "Noise".to_owned(),
                min_level: crate::model::Level::Debug,
                query: "timeout|failed".to_owned(),
                regex: true,
                case_sensitive: false,
            },
        });

        let encoded = serde_json::to_string(&config).unwrap();
        let decoded: AppConfig = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.saved_filters, config.saved_filters);
        assert_eq!(decoded.filter_history, config.filter_history);
        assert_eq!(decoded.memory_limit_mib, 128);
        assert_eq!(decoded.buffers, config.buffers);
    }

    #[test]
    fn partial_preferences_use_defaults_for_unspecified_settings() {
        let config: AppConfig = serde_json::from_str(r#"{"dark":false,"use_regex":true}"#).unwrap();
        assert!(config.filter.regex);
        assert_eq!(config.memory_limit_mib, 300);
        assert!(config.filter_history.is_empty());
        assert_eq!(config.buffers, LogBuffer::defaults());
        assert!(config.filter.tag_include.is_empty() && config.filter.tag_exclude.is_empty());
        let filter: SavedFilter = serde_json::from_str(r#"{"name":"partial","package":"","min_level":"Info","query":"","regex":false,"case_sensitive":false}"#).unwrap();
        assert!(filter.filter.tag_include.is_empty() && filter.filter.tag_exclude.is_empty());
    }

    #[test]
    fn first_run_is_english_and_upgraded_configs_keep_chinese() {
        let dir = std::env::temp_dir().join(format!("ciallogcat-lang-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(CONFIG_FILE);
        let _ = fs::remove_file(&path);
        assert_eq!(
            AppConfig::load_from(Some(path.clone())).language(),
            Language::En
        );
        assert_eq!(AppConfig::load_from(None).language(), Language::En);
        fs::write(&path, r#"{"dark":false}"#).unwrap();
        assert_eq!(
            AppConfig::load_from(Some(path.clone())).language(),
            Language::ZhCn
        );
        fs::write(&path, r#"{"language":"en"}"#).unwrap();
        assert_eq!(
            AppConfig::load_from(Some(path.clone())).language(),
            Language::En
        );
        fs::write(&path, r#"{"language":"zh-CN"}"#).unwrap();
        assert_eq!(
            AppConfig::load_from(Some(path.clone())).language(),
            Language::ZhCn
        );
        let saved = AppConfig {
            language: Some(Language::En),
            ..AppConfig::default()
        };
        let json = serde_json::to_string(&saved).unwrap();
        assert!(json.contains(r#""language":"en""#), "{json}");
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
#[path = "../tests/support/config_integration.rs"]
mod integration_tests;
