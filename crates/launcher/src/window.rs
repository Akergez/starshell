use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Global, InteractiveElement, IntoElement,
    KeyDownEvent, LinuxWindowBackground, MouseButton, ParentElement, Render, Styled, Window,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, div,
    layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions},
    px,
};
use services::DisplayFailures;
use ui::components::fade_in;
use ui::theme::Theme;
use ui::theme::theme_manager::ThemeManager;
use ui::tokens::{size, units_to_pixels};

use crate::view::Launcher;

#[derive(Default)]
struct LauncherWindow {
    handle: Option<WindowHandle<Root>>,
    launcher: Option<Entity<Launcher>>,
    failures: DisplayFailures,
    generation: u64,
}

impl Global for LauncherWindow {}

const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(3);
const DISPLAY_RETRY_AFTER: Duration = Duration::from_secs(5);

pub fn init(cx: &mut App) {
    cx.set_global(LauncherWindow::default());
}

// The compositor can close the surface behind our back (lock, output off).
// A dead handle left in the global turns every later toggle into a no-op.
fn live_handle(cx: &mut App) -> Option<WindowHandle<Root>> {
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
        cx.set_global(ThemeManager::load_current());

        let Some(target) = services::primary_display_target(cx) else {
            services::log_error!("Launcher", "No display available for the launcher");
            return;
        };
        let generation = {
            let state = cx.global_mut::<LauncherWindow>();
            state.generation = state.generation.wrapping_add(1);
            state.generation
        };
        let now = Instant::now();
        let mut attempted = Vec::new();
        while let Some(candidate) =
            cx.global::<LauncherWindow>()
                .failures
                .candidate(&target, now, DISPLAY_RETRY_AFTER)
        {
            if attempted.contains(&candidate.id()) {
                break;
            }
            let explicit_display = !attempted.is_empty();
            attempted.push(candidate.id());
            let display = candidate.id();
            let presented = Arc::new(AtomicBool::new(false));
            let frame_seen = presented.clone();
            let frame_key = target.key().clone();
            let opened = cx.open_window(
                window_options(explicit_display.then_some(display), candidate.bounds().size),
                |window, cx| {
                    window.on_next_frame(move |_, cx| {
                        frame_seen.store(true, Ordering::Relaxed);
                        let state = cx.global_mut::<LauncherWindow>();
                        if state.generation == generation {
                            state.failures.record_presented(&frame_key);
                        }
                    });
                    window.set_rem_size(cx.global::<Theme>().font_size());
                    let launcher = shared_launcher(window, cx);
                    cx.new(|cx| Root::new(launcher, window, cx))
                },
            );
            match opened {
                Ok(handle) => {
                    services::log_info!("Launcher", "Launcher window opened");
                    cx.global_mut::<LauncherWindow>().handle = Some(handle);
                    cx.spawn(async move |cx| {
                        cx.background_executor().timer(FIRST_FRAME_TIMEOUT).await;
                        let retry = cx.update(|cx| {
                            let state = cx.global::<LauncherWindow>();
                            if state.generation != generation || presented.load(Ordering::Relaxed) {
                                return false;
                            }
                            if let Some(target) = services::display_target(cx, Some(display)) {
                                cx.global_mut::<LauncherWindow>().failures.record_failure(
                                    target.key(),
                                    display,
                                    Instant::now(),
                                );
                            }
                            cx.global_mut::<LauncherWindow>().handle = None;
                            true
                        });
                        if retry {
                            services::log_error!(
                                "Launcher",
                                "Launcher never presented a frame, trying another display object"
                            );
                            let _ = handle.update(cx, |_, window, _| window.remove_window());
                            cx.update(show);
                        }
                    })
                    .detach();
                    return;
                }
                Err(error) => {
                    services::log_error!("Launcher", "Failed to open the launcher: {error}");
                    cx.global_mut::<LauncherWindow>().failures.record_failure(
                        target.key(),
                        display,
                        now,
                    );
                }
            }
        }
    });
}

pub fn close(cx: &mut App) {
    cx.defer(|cx| {
        let state = cx.global_mut::<LauncherWindow>();
        state.generation = state.generation.wrapping_add(1);
        if let Some(handle) = state.handle.take() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    });
}

// The launcher keeps its pop-launcher connection and results between openings.
fn shared_launcher(window: &mut Window, cx: &mut App) -> Entity<Launcher> {
    if let Some(launcher) = cx.global::<LauncherWindow>().launcher.clone() {
        launcher.update(cx, |launcher, cx| launcher.reset(cx));
        return launcher;
    }
    let launcher = cx.new(|cx| Launcher::new(window, cx));
    cx.global_mut::<LauncherWindow>().launcher = Some(launcher.clone());
    launcher
}

struct Root {
    launcher: Entity<Launcher>,
    focus: FocusHandle,
}

impl Root {
    fn new(launcher: Entity<Launcher>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.focus(&launcher.read(cx).focus_handle(), cx);
        Self {
            launcher,
            focus: cx.focus_handle(),
        }
    }
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>();
        let font_size = theme.font_size;
        let viewport = window.viewport_size();
        let width = units_to_pixels(size::LAUNCHER, font_size);

        div()
            .id("launcher-root")
            .track_focus(&self.focus)
            .size_full()
            .font_family(theme.font_family())
            .text_size(theme.font_size())
            .text_color(theme.text())
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    close(cx);
                    cx.stop_propagation();
                }
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| close(cx))
            .on_mouse_down(MouseButton::Right, |_, _, cx| close(cx))
            .child(
                div()
                    .absolute()
                    .top(units_to_pixels(size::LAUNCHER_OFFSET, font_size))
                    .left(((viewport.width - width) / 2.0).max(px(0.0)))
                    .w(width)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                    .child(fade_in("launcher-content", self.launcher.clone())),
            )
    }
}

fn window_options(
    display: Option<gpui::DisplayId>,
    size: gpui::Size<gpui::Pixels>,
) -> WindowOptions {
    WindowOptions {
        display_id: display,
        titlebar: None,
        window_bounds: Some(WindowBounds::Windowed(gpui::Bounds {
            origin: gpui::point(px(0.0), px(0.0)),
            size,
        })),
        app_id: Some("starshell-launcher".to_string()),
        linux_window_background: LinuxWindowBackground::Transparent,
        inactive_frame_interval: None,
        kind: WindowKind::LayerShell(LayerShellOptions {
            namespace: "starshell-launcher".to_string(),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            exclusive_zone: Some(px(0.0)),
            keyboard_interactivity: KeyboardInteractivity::Exclusive,
            ..Default::default()
        }),
        ..Default::default()
    }
}
