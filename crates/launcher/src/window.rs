use std::fs;
use std::path::PathBuf;

use gpui_adaptive_colors::Color;
use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, Entity, Global, Styled, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, point, px, size,
    transparent_black,
};
use services::AppConfig;

use crate::view::Launcher;

#[derive(Default)]
struct LauncherWindow {
    handle: Option<AnyWindowHandle>,
    launcher: Option<Entity<Launcher>>,
    last_seed: Option<u32>,
}

impl Global for LauncherWindow {}

pub fn init(cx: &mut App) {
    cx.set_global(LauncherWindow {
        handle: None,
        launcher: None,
        last_seed: Some(read_shell_accent_seed()),
    });
}

fn live_handle(cx: &mut App) -> Option<AnyWindowHandle> {
    let handle = cx.global::<LauncherWindow>().handle?;
    if handle.update(cx, |_, _, _| ()).is_ok() {
        Some(handle)
    } else {
        cx.global_mut::<LauncherWindow>().handle = None;
        None
    }
}

pub fn toggle(cx: &mut App) {
    if live_handle(cx).is_some() {
        close(cx);
    } else {
        show(cx);
    }
}

pub fn show(cx: &mut App) {
    cx.defer(|cx| {
        if live_handle(cx).is_some() {
            return;
        }
        let seed = read_shell_accent_seed();
        let dark_mode = AppConfig::load().ui.dark_mode;
        if cx.global::<LauncherWindow>().last_seed != Some(seed) {
            gpui_adaptive_colors::set_source(Color::from_u32(seed), cx);
            cx.global_mut::<LauncherWindow>().last_seed = Some(seed);
        }

        let options = WindowOptions {
            app_id: Some("starshell-launcher".to_string()),
            titlebar: None,
            window_background: WindowBackgroundAppearance::Transparent,
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(0.), px(0.)),
                size: size(px(640.), px(520.)),
            })),
            kind: WindowKind::LayerShell(LayerShellOptions {
                namespace: "starshell-launcher".to_string(),
                layer: Layer::Overlay,
                anchor: Anchor::TOP,
                margin: Some((px(110.), px(0.), px(0.), px(0.))),
                exclusive_zone: Some(px(0.)),
                keyboard_interactivity: KeyboardInteractivity::Exclusive,
                ..Default::default()
            }),
            ..Default::default()
        };

        match cx.open_window(options, move |window, cx| {
            let mode = if dark_mode {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            };
            Theme::change(mode, Some(window), cx);
            let view = shared_launcher(window, cx);
            cx.new(|cx| gpui_kit::base::Root::new(view, window, cx).bg(transparent_black()))
        }) {
            Ok(handle) => {
                services::log_info!("Launcher", "Launcher window opened");
                cx.global_mut::<LauncherWindow>().handle = Some(handle.into());
            }
            Err(error) => {
                services::log_error!("Launcher", "Failed to open the launcher: {error}");
            }
        }
    });
}

pub fn close(cx: &mut App) {
    cx.defer(|cx| {
        if let Some(handle) = cx.global_mut::<LauncherWindow>().handle.take() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    });
}

fn shared_launcher(window: &mut Window, cx: &mut App) -> Entity<Launcher> {
    if let Some(launcher) = cx.global::<LauncherWindow>().launcher.clone() {
        launcher.update(cx, |launcher, cx| launcher.reset(window, cx));
        return launcher;
    }
    let launcher = cx.new(|cx| Launcher::new(window, cx));
    cx.global_mut::<LauncherWindow>().launcher = Some(launcher.clone());
    launcher
}

pub fn read_shell_accent_seed() -> u32 {
    let base = dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("starshell")
        .join("themes");
    for file in ["current.toml", "selected.toml"] {
        let Ok(content) = fs::read_to_string(base.join(file)) else {
            continue;
        };
        let Ok(table) = content.parse::<toml::Table>() else {
            continue;
        };
        if let Some(hex) = table
            .get("accent_color")
            .and_then(|value| value.get("hex"))
            .and_then(|value| value.as_str())
            .map(|value| value.trim_start_matches('#'))
            && let Ok(rgb) = u32::from_str_radix(hex, 16)
        {
            return rgb;
        }
    }
    0x70B8FF
}
