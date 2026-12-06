use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, Global, LinuxWindowBackground, WindowBounds, WindowHandle, WindowKind,
    WindowOptions,
    layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions},
    px,
};
use services::DisplayFailures;
use ui::theme::Theme;

use crate::settings::Settings;

// A window whose surface never presents a frame stays invisible while still
// counting as open, so it is closed and the next request opens a fresh one.
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(3);
const DISPLAY_RETRY_AFTER: Duration = Duration::from_secs(5);

#[derive(Default)]
struct SettingsDisplays {
    failures: DisplayFailures,
    generation: u64,
}

impl Global for SettingsDisplays {}

pub struct SettingsPanel;

impl SettingsPanel {
    fn window(cx: &App) -> Option<WindowHandle<Settings>> {
        cx.windows()
            .into_iter()
            .find_map(|window| window.downcast::<Settings>())
    }

    fn init_displays(cx: &mut App) {
        if cx.try_global::<SettingsDisplays>().is_none() {
            cx.set_global(SettingsDisplays::default());
        }
    }

    pub fn window_options(cx: &App) -> WindowOptions {
        let display_id = services::primary_display_target(cx).map(|target| target.selected().id());
        Self::surface_options(
            display_id,
            crate::shell::initial_overlay_size(display_id, cx),
        )
    }

    fn surface_options(
        display_id: Option<gpui::DisplayId>,
        size: gpui::Size<gpui::Pixels>,
    ) -> WindowOptions {
        WindowOptions {
            display_id,
            titlebar: None,
            window_bounds: Some(WindowBounds::Windowed(gpui::Bounds {
                origin: gpui::point(px(0.0), px(0.0)),
                size,
            })),
            app_id: Some("starshell-settings".to_string()),
            inactive_frame_interval: None,
            linux_window_background: LinuxWindowBackground::Transparent,
            kind: WindowKind::LayerShell(LayerShellOptions {
                namespace: "starshell-settings".to_string(),
                layer: Layer::Overlay,
                anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                exclusive_zone: Some(px(-1.0)),
                keyboard_interactivity: KeyboardInteractivity::OnDemand,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    pub fn open(cx: &mut App) -> Option<WindowHandle<Settings>> {
        if let Some(handle) = Self::window(cx)
            && handle
                .update(cx, |settings, window, cx| settings.reopen(window, cx))
                .is_ok()
        {
            return Some(handle);
        }

        Self::init_displays(cx);
        let target = services::primary_display_target(cx)?;
        let generation = {
            let state = cx.global_mut::<SettingsDisplays>();
            state.generation = state.generation.wrapping_add(1);
            state.generation
        };
        let now = Instant::now();
        let mut attempted = Vec::new();
        while let Some(candidate) =
            cx.global::<SettingsDisplays>()
                .failures
                .candidate(&target, now, DISPLAY_RETRY_AFTER)
        {
            if attempted.contains(&candidate.id()) {
                break;
            }
            let explicit_display = !attempted.is_empty();
            attempted.push(candidate.id());
            let display = candidate.id();
            let options = Self::surface_options(
                explicit_display.then_some(display),
                crate::shell::initial_overlay_size(Some(display), cx),
            );
            let presented = Arc::new(AtomicBool::new(false));
            let frame_seen = presented.clone();
            let frame_key = target.key().clone();
            match cx.open_window(options, |window, cx| {
                window.on_next_frame(move |_, cx| {
                    frame_seen.store(true, Ordering::Relaxed);
                    let state = cx.global_mut::<SettingsDisplays>();
                    if state.generation == generation {
                        state.failures.record_presented(&frame_key);
                    }
                });
                window.set_rem_size(cx.global::<Theme>().font_size());
                cx.new(|cx| Settings::new(window, cx))
            }) {
                Ok(handle) => {
                    services::log_info!("Shell", "Settings window opened");
                    cx.spawn(async move |cx| {
                        cx.background_executor().timer(FIRST_FRAME_TIMEOUT).await;
                        let retry = cx.update(|cx| {
                            let state = cx.global::<SettingsDisplays>();
                            if state.generation != generation
                                || presented.load(Ordering::Relaxed)
                            {
                                return false;
                            }
                            if let Some(target) = services::display_target(cx, Some(display)) {
                                cx.global_mut::<SettingsDisplays>().failures.record_failure(
                                    target.key(),
                                    display,
                                    Instant::now(),
                                );
                            }
                            let _ = handle.update(cx, |_, window, _| window.remove_window());
                            cx.defer(|cx| {
                                Self::open(cx);
                            });
                            true
                        });
                        if retry {
                            services::log_error!(
                                "Shell",
                                "Settings window never presented a frame, trying another display object"
                            );
                        }
                    })
                    .detach();
                    return Some(handle);
                }
                Err(error) => {
                    services::log_error!("Shell", "Failed to open settings window: {error}");
                    cx.global_mut::<SettingsDisplays>().failures.record_failure(
                        target.key(),
                        display,
                        now,
                    );
                }
            }
        }
        None
    }

    pub fn close(cx: &mut App) {
        Self::init_displays(cx);
        let state = cx.global_mut::<SettingsDisplays>();
        state.generation = state.generation.wrapping_add(1);
        for window in cx.windows() {
            if let Some(settings_window) = window.downcast::<Settings>() {
                let _ = settings_window.update(cx, |this, _, cx| {
                    this.request_close(cx);
                });
            }
        }
    }

    pub fn toggle(cx: &mut gpui::App) {
        if Self::window(cx).is_some() {
            Self::close(cx);
        } else {
            Self::open(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_surface_starts_with_a_drawable_size() {
        let size = gpui::size(px(640.0), px(480.0));
        for display_id in [
            None,
            Some(gpui::DisplayId::new(1)),
            Some(gpui::DisplayId::new(2)),
        ] {
            let options = SettingsPanel::surface_options(display_id, size);
            assert_eq!(options.display_id, display_id);
            let bounds = options.window_bounds.map(|bounds| bounds.get_bounds().size);
            assert_eq!(bounds, Some(size));
            let WindowKind::LayerShell(layer) = options.kind else {
                panic!("Settings must use layer shell");
            };
            assert_eq!(
                layer.anchor,
                Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT
            );
            assert_eq!(layer.exclusive_zone, Some(px(-1.0)));
        }
    }
}
