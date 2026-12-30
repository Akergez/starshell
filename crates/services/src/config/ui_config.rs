use serde::{Deserialize, Serialize};

pub const MIN_PANEL_SCALE: f32 = 0.7;
pub const MAX_PANEL_SCALE: f32 = 1.25;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UIConfig {
    pub dynamic_colors: bool,
    pub dark_mode: bool,
    pub clock_24_hour: bool,
    pub reduce_motion: bool,
    pub panel_scale: f32,
}

pub type UiConfig = UIConfig;

impl Default for UIConfig {
    fn default() -> Self {
        Self {
            dynamic_colors: false,
            dark_mode: true,
            clock_24_hour: true,
            reduce_motion: false,
            panel_scale: 1.0,
        }
    }
}

impl UIConfig {
    pub fn clock_format(&self) -> &'static str {
        if self.clock_24_hour {
            "%H:%M"
        } else {
            "%I:%M %p"
        }
    }

    pub fn clamped_panel_scale(&self) -> f32 {
        if self.panel_scale.is_finite() {
            self.panel_scale.clamp(MIN_PANEL_SCALE, MAX_PANEL_SCALE)
        } else {
            1.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_island_keys_are_ignored() {
        let config: UIConfig =
            toml::from_str("use_new_capsule = false\ncapsule_round = 12.0\ndark_mode = false")
                .expect("legacy config");
        assert!(!config.dark_mode);
        assert!(!config.reduce_motion);
        assert_eq!(config.clock_format(), "%H:%M");
    }

    #[test]
    fn appearance_preferences_survive_serialization() {
        let config = UIConfig {
            dynamic_colors: true,
            dark_mode: false,
            clock_24_hour: false,
            reduce_motion: true,
            panel_scale: 0.8,
        };
        let encoded = toml::to_string(&config).expect("serialize config");
        let decoded: UIConfig = toml::from_str(&encoded).expect("deserialize config");
        assert_eq!(decoded, config);
        assert_eq!(decoded.clock_format(), "%I:%M %p");
        assert!((decoded.clamped_panel_scale() - 0.8).abs() < f32::EPSILON);
    }

    #[test]
    fn panel_scale_clamps_out_of_range_and_non_finite_values() {
        let low = UIConfig {
            panel_scale: 0.2,
            ..Default::default()
        };
        assert_eq!(low.clamped_panel_scale(), MIN_PANEL_SCALE);

        let high = UIConfig {
            panel_scale: 3.0,
            ..Default::default()
        };
        assert_eq!(high.clamped_panel_scale(), MAX_PANEL_SCALE);

        let nan = UIConfig {
            panel_scale: f32::NAN,
            ..Default::default()
        };
        assert_eq!(nan.clamped_panel_scale(), 1.0);
    }
}
