use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LauncherConfig {
    /// Show already-open application windows before app launch entries in search results.
    pub open_windows_first: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_config_defaults_to_false_and_roundtrips() {
        let default_cfg = LauncherConfig::default();
        assert!(!default_cfg.open_windows_first);

        let cfg = LauncherConfig {
            open_windows_first: true,
        };
        let encoded = toml::to_string(&cfg).expect("serialize launcher config");
        let decoded: LauncherConfig = toml::from_str(&encoded).expect("deserialize launcher config");
        assert_eq!(decoded, cfg);
    }
}
