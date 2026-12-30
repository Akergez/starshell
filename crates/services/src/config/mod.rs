pub mod bar_config;
pub mod clipboard_config;
pub mod defaults;
pub mod launcher_config;
pub mod lock_screen_config;
pub mod mpris_config;
pub mod record_config;
pub mod ui_config;

pub use bar_config::{BarConfig, BarEdge, BarLayout, BarMode, BarModule};
pub use clipboard_config::{ClipboardConfig, ClipboardPosition};
pub use defaults::Defaults;
pub use launcher_config::LauncherConfig;
pub use lock_screen_config::{LockScreenConfig, LockscreenConfig};
pub use mpris_config::MprisConfig;
pub use record_config::RecordConfig;
pub use ui_config::{UIConfig, UiConfig};

use arc_swap::ArcSwap;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::broadcast;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    #[serde(alias = "lock_screen")]
    pub lockscreen: LockScreenConfig,

    #[serde(default)]
    pub defaults: Defaults,

    #[serde(default)]
    pub ui: UIConfig,

    #[serde(default)]
    #[serde(alias = "music")]
    pub mpris: MprisConfig,

    #[serde(default)]
    pub record: RecordConfig,

    #[serde(default)]
    pub bar: BarConfig,

    #[serde(default)]
    pub launcher: LauncherConfig,

    #[serde(default)]
    pub clipboard: ClipboardConfig,
}

impl AppConfig {
    pub fn load() -> Self {
        let config_path = Self::get_config_path();
        match fs::read_to_string(&config_path) {
            Ok(content) => match Self::parse(&content) {
                Ok(cfg) => cfg,
                Err(error) => {
                    eprintln!("Invalid config {}: {error}", config_path.display());
                    AppConfig::default()
                }
            },
            Err(_) => {
                let default_cfg = AppConfig::default();
                let _ = Self::save(&default_cfg);
                default_cfg
            }
        }
    }

    pub fn save(cfg: &AppConfig) -> std::io::Result<()> {
        let config_path = Self::get_config_path();
        if let Some(parent) = config_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let existing = fs::read_to_string(&config_path)
            .ok()
            .and_then(|content| content.parse::<toml::Table>().ok())
            .unwrap_or_default();
        let content = Self::merged_content(existing, cfg)?;
        fs::write(config_path, content)
    }

    pub fn get_config_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("~/.config"))
            .join("starshell")
            .join("config.toml")
    }

    fn merged_content(mut existing: toml::Table, cfg: &AppConfig) -> std::io::Result<String> {
        normalize_lockscreen(&mut existing);
        let current = toml::Table::try_from(cfg).map_err(std::io::Error::other)?;
        merge_tables(&mut existing, current);
        toml::to_string_pretty(&existing).map_err(std::io::Error::other)
    }

    fn parse(content: &str) -> Result<Self, toml::de::Error> {
        let mut table = toml::from_str::<toml::Table>(content)?;
        normalize_lockscreen(&mut table);
        table.try_into()
    }
}

fn normalize_lockscreen(config: &mut toml::Table) {
    if let Some(legacy) = config.remove("lock_screen") {
        let current = config.remove("lockscreen");
        config.insert("lockscreen".into(), legacy);
        if let Some(current) = current {
            let mut section = toml::Table::new();
            section.insert("lockscreen".into(), current);
            merge_tables(config, section);
        }
    }
    if let Some(toml::Value::Table(lockscreen)) = config.get_mut("lockscreen")
        && let Some(previous) = lockscreen.remove("idle_timeout")
    {
        lockscreen.entry("lock_timeout").or_insert(previous);
    }
}

fn merge_tables(target: &mut toml::Table, source: toml::Table) {
    for (key, value) in source {
        match (target.get_mut(&key), value) {
            (Some(toml::Value::Table(target_table)), toml::Value::Table(source_table)) => {
                merge_tables(target_table, source_table);
            }
            (_, value) => {
                target.insert(key, value);
            }
        }
    }
}

#[derive(Clone)]
pub struct ConfigService {
    config: Arc<ArcSwap<AppConfig>>,
    tx: broadcast::Sender<Arc<AppConfig>>,
}

impl Default for ConfigService {
    fn default() -> Self {
        Self::new()
    }
}

impl ConfigService {
    pub fn new() -> Self {
        let loaded = AppConfig::load();
        let (tx, _) = broadcast::channel(16);
        Self {
            config: Arc::new(ArcSwap::from_pointee(loaded)),
            tx,
        }
    }

    pub fn get(&self) -> Arc<AppConfig> {
        self.config.load_full()
    }

    pub fn set(&self, new_config: AppConfig) -> std::io::Result<()> {
        AppConfig::save(&new_config)?;
        let arc_config = Arc::new(new_config);
        self.config.store(arc_config.clone());
        let _ = self.tx.send(arc_config);
        Ok(())
    }

    pub fn update<F>(&self, f: F) -> std::io::Result<()>
    where
        F: FnOnce(&mut AppConfig),
    {
        let mut current = (**self.config.load()).clone();
        f(&mut current);
        AppConfig::save(&current)?;
        let arc_config = Arc::new(current);
        self.config.store(arc_config.clone());
        let _ = self.tx.send(arc_config);
        Ok(())
    }

    pub fn reload(&self) -> std::io::Result<()> {
        let content = fs::read_to_string(AppConfig::get_config_path())?;
        let reloaded = AppConfig::parse(&content)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        let arc_config = Arc::new(reloaded);
        self.config.store(arc_config.clone());
        let _ = self.tx.send(arc_config);
        Ok(())
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<AppConfig>> {
        self.tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_timers_default_to_independent_delays() {
        let config = AppConfig::parse("[lockscreen]\n").expect("lockscreen config");
        assert_eq!(
            (
                config.lockscreen.lock_timeout,
                config.lockscreen.monitor_off_timeout
            ),
            (65, 60)
        );
    }

    #[test]
    fn saving_migrates_the_legacy_lock_timeout_and_keeps_monitor_off_disabled() {
        let content = "[lock_screen]\nidle_timeout = 900\nmonitor_off_timeout = 0\n";
        let loaded = AppConfig::parse(content).expect("legacy lockscreen config");
        let saved = AppConfig::merged_content(content.parse().expect("legacy table"), &loaded)
            .expect("saved config");
        let saved: toml::Table = saved.parse().expect("saved TOML table");
        assert_eq!(saved["lockscreen"]["lock_timeout"].as_integer(), Some(900));
        assert_eq!(
            saved["lockscreen"]["monitor_off_timeout"].as_integer(),
            Some(0)
        );
        assert!(saved["lockscreen"].get("idle_timeout").is_none());
        assert!(saved.get("lock_screen").is_none());
    }

    #[test]
    fn explicit_lock_timeout_overrides_the_legacy_timeout() {
        let config = AppConfig::parse("[lockscreen]\nidle_timeout = 900\nlock_timeout = 0\n")
            .expect("lockscreen config");
        assert_eq!(
            (
                config.lockscreen.lock_timeout,
                config.lockscreen.monitor_off_timeout
            ),
            (0, 60)
        );
    }

    #[test]
    fn saving_preserves_keys_owned_by_other_tools() {
        let existing: toml::Table =
            "[bar]\nsize = 30.0\n[osd]\nposition = 'right'\n[ui]\nforeign = 1\n"
                .parse()
                .expect("existing config");
        let content =
            AppConfig::merged_content(existing, &AppConfig::default()).expect("merged config");
        let merged: toml::Table = content.parse().expect("merged table");
        assert_eq!(merged["osd"]["position"].as_str(), Some("right"));
        assert_eq!(merged["ui"]["foreign"].as_integer(), Some(1));
        assert!(merged["ui"].get("dark_mode").is_some());
    }
}
