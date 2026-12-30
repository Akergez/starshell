use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ClipboardPosition {
    #[default]
    Top,
    Center,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ClipboardConfig {
    /// Automatically paste the selected clipboard item into the previously
    /// focused window (Windows 10/11 Win+V style). When false, selecting an
    /// item only copies it to the clipboard.
    pub auto_paste: bool,
    /// Where to place the clipboard overlay on screen (`top` or `center`).
    pub position: ClipboardPosition,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_config_defaults_preserve_existing_behavior() {
        let cfg = ClipboardConfig::default();
        assert!(!cfg.auto_paste);
        assert_eq!(cfg.position, ClipboardPosition::Top);
    }

    #[test]
    fn clipboard_config_roundtrips_toml() {
        let cfg = ClipboardConfig {
            auto_paste: true,
            position: ClipboardPosition::Center,
        };
        let encoded = toml::to_string(&cfg).expect("serialize clipboard config");
        let decoded: ClipboardConfig =
            toml::from_str(&encoded).expect("deserialize clipboard config");
        assert_eq!(decoded, cfg);
    }
}
