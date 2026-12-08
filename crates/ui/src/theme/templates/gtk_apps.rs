use crate::theme::templates::AppTheme;
use crate::theme::{Theme, ThemeMode};
use gpui::Hsla;
use std::fs;
use std::process::Command;

pub struct GtkApps;

fn gnome_accent_name(accent: Hsla) -> &'static str {
    if accent.saturation < 0.15 {
        return "slate";
    }
    let hue = accent.hue.into_positive_degrees();
    match hue {
        h if !(15.0..345.0).contains(&h) => "red",
        h if h < 42.0 => "orange",
        h if h < 72.0 => "yellow",
        h if h < 155.0 => "green",
        h if h < 195.0 => "teal",
        h if h < 245.0 => "blue",
        h if h < 305.0 => "purple",
        _ => "pink",
    }
}

impl GtkApps {
    fn refresh_gtk_theme(gtk_theme_name: &str, is_dark: bool) {
        let intermediate_theme = if is_dark { "Adwaita-dark" } else { "Adwaita" };
        for name in [intermediate_theme, gtk_theme_name] {
            let _ = Command::new("gsettings")
                .args(["set", "org.gnome.desktop.interface", "gtk-theme", name])
                .status();
        }
    }
}

impl AppTheme for GtkApps {
    fn apply_current_theme(&self, theme: &Theme) {
        let is_dark = matches!(theme.mode, ThemeMode::Dark);
        let color_scheme = if is_dark {
            "prefer-dark"
        } else {
            "prefer-light"
        };
        let gtk_theme_name = if is_dark { "adw-gtk3-dark" } else { "adw-gtk3" };
        let prefer_dark_val = if is_dark { "1" } else { "0" };

        let bg = &theme.background_color.hex;
        let bg_alt = &theme.background_color_alt.hex;
        let fg = &theme.foreground_color.hex;
        let accent = &theme.accent_color.hex;

        let accent_name = gnome_accent_name(theme.accent());

        let _ = Command::new("gsettings")
            .args([
                "set",
                "org.gnome.desktop.interface",
                "color-scheme",
                color_scheme,
            ])
            .status();

        let _ = Command::new("gsettings")
            .args([
                "set",
                "org.gnome.desktop.interface",
                "accent-color",
                accent_name,
            ])
            .status();

        let _ = Command::new("gsettings")
            .args([
                "set",
                "org.gnome.desktop.interface",
                "gtk-theme",
                gtk_theme_name,
            ])
            .status();

        let _ = Command::new("dconf")
            .args([
                "write",
                "/org/gnome/desktop/interface/color-scheme",
                &format!("'{color_scheme}'"),
            ])
            .status();

        let _ = Command::new("dconf")
            .args([
                "write",
                "/org/gnome/desktop/interface/accent-color",
                &format!("'{accent_name}'"),
            ])
            .status();

        let _ = Command::new("dconf")
            .args([
                "write",
                "/org/gnome/desktop/interface/gtk-theme",
                &format!("'{gtk_theme_name}'"),
            ])
            .status();

        if let Some(config_dir) = dirs::config_dir() {
            // GTK 3 settings.ini
            let ini_gtk3 = format!(
                "[Settings]\ngtk-theme-name={gtk_theme_name}\ngtk-application-prefer-dark-theme={prefer_dark_val}\n"
            );

            // GTK 4 settings.ini (Omit deprecation keys to prevent Libadwaita warnings)
            let ini_gtk4 = format!("[Settings]\ngtk-theme-name={gtk_theme_name}\n");

            let gtk_css = format!(
                r#"@define-color theme_bg_color {bg};
@define-color theme_fg_color {fg};
@define-color theme_text_color {fg};
@define-color theme_selected_bg_color {accent};
@define-color theme_selected_fg_color {bg};
@define-color accent_color {accent};
@define-color accent_bg_color {accent};
@define-color accent_fg_color {bg};
@define-color window_bg_color {bg};
@define-color window_fg_color {fg};
@define-color view_bg_color {bg};
@define-color view_fg_color {fg};
@define-color headerbar_bg_color {bg};
@define-color headerbar_fg_color {fg};
@define-color card_bg_color {bg_alt};
@define-color card_fg_color {fg};
@define-color dialog_bg_color {bg};
@define-color dialog_fg_color {fg};
@define-color popover_bg_color {bg_alt};
@define-color popover_fg_color {fg};
@define-color sidebar_bg_color {bg};
@define-color sidebar_fg_color {fg};
"#
            );

            let dir_gtk3 = config_dir.join("gtk-3.0");
            let _ = fs::create_dir_all(&dir_gtk3);
            let _ = fs::write(dir_gtk3.join("settings.ini"), &ini_gtk3);
            let _ = fs::write(dir_gtk3.join("gtk.css"), &gtk_css);

            let dir_gtk4 = config_dir.join("gtk-4.0");
            let _ = fs::create_dir_all(&dir_gtk4);
            let _ = fs::write(dir_gtk4.join("settings.ini"), &ini_gtk4);
            let _ = fs::write(dir_gtk4.join("gtk.css"), &gtk_css);

            if let Some(data_dir) = dirs::data_local_dir() {
                let nwg_gsettings_file = data_dir.join("nwg-look").join("gsettings");
                if nwg_gsettings_file.exists()
                    && let Ok(content) = fs::read_to_string(&nwg_gsettings_file)
                {
                    let mut updated_lines = Vec::new();

                    for line in content.lines() {
                        if line.starts_with("gtk-theme=") {
                            updated_lines.push(format!("gtk-theme={gtk_theme_name}"));
                        } else if line.starts_with("color-scheme=") {
                            let nwg_scheme = if is_dark { "dark" } else { "light" };

                            updated_lines.push(format!("color-scheme={nwg_scheme}"));
                        } else {
                            updated_lines.push(line.to_string());
                        }
                    }

                    let _ = fs::write(&nwg_gsettings_file, updated_lines.join("\n"));
                }
            }
        }
        self.reload_apps();
        Self::refresh_gtk_theme(gtk_theme_name, is_dark);
    }

    fn reload_apps(&self) {
        let _ = Command::new("systemctl")
            .args(["--user", "restart", "xdg-desktop-portal"])
            .status();

        let _ = Command::new("systemctl")
            .args(["--user", "restart", "xdg-desktop-portal-gtk"])
            .status();

        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
            let _ = Command::new("systemctl")
                .args(["--user", "restart", "xdg-desktop-portal-hyprland"])
                .status();
        }

        let _ = Command::new("nwg-look").arg("-a").status();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::parse_hex_to_hsla;

    #[test]
    fn maps_accent_hex_to_gnome_accent_names() {
        assert_eq!(gnome_accent_name(parse_hex_to_hsla("#FF7070")), "red");
        assert_eq!(gnome_accent_name(parse_hex_to_hsla("#70B8FF")), "blue");
        assert_eq!(gnome_accent_name(parse_hex_to_hsla("#5AD6A0")), "green");
        assert_eq!(gnome_accent_name(parse_hex_to_hsla("#4CC9C0")), "teal");
        assert_eq!(gnome_accent_name(parse_hex_to_hsla("#F5B567")), "orange");
        assert_eq!(gnome_accent_name(parse_hex_to_hsla("#E8D44D")), "yellow");
        assert_eq!(gnome_accent_name(parse_hex_to_hsla("#9E8CFC")), "purple");
        assert_eq!(gnome_accent_name(parse_hex_to_hsla("#F27999")), "pink");
        assert_eq!(gnome_accent_name(parse_hex_to_hsla("#888888")), "slate");
    }
}
