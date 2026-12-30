pub mod ipc;
mod launch_apps;
pub mod overlay;
pub mod state;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, DisplayId, Global, LinuxWindowBackground, Pixels, WindowBounds, WindowHandle,
    WindowKind, WindowOptions,
    layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions},
    px,
};
use services::{
    AppState, BarEdge, BarMode, DisplayCandidate, DisplayFailures, DisplayKey, DisplayTarget,
    FocusedWindowTarget,
};
use ui::theme::Theme;
use ui::tokens::{size, units_to_pixels};

use crate::applets::AppletKind;
use crate::bar::Bar;
use overlay::Overlay;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Applet(AppletKind),
    Launcher,
    Polkit,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Placement {
    pub display: Option<DisplayId>,
    pub x: Option<Pixels>,
}

impl Placement {
    pub fn at(display: Option<DisplayId>, x: Pixels) -> Self {
        Self {
            display,
            x: Some(x),
        }
    }
}

struct BarCover {
    key: DisplayKey,
    display: DisplayId,
    handle: WindowHandle<Bar>,
    opened: Instant,
    presented: Arc<AtomicBool>,
}

#[derive(Default)]
pub struct Shell {
    bars: Vec<BarCover>,
    display_failures: DisplayFailures,
    overlay: Option<WindowHandle<Overlay>>,
    overlay_display: Option<DisplayId>,
    overlay_opened: Option<Instant>,
    overlay_presented: Option<Arc<AtomicBool>>,
    overlay_sizes: Vec<(Option<DisplayId>, gpui::Size<Pixels>)>,
    surface: Option<Surface>,
    last_focused_window: Option<FocusedWindowTarget>,
}

impl Global for Shell {}

const BAR_RETRY_AFTER: Duration = Duration::from_secs(5);
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(3);

impl Shell {
    pub fn init(cx: &mut App) {
        cx.set_global(Shell::default());
        cx.spawn(async move |cx| {
            loop {
                cx.update(Self::sync_bars);
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1))
                    .await;
            }
        })
        .detach();
        Self::watch_config(cx);
    }

    pub fn current(cx: &App) -> Option<Surface> {
        cx.try_global::<Shell>().and_then(|shell| shell.surface)
    }

    pub fn last_focused_window(cx: &App) -> Option<FocusedWindowTarget> {
        cx.try_global::<Shell>()
            .and_then(|shell| shell.last_focused_window.clone())
    }

    pub fn bar_height(cx: &App) -> Pixels {
        let size = cx.global::<AppState>().config.get().bar.clamped_height();
        units_to_pixels(size, cx.global::<Theme>().font_size).round()
    }

    pub fn bar_position(cx: &App) -> BarEdge {
        cx.global::<AppState>().config.get().bar.edge
    }

    pub fn toggle(surface: Surface, placement: Placement, cx: &mut App) {
        cx.defer(move |cx| {
            if Self::current(cx) == Some(surface) {
                Self::close_now(cx);
            } else {
                Self::open_now(surface, placement, cx);
            }
        });
    }

    pub fn open(surface: Surface, placement: Placement, cx: &mut App) {
        cx.defer(move |cx| Self::open_now(surface, placement, cx));
    }

    pub fn close(cx: &mut App) {
        cx.defer(Self::close_now);
    }

    pub fn replace(surface: Surface, cx: &mut App) {
        cx.defer(move |cx| {
            let shell = cx.global::<Shell>();
            let display = shell.overlay_display;
            let x = shell
                .overlay
                .and_then(|handle| handle.read(cx).ok())
                .and_then(|overlay| overlay.anchor());
            Self::open_now(surface, Placement { display, x }, cx);
        });
    }

    pub fn open_settings(cx: &mut App) {
        cx.defer(|cx| {
            Self::close_now(cx);
            crate::panel::SettingsPanel::open(cx);
        });
    }

    pub fn close_surface(surface: Surface, cx: &mut App) {
        cx.defer(move |cx| {
            if Self::current(cx) == Some(surface) {
                Self::close_now(cx);
            }
        });
    }

    fn open_now(surface: Surface, placement: Placement, cx: &mut App) {
        if Self::current(cx) == Some(Surface::Polkit) && surface != Surface::Polkit {
            return;
        }
        let compositor = cx.global::<AppState>().compositor.clone();
        if Self::current(cx).is_none() {
            cx.global_mut::<Shell>().last_focused_window = compositor.focused_window_target();
        }
        let focused_output = compositor.focused_output();
        let focused_target = placement
            .display
            .is_none()
            .then(|| {
                focused_output
                    .as_deref()
                    .and_then(|name| services::display_target_for_output(cx, name))
            })
            .flatten();
        let Some(target) = focused_target
            .clone()
            .or_else(|| services::display_target(cx, placement.display))
        else {
            services::log_error!("Shell", "No display available for overlay");
            return;
        };
        if placement.display.is_some() {
            let matches_focused = focused_output
                .as_deref()
                .is_some_and(|name| services::output_display_key(name) == *target.key());
            if !matches_focused
                && let Some(output) = compositor
                    .outputs()
                    .into_iter()
                    .find(|name| services::output_display_key(name) == *target.key())
            {
                compositor.focus_output(&output);
            }
        }
        let resolved_display = if placement.display.is_some() || focused_target.is_some() {
            Some(target.selected().id())
        } else {
            None
        };
        let existing = cx.global::<Shell>().overlay.filter(|_| {
            resolved_display.is_some() && cx.global::<Shell>().overlay_display == resolved_display
        });
        if let Some(handle) = existing
            && handle
                .update(cx, |overlay, window, cx| {
                    overlay.show(surface, placement.x, window, cx)
                })
                .is_ok()
        {
            cx.global_mut::<Shell>().surface = Some(surface);
            Self::sync_bar_visibility(cx);
            cx.refresh_windows();
            return;
        }
        Self::close_now(cx);
        let size_key = Some(target.selected().id());
        let size = cx
            .global::<Shell>()
            .overlay_sizes
            .iter()
            .find(|(known, _)| *known == size_key)
            .map(|(_, size)| *size)
            .unwrap_or_else(|| initial_overlay_size(size_key, cx));
        let now = Instant::now();
        let mut attempted = Vec::new();
        while let Some(candidate) =
            cx.global::<Shell>()
                .display_failures
                .candidate(&target, now, BAR_RETRY_AFTER)
        {
            if attempted.contains(&candidate.id()) {
                break;
            }
            let explicit_display = placement.display.is_some() || !attempted.is_empty();
            attempted.push(candidate.id());
            let display = Some(candidate.id());
            let presented = Arc::new(AtomicBool::new(false));
            let frame_seen = presented.clone();
            let frame_key = target.key().clone();
            let opened = cx.open_window(
                overlay_options(explicit_display.then_some(candidate.id()), size),
                |window, cx| {
                    window.on_next_frame(move |_, cx| {
                        frame_seen.store(true, Ordering::Relaxed);
                        cx.global_mut::<Shell>()
                            .display_failures
                            .record_presented(&frame_key);
                    });
                    window.set_rem_size(cx.global::<Theme>().font_size());
                    cx.new(|cx| Overlay::new(surface, placement.x, window, cx))
                },
            );
            match opened {
                Ok(handle) => {
                    let shell = cx.global_mut::<Shell>();
                    shell.overlay = Some(handle);
                    shell.overlay_display = if explicit_display || focused_target.is_some() {
                        display
                    } else {
                        None
                    };
                    shell.overlay_opened = Some(now);
                    shell.overlay_presented = Some(presented);
                    shell.surface = Some(surface);
                    Self::sync_bar_visibility(cx);
                    cx.refresh_windows();
                    return;
                }
                Err(error) => {
                    services::log_error!("Shell", "Failed to open overlay: {error}");
                    cx.global_mut::<Shell>().display_failures.record_failure(
                        target.key(),
                        candidate.id(),
                        now,
                    );
                }
            }
        }
    }

    fn close_now(cx: &mut App) {
        let shell = cx.global_mut::<Shell>();
        shell.surface = None;
        shell.overlay_opened = None;
        shell.overlay_presented = None;
        let display = shell.overlay_display.take();
        if let Some(handle) = shell.overlay.take() {
            let measured = handle
                .update(cx, |_, window, cx| {
                    let actual_display = window.display(cx).map(|display| display.id()).or(display);
                    let size = window.viewport_size();
                    window.remove_window();
                    (actual_display, size)
                })
                .ok()
                .filter(|(_, size)| size.width > px(0.0) && size.height > px(0.0));
            if let Some((Some(actual_display), size)) = measured {
                let sizes = &mut cx.global_mut::<Shell>().overlay_sizes;
                sizes.retain(|(known, _)| *known != Some(actual_display));
                sizes.push((Some(actual_display), size));
            }
        }
        Self::sync_bar_visibility(cx);
        cx.refresh_windows();
    }

    fn sync_bar_visibility(cx: &mut App) {
        let handles: Vec<_> = cx
            .global::<Shell>()
            .bars
            .iter()
            .map(|cover| cover.handle)
            .collect();
        for bar in handles {
            let _ = bar.update(cx, |bar, window, cx| bar.sync_visibility(window, cx));
        }
    }

    fn sync_bars(cx: &mut App) {
        let targets = services::display_targets(cx);
        let bar_config = cx.global::<AppState>().config.get().bar.clone();
        let bar_targets: Vec<_> = if bar_config.mode == BarMode::Bar {
            targets
                .iter()
                .filter(|target| match target.key() {
                    DisplayKey::Output(key) => bar_config.allows_output_key(key),
                    DisplayKey::Anonymous(_) => !bar_config.has_output_filter(),
                })
                .collect()
        } else {
            Vec::new()
        };
        let now = Instant::now();
        cx.global_mut::<Shell>().display_failures.retain(&targets);
        let bars = std::mem::take(&mut cx.global_mut::<Shell>().bars);
        let mut alive = Vec::new();
        for cover in bars {
            let target = bar_targets
                .iter()
                .copied()
                .find(|target| target.key() == &cover.key);
            let handle_alive = cover.handle.read(cx).is_ok();
            if !handle_alive || target.is_none() {
                if !handle_alive && let Some(target) = target {
                    cx.global_mut::<Shell>().display_failures.record_failure(
                        target.key(),
                        cover.display,
                        now,
                    );
                }
                let _ = cover
                    .handle
                    .update(cx, |_, window, _| window.remove_window());
                continue;
            }
            if cover.presented.load(Ordering::Relaxed) {
                cx.global_mut::<Shell>()
                    .display_failures
                    .record_presented(&cover.key);
            } else if now.duration_since(cover.opened) > FIRST_FRAME_TIMEOUT {
                services::log_error!(
                    "Shell",
                    "Bar on {:?} never presented a frame, trying another display object",
                    cover.display
                );
                let _ = cover
                    .handle
                    .update(cx, |_, window, _| window.remove_window());
                cx.global_mut::<Shell>().display_failures.record_failure(
                    &cover.key,
                    cover.display,
                    now,
                );
                continue;
            }
            alive.push(cover);
        }

        // A window the compositor closed (lock, output power off) must not
        // leave the surface state behind: it would block applets and polkit.
        let overlay_dead = cx
            .global::<Shell>()
            .overlay
            .is_some_and(|handle| handle.read(cx).is_err());
        let overlay_starved = cx.global::<Shell>().overlay.is_some_and(|_| {
            let shell = cx.global::<Shell>();
            shell.overlay_presented.as_ref().is_some_and(|presented| {
                !presented.load(Ordering::Relaxed)
                    && shell
                        .overlay_opened
                        .is_some_and(|opened| now.duration_since(opened) > FIRST_FRAME_TIMEOUT)
            })
        });
        if overlay_dead || overlay_starved {
            let display = cx.global::<Shell>().overlay_display;
            let surface = cx.global::<Shell>().surface;
            let x = cx
                .global::<Shell>()
                .overlay
                .and_then(|handle| handle.read(cx).ok())
                .and_then(|overlay| overlay.anchor());
            if let Some(target) = services::display_target(cx, display) {
                let failed = display.unwrap_or_else(|| target.selected().id());
                cx.global_mut::<Shell>()
                    .display_failures
                    .record_failure(target.key(), failed, now);
            }
            if overlay_starved {
                services::log_error!(
                    "Shell",
                    "Overlay never presented a frame, trying another display object"
                );
            } else {
                services::log_info!("Shell", "Overlay window was closed by the compositor");
            }
            Self::close_now(cx);
            if overlay_starved && let Some(surface) = surface {
                cx.defer(move |cx| Self::open_now(surface, Placement { display, x }, cx));
            }
        }

        for target in bar_targets {
            if alive.iter().any(|cover| cover.key == *target.key()) {
                continue;
            }
            let Some(candidate) =
                cx.global::<Shell>()
                    .display_failures
                    .candidate(target, now, BAR_RETRY_AFTER)
            else {
                continue;
            };
            match Self::open_bar(target, candidate, cx) {
                Some(cover) => {
                    services::log_info!("Shell", "Bar opened on display {:?}", candidate.id());
                    alive.push(cover);
                }
                None => cx.global_mut::<Shell>().display_failures.record_failure(
                    target.key(),
                    candidate.id(),
                    now,
                ),
            }
        }
        cx.global_mut::<Shell>().bars = alive;
        Self::sync_bar_visibility(cx);
    }

    fn open_bar(
        target: &DisplayTarget,
        candidate: DisplayCandidate,
        cx: &mut App,
    ) -> Option<BarCover> {
        let display = candidate.id();
        let presented = Arc::new(AtomicBool::new(false));
        let frame_seen = presented.clone();
        let bar_key = target.key().clone();
        let opened = cx.open_window(bar_options(candidate, cx), |window, cx| {
            window.on_next_frame(move |_, _| frame_seen.store(true, Ordering::Relaxed));
            window.set_rem_size(cx.global::<Theme>().font_size());
            cx.new(|cx| Bar::new(Some(display), Some(bar_key), window, cx))
        });
        match opened {
            Ok(handle) => Some(BarCover {
                key: target.key().clone(),
                display,
                handle,
                opened: Instant::now(),
                presented,
            }),
            Err(error) => {
                services::log_error!("Shell", "Failed to open bar: {error}");
                None
            }
        }
    }

    pub fn rebuild_bars(cx: &mut App) {
        cx.defer(|cx| {
            cx.global_mut::<Shell>().display_failures.clear();
            let bars = std::mem::take(&mut cx.global_mut::<Shell>().bars);
            for cover in bars {
                let _ = cover
                    .handle
                    .update(cx, |_, window, _| window.remove_window());
            }
            Self::close_now(cx);
            Self::sync_bars(cx);
        });
    }

    pub fn apply_rem_size(cx: &mut App) {
        let rem = cx.global::<Theme>().font_size();
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, _| window.set_rem_size(rem));
        }
    }

    fn watch_config(cx: &mut App) {
        let mut changes = cx.global::<AppState>().config.subscribe();
        let initial = cx.global::<AppState>().config.get();
        cx.spawn(async move |cx| {
            let mut previous = (
                initial.bar.clone(),
                initial.clipboard.clone(),
                initial.ui.reduce_motion,
                initial.ui.clock_24_hour,
            );
            while let Ok(config) = changes.recv().await {
                let current = (
                    config.bar.clone(),
                    config.clipboard.clone(),
                    config.ui.reduce_motion,
                    config.ui.clock_24_hour,
                );
                if current == previous {
                    continue;
                }
                let bar_changed = current.0 != previous.0;
                previous = current;
                let reduce_motion = config.ui.reduce_motion;
                cx.update(|cx| {
                    cx.set_reduce_motion(reduce_motion);
                    if bar_changed {
                        Self::rebuild_bars(cx);
                    } else {
                        cx.refresh_windows();
                    }
                });
            }
        })
        .detach();
    }
}

fn bar_options(candidate: DisplayCandidate, cx: &App) -> WindowOptions {
    let height = Shell::bar_height(cx);
    let edge = match Shell::bar_position(cx) {
        BarEdge::Top => Anchor::TOP,
        BarEdge::Bottom => Anchor::BOTTOM,
    };
    WindowOptions {
        display_id: Some(candidate.id()),
        titlebar: None,
        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds {
            origin: gpui::point(px(0.0), px(0.0)),
            size: gpui::size(candidate.bounds().size.width, height),
        })),
        app_id: Some("starshell-bar".to_string()),
        linux_window_background: LinuxWindowBackground::Transparent,
        inactive_frame_interval: None,
        kind: WindowKind::LayerShell(LayerShellOptions {
            namespace: "starshell-bar".to_string(),
            layer: Layer::Top,
            anchor: edge | Anchor::LEFT | Anchor::RIGHT,
            exclusive_zone: Some(if cx.global::<AppState>().config.get().bar.autohide {
                units_to_pixels(size::BAR_HIDDEN_STRIP, cx.global::<Theme>().font_size)
            } else {
                height
            }),
            keyboard_interactivity: KeyboardInteractivity::None,
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub(crate) fn initial_overlay_size(display: Option<DisplayId>, cx: &App) -> gpui::Size<Pixels> {
    if let Some(target) = services::display_target(cx, display) {
        let candidate = display
            .and_then(|display| target.candidate(display))
            .unwrap_or_else(|| target.selected());
        return candidate.bounds().size;
    }
    let font_size = cx.global::<Theme>().font_size;
    gpui::size(
        units_to_pixels(size::PANEL_MIN_WIDTH, font_size),
        units_to_pixels(size::PANEL_MIN_HEIGHT, font_size),
    )
}

fn overlay_options(display: Option<DisplayId>, size: gpui::Size<Pixels>) -> WindowOptions {
    WindowOptions {
        display_id: display,
        titlebar: None,
        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds {
            origin: gpui::point(px(0.0), px(0.0)),
            size,
        })),
        app_id: Some("starshell-overlay".to_string()),
        linux_window_background: LinuxWindowBackground::Transparent,
        inactive_frame_interval: None,
        kind: WindowKind::LayerShell(LayerShellOptions {
            namespace: "starshell-overlay".to_string(),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            exclusive_zone: Some(px(0.0)),
            keyboard_interactivity: KeyboardInteractivity::Exclusive,
            ..Default::default()
        }),
        ..Default::default()
    }
}
