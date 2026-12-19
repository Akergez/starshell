use std::collections::HashSet;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{
    App, AppContext, Bounds, DisplayId, Global, LinuxWindowBackground, Pixels, WindowBounds,
    WindowHandle, WindowKind, WindowOptions, session_lock::SessionLockOptions,
};
use ui::theme::Theme;
use ui::theme::theme_manager::ThemeManager;

use crate::view::LockScreen;

const DISPLAY_CHECK_INTERVAL: Duration = Duration::from_secs(1);
const FIRST_FRAME_FALLBACK: Duration = Duration::from_millis(600);
const UNLOCK_FLUSH_DELAY: Duration = Duration::from_millis(300);
const DISPLAY_WAIT_INTERVAL: Duration = Duration::from_millis(100);
const DISPLAY_WAIT_ATTEMPTS: u32 = 50;

struct Cover {
    display: DisplayId,
    handle: WindowHandle<LockScreen>,
}

#[derive(Default)]
struct Surfaces {
    locked: bool,
    reported: Arc<AtomicBool>,
    windows: Vec<Cover>,
}

impl Global for Surfaces {}

pub fn init(cx: &mut App) {
    cx.set_global(Surfaces::default());
}

pub fn is_locked(cx: &App) -> bool {
    cx.global::<Surfaces>().locked
}

fn signal_locked(reported: &AtomicBool) {
    if !reported.swap(true, Ordering::AcqRel) {
        let _ = writeln!(std::io::stdout(), "LOCKED");
        let _ = std::io::stdout().flush();
    }
}

pub fn lock(cx: &mut App) {
    if cx.global::<Surfaces>().locked {
        return;
    }
    if cx.displays().is_empty() {
        lock_once_displays_appear(cx);
        return;
    }

    cx.set_global(ThemeManager::load_current());
    cx.global_mut::<Surfaces>().locked = true;
    cover_new_displays(cx);

    let count = cx.global::<Surfaces>().windows.len();
    if count == 0 {
        services::log_error!("Lock", "No lock surface could be opened");
        cx.global_mut::<Surfaces>().locked = false;
        cx.quit();
        return;
    }
    services::log_info!("Lock", "Session locked on {count} display(s)");

    let reported = cx.global::<Surfaces>().reported.clone();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(FIRST_FRAME_FALLBACK).await;
        signal_locked(&reported);
    })
    .detach();
    watch_displays(cx);
}

fn lock_once_displays_appear(cx: &mut App) {
    cx.spawn(async move |cx| {
        for _ in 0..DISPLAY_WAIT_ATTEMPTS {
            cx.background_executor().timer(DISPLAY_WAIT_INTERVAL).await;
            if cx.update(|cx| !cx.displays().is_empty()) {
                cx.update(lock);
                return;
            }
        }
        services::log_error!("Lock", "No display appeared to lock");
        cx.update(|cx| cx.quit());
    })
    .detach();
}

pub fn close_all(cx: &mut App) {
    let windows = {
        let surfaces = cx.global_mut::<Surfaces>();
        surfaces.locked = false;
        std::mem::take(&mut surfaces.windows)
    };
    for cover in windows {
        let _ = cover
            .handle
            .update(cx, |_, window, _| window.remove_window());
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(UNLOCK_FLUSH_DELAY).await;
        cx.update(|cx| cx.quit());
    })
    .detach();
}

fn cover_new_displays(cx: &mut App) {
    let covered: HashSet<DisplayId> = cx
        .global::<Surfaces>()
        .windows
        .iter()
        .map(|cover| cover.display)
        .collect();
    let displays: Vec<(DisplayId, Bounds<Pixels>)> = cx
        .displays()
        .into_iter()
        .map(|display| (display.id(), display.bounds()))
        .collect();

    for (display, bounds) in displays {
        if covered.contains(&display) {
            continue;
        }
        cover_display(display, bounds, cx);
    }
}

fn cover_display(display: DisplayId, bounds: Bounds<Pixels>, cx: &mut App) {
    let reported = cx.global::<Surfaces>().reported.clone();
    // Only the first cover starts fingerprint auth — otherwise every display
    // would spawn its own pam_fprintd process and claim the reader.
    let auto_fingerprint = cx.global::<Surfaces>().windows.is_empty();
    let opened = cx.open_window(window_options(display, bounds), |window, cx| {
        window.set_rem_size(cx.global::<Theme>().font_size());
        window.on_next_frame(move |_, _| {
            signal_locked(&reported);
        });
        let view = cx.new(LockScreen::new);
        let focus = view.read(cx).focus_handle.clone();
        window.focus(&focus, cx);
        if auto_fingerprint {
            view.update(cx, |screen, cx| {
                screen.watch_resume(cx);
                screen.start_fingerprint(cx);
            });
        }
        view
    });
    match opened {
        Ok(handle) => {
            services::log_info!("Lock", "Lock surface opened on {display:?}");
            cx.global_mut::<Surfaces>()
                .windows
                .push(Cover { display, handle });
        }
        Err(error) => {
            services::log_error!("Lock", "Failed to lock display {display:?}: {error}");
        }
    }
}

fn watch_displays(cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(DISPLAY_CHECK_INTERVAL).await;
            let locked = cx.update(|cx| {
                let locked = cx.global::<Surfaces>().locked;
                if locked {
                    reconcile(cx);
                }
                locked
            });
            if !locked {
                break;
            }
        }
    })
    .detach();
}

fn reconcile(cx: &mut App) {
    let covers = std::mem::take(&mut cx.global_mut::<Surfaces>().windows);
    let (alive, dead): (Vec<_>, Vec<_>) = covers
        .into_iter()
        .partition(|cover| cover.handle.read(cx).is_ok());
    if !dead.is_empty() {
        services::log_warn!(
            "Lock",
            "Lock surface closed on {} display(s), checking active outputs",
            dead.len()
        );
    }
    cx.global_mut::<Surfaces>().windows = alive;
    cover_new_displays(cx);
}

fn window_options(display: DisplayId, bounds: Bounds<Pixels>) -> WindowOptions {
    WindowOptions {
        display_id: Some(display),
        titlebar: None,
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        app_id: Some("starshell-lock".to_string()),
        linux_window_background: LinuxWindowBackground::Opaque,
        kind: WindowKind::SessionLock(SessionLockOptions {}),
        ..Default::default()
    }
}
