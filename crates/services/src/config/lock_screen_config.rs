use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockScreenConfig {
    #[serde(default = "default_lock_timeout", alias = "idle_timeout")]
    pub lock_timeout: u64,
    #[serde(default = "default_monitor_off_timeout")]
    pub monitor_off_timeout: u64,
    #[serde(default = "default_show_media_player")]
    pub show_media_player: bool,
    #[serde(default = "default_show_clock")]
    pub show_clock: bool,
    #[serde(default = "default_time_format")]
    pub time_format: String,
    #[serde(default = "default_date_format")]
    pub date_format: String,
}

impl Default for LockScreenConfig {
    fn default() -> Self {
        Self {
            lock_timeout: default_lock_timeout(),
            monitor_off_timeout: default_monitor_off_timeout(),
            show_media_player: default_show_media_player(),
            show_clock: default_show_clock(),
            time_format: default_time_format(),
            date_format: default_date_format(),
        }
    }
}

pub type LockscreenConfig = LockScreenConfig;

fn default_lock_timeout() -> u64 {
    65
}

fn default_monitor_off_timeout() -> u64 {
    60
}

fn default_show_media_player() -> bool {
    true
}

fn default_show_clock() -> bool {
    true
}

fn default_time_format() -> String {
    "%H:%M".to_string()
}

fn default_date_format() -> String {
    "%A, %B %e, %Y".to_string()
}
