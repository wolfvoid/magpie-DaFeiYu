//! Tolerant settings store, ported from `src/main.cjs` (defaults, field
//! filtering, atomic save, `changeSetting` validation).

use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Window sizes offered by the menu, mirroring `changeSetting('size')`.
pub const SIZES: [u32; 3] = [360, 460, 560];
/// Longest accepted `hiddenQuotas` key, as in `changeSetting`.
const HIDDEN_QUOTA_KEY_LIMIT: usize = 240;
/// Most `hiddenQuotas` entries the Electron main process keeps.
const HIDDEN_QUOTA_COUNT_LIMIT: usize = 500;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub size: u32,
    pub active: bool,
    pub paused: bool,
    pub locked: bool,
    pub follow_tasks: bool,
    pub show_bulbs: bool,
    pub show_quotas: bool,
    pub hidden_quotas: BTreeMap<String, bool>,
    pub x: Option<i32>,
    pub y: Option<i32>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            size: 460,
            active: true,
            paused: false,
            locked: false,
            follow_tasks: true,
            show_bulbs: true,
            show_quotas: true,
            hidden_quotas: BTreeMap::new(),
            x: None,
            y: None,
        }
    }
}

fn directory_in(xdg: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
    let base = xdg
        .filter(|path| !path.as_os_str().is_empty())
        .or_else(|| home.map(|home| home.join(".config")))
        .unwrap_or_else(|| PathBuf::from(".config"));
    base.join("BlueDaFeiYu-Codex")
}

impl Settings {
    /// `$XDG_CONFIG_HOME/BlueDaFeiYu-Codex/settings.json`, defaulting to
    /// `~/.config/BlueDaFeiYu-Codex/settings.json`.
    pub fn path() -> PathBuf {
        directory_in(
            std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
            std::env::var_os("HOME").map(PathBuf::from),
        )
        .join("settings.json")
    }

    /// Same file, rooted in an explicit config directory (used by tests).
    pub fn path_in(config_directory: &Path) -> PathBuf {
        config_directory.join("BlueDaFeiYu-Codex").join("settings.json")
    }

    /// Tolerant load: unusable or missing file keeps the defaults.
    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    pub fn load_from(path: &Path) -> Self {
        std::fs::read_to_string(path).map(|body| Self::parse(&body)).unwrap_or_default()
    }

    /// Field-by-field validation, like the `whenReady` block in `src/main.cjs`.
    pub fn parse(json: &str) -> Self {
        let mut settings = Self::default();
        let Ok(Value::Object(fields)) = serde_json::from_str::<Value>(json) else {
            return settings;
        };
        for key in ["active", "paused", "locked", "followTasks", "showBulbs", "showQuotas"] {
            if let Some(value) = fields.get(key).and_then(Value::as_bool) {
                settings.apply(key, &Value::Bool(value));
            }
        }
        if let Some(hidden) = fields.get("hiddenQuotas") {
            settings.apply("hiddenQuotas", hidden);
        }
        if let Some(size) = fields.get("size") {
            settings.apply("size", size);
        }
        if let Some(x) = fields.get("x").and_then(Value::as_i64) {
            if let Some(y) = fields.get("y").and_then(Value::as_i64) {
                if let (Ok(x), Ok(y)) = (i32::try_from(x), i32::try_from(y)) {
                    settings.set_position(x, y);
                }
            }
        }
        settings
    }

    /// Atomic save (temp file + rename), creating parents as needed.
    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&Self::path())
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let temporary = path.with_extension("json.tmp");
        std::fs::write(&temporary, format!("{}\n", self.to_json()))?;
        std::fs::rename(&temporary, path)
    }

    /// `changeSetting(key, value)` validation; returns whether it was accepted.
    pub fn apply(&mut self, key: &str, value: &Value) -> bool {
        match key {
            "active" | "paused" | "locked" | "followTasks" | "showBulbs" | "showQuotas" => {
                let Value::Bool(flag) = value else { return false };
                match key {
                    "active" => self.active = *flag,
                    "paused" => self.paused = *flag,
                    "locked" => self.locked = *flag,
                    "followTasks" => self.follow_tasks = *flag,
                    "showBulbs" => self.show_bulbs = *flag,
                    _ => self.show_quotas = *flag,
                }
                true
            }
            "size" => {
                let Some(size) = value.as_u64() else { return false };
                let Ok(size) = u32::try_from(size) else { return false };
                if !SIZES.contains(&size) {
                    return false;
                }
                self.size = size;
                true
            }
            "hiddenQuotas" => {
                let Value::Object(entries) = value else { return false };
                self.hidden_quotas = entries
                    .iter()
                    .filter(|(id, hidden)| hidden.as_bool() == Some(true) && id.chars().count() <= HIDDEN_QUOTA_KEY_LIMIT)
                    .take(HIDDEN_QUOTA_COUNT_LIMIT)
                    .map(|(id, _)| (id.clone(), true))
                    .collect();
                true
            }
            _ => false,
        }
    }

    /// camelCase JSON as `pet.mjs` expects it.
    pub fn to_json(&self) -> Value {
        let hidden: Map<String, Value> = self
            .hidden_quotas
            .iter()
            .map(|(id, hidden)| (id.clone(), Value::Bool(*hidden)))
            .collect();
        json!({
            "size": self.size,
            "active": self.active,
            "paused": self.paused,
            "locked": self.locked,
            "followTasks": self.follow_tasks,
            "showBulbs": self.show_bulbs,
            "showQuotas": self.show_quotas,
            "hiddenQuotas": Value::Object(hidden),
            "x": self.x,
            "y": self.y,
        })
    }

    pub fn set_position(&mut self, x: i32, y: i32) {
        self.x = Some(x);
        self.y = Some(y);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_directory() -> PathBuf {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = format!(
            "dafeiyu-settings-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let path = std::env::temp_dir().join(unique);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn defaults_match_the_electron_main_process() {
        let settings = Settings::default();
        assert_eq!(settings.size, 460);
        assert!(settings.active);
        assert!(!settings.paused);
        assert!(!settings.locked);
        assert!(settings.follow_tasks);
        assert!(settings.show_bulbs);
        assert!(settings.show_quotas);
        assert!(settings.hidden_quotas.is_empty());
        assert_eq!(settings.x, None);
        assert_eq!(settings.to_json()["x"], json!(null));
    }

    #[test]
    fn path_uses_xdg_then_home() {
        assert_eq!(
            directory_in(Some(PathBuf::from("/tmp/xdg")), Some(PathBuf::from("/home/u"))).join("settings.json"),
            PathBuf::from("/tmp/xdg/BlueDaFeiYu-Codex/settings.json")
        );
        assert_eq!(
            directory_in(None, Some(PathBuf::from("/home/u"))).join("settings.json"),
            PathBuf::from("/home/u/.config/BlueDaFeiYu-Codex/settings.json")
        );
    }

    #[test]
    fn corrupt_and_partial_files_keep_defaults() {
        assert_eq!(Settings::parse("not json"), Settings::default());
        assert_eq!(Settings::parse("[]"), Settings::default());
        assert_eq!(Settings::parse("{}"), Settings::default());
        let partial = Settings::parse(r#"{"paused": true, "showBulbs": false}"#);
        assert!(partial.paused);
        assert!(!partial.show_bulbs);
        assert_eq!(partial.size, 460);
    }

    #[test]
    fn loading_filters_types_and_ranges() {
        let settings = Settings::parse(
            r#"{"size": 999, "active": "yes", "locked": true, "x": 1.5, "y": 2, "followTasks": false}"#,
        );
        assert_eq!(settings.size, 460);
        assert!(settings.active);
        assert!(settings.locked);
        assert!(!settings.follow_tasks);
        assert_eq!(settings.x, None);
        assert_eq!(settings.y, None);

        for size in SIZES {
            assert_eq!(Settings::parse(&format!(r#"{{"size": {size}}}"#)).size, size);
        }
    }

    #[test]
    fn hidden_quotas_keep_only_true_short_ids() {
        let long_key = "x".repeat(241);
        let body = format!(
            r#"{{"hiddenQuotas": {{"a": true, "b": false, "c": "true", "{long_key}": true}}}}"#
        );
        let settings = Settings::parse(&body);
        assert_eq!(settings.hidden_quotas.len(), 1);
        assert_eq!(settings.hidden_quotas.get("a"), Some(&true));

        let mut many = Map::new();
        for index in 0..600 {
            many.insert(format!("key-{index}"), json!(true));
        }
        let mut settings = Settings::default();
        assert!(settings.apply("hiddenQuotas", &Value::Object(many)));
        assert_eq!(settings.hidden_quotas.len(), HIDDEN_QUOTA_COUNT_LIMIT);
    }

    #[test]
    fn apply_rejects_unknown_keys_and_wrong_types() {
        let mut settings = Settings::default();
        assert!(!settings.apply("nope", &json!(true)));
        assert!(!settings.apply("active", &json!(1)));
        assert!(!settings.apply("size", &json!("460")));
        assert!(!settings.apply("size", &json!(500)));
        assert!(!settings.apply("hiddenQuotas", &json!(["a"])));
        assert!(settings.apply("size", &json!(560)));
        assert_eq!(settings.size, 560);
        assert!(settings.apply("paused", &json!(true)));
        assert!(settings.paused);
    }

    #[test]
    fn saving_is_atomic_and_round_trips() {
        let directory = temp_directory();
        let path = Settings::path_in(&directory);
        let mut settings = Settings::default();
        settings.size = 360;
        settings.paused = true;
        settings.set_position(12, 34);
        settings.hidden_quotas.insert("acct|window".to_string(), true);
        settings.save_to(&path).unwrap();

        assert!(path.exists());
        assert!(!path.with_extension("json.tmp").exists());
        let reloaded = Settings::load_from(&path);
        assert_eq!(reloaded, settings);
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn to_json_uses_camel_case_keys() {
        let value = Settings::default().to_json();
        for key in ["followTasks", "showBulbs", "showQuotas", "hiddenQuotas", "size", "active", "paused", "locked"] {
            assert!(value.get(key).is_some(), "missing {key}");
        }
        assert!(value.get("follow_tasks").is_none());
    }

    #[test]
    fn missing_file_loads_defaults() {
        let directory = temp_directory();
        let path = Settings::path_in(&directory).join("missing.json");
        assert_eq!(Settings::load_from(&path), Settings::default());
        std::fs::remove_dir_all(&directory).ok();
    }
}
