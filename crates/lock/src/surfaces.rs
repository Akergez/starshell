use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, DisplayId, Global, LinuxWindowBackground, PlatformDisplay, WindowBounds,
    WindowHandle, WindowKind, WindowOptions, session_lock::SessionLockOptions,
};
use ui::theme::theme_manager::ThemeManager;

use crate::view::LockScreen;

// Outputs come back with new ids after sleep or hotplug, and every output needs a lock surface.
const DISPLAY_CHECK_INTERVAL: Duration = Duration::from_secs(1);
const FIRST_FRAME_DELAY: Duration = Duration::from_millis(200);
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(3);
const DISPLAY_WAIT_INTERVAL: Duration = Duration::from_millis(100);
const DISPLAY_WAIT_ATTEMPTS: u32 = 50;
const MAX_SURFACE_RECREATIONS: u32 = 4;
const OPEN_RETRY_MAX: Duration = Duration::from_secs(60);
const OPEN_ERROR_LOG_INTERVAL: Duration = Duration::from_secs(60);

struct Cover {
    display: DisplayId,
    handle: WindowHandle<LockScreen>,
    opened: Instant,
    presented: Arc<AtomicBool>,
    attempt: u32,
}

impl Cover {
    // Outputs stay dark through DPMS and suspend, so a missing first frame is
    // retried with a growing interval instead of a fixed churn. A surface that
    // survives all retries is left intact rather than repeatedly destroyed.
    fn is_starved(&self, now: Instant) -> bool {
        self.attempt < MAX_SURFACE_RECREATIONS
            && !self.presented.load(Ordering::Relaxed)
            && now.duration_since(self.opened) > FIRST_FRAME_TIMEOUT * (1 << self.attempt.min(5))
    }
}

struct OpenRetry {
    attempt: u32,
    failures: u32,
    not_before: Instant,
    last_error: String,
    last_logged: Option<Instant>,
}

#[derive(Default)]
struct Surfaces {
    locked: bool,
    windows: Vec<Cover>,
    retries: HashMap<DisplayId, OpenRetry>,
}

impl Global for Surfaces {}

pub fn init(cx: &mut App) {
    cx.set_global(Surfaces::default());
}

pub fn lock(cx: &mut App) {
    if cx.global::<Surfaces>().locked {
        services::log_info!("Lock", "Lock requested while the session is already locked");
        services::report_session_locked();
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
        return;
    }
    services::log_info!("Lock", "Session locked on {count} displays");

    cx.spawn(async move |cx| {
        cx.background_executor().timer(FIRST_FRAME_DELAY).await;
        services::report_session_locked();
    })
    .detach();
    watch_displays(cx);
}

// A lock requested right at startup can arrive before the compositor has announced its outputs.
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
    })
    .detach();
}

pub fn close_all(cx: &mut App) {
    let windows = {
        let surfaces = cx.global_mut::<Surfaces>();
        surfaces.locked = false;
        surfaces.retries.clear();
        std::mem::take(&mut surfaces.windows)
    };
    for cover in windows {
        let _ = cover
            .handle
            .update(cx, |_, window, _| window.remove_window());
    }
}

fn cover_new_displays(cx: &mut App) {
    let now = Instant::now();
    for display in cx.displays() {
        let id = display.id();
        let surfaces = cx.global::<Surfaces>();
        if surfaces.windows.iter().any(|cover| cover.display == id) {
            continue;
        }
        let attempt = match surfaces.retries.get(&id) {
            Some(retry) if retry.not_before > now => continue,
            Some(retry) => retry.attempt,
            None => 0,
        };
        cover_display(&*display, attempt, cx);
    }
}

fn cover_display(display: &dyn PlatformDisplay, attempt: u32, cx: &mut App) {
    let id = display.id();
    let presented = Arc::new(AtomicBool::new(false));
    let frame_seen = presented.clone();
    let opened = cx.open_window(window_options(display), |window, cx| {
        window.on_next_frame(move |_, _| frame_seen.store(true, Ordering::Relaxed));
        let view = cx.new(LockScreen::new);
        let focus = view.read(cx).focus_handle.clone();
        window.focus(&focus, cx);
        view
    });
    match opened {
        Ok(handle) => {
            let surfaces = cx.global_mut::<Surfaces>();
            surfaces.retries.remove(&id);
            surfaces.windows.push(Cover {
                display: id,
                handle,
                opened: Instant::now(),
                presented,
                attempt,
            });
        }
        Err(error) => record_open_failure(id, attempt, error.to_string(), cx),
    }
}

fn record_open_failure(display: DisplayId, attempt: u32, error: String, cx: &mut App) {
    let now = Instant::now();
    let retry = cx
        .global_mut::<Surfaces>()
        .retries
        .entry(display)
        .or_insert_with(|| OpenRetry {
            attempt,
            failures: 0,
            not_before: now,
            last_error: String::new(),
            last_logged: None,
        });
    let should_log = retry.last_error != error
        || retry
            .last_logged
            .is_none_or(|logged| now.duration_since(logged) >= OPEN_ERROR_LOG_INTERVAL);
    retry.attempt = attempt;
    retry.failures = retry.failures.saturating_add(1);
    retry.not_before = now + open_retry_delay(retry.failures);
    retry.last_error = error.clone();
    if should_log {
        retry.last_logged = Some(now);
        services::log_error!("Lock", "Failed to lock display {display:?}: {error}");
    }
}

fn open_retry_delay(failures: u32) -> Duration {
    (DISPLAY_CHECK_INTERVAL * (1 << failures.saturating_sub(1).min(6))).min(OPEN_RETRY_MAX)
}

fn schedule_recreation(display: DisplayId, attempt: u32, now: Instant, cx: &mut App) {
    let retry = cx
        .global_mut::<Surfaces>()
        .retries
        .entry(display)
        .or_insert_with(|| OpenRetry {
            attempt,
            failures: 0,
            not_before: now,
            last_error: String::new(),
            last_logged: None,
        });
    retry.attempt = attempt;
    retry.failures = 0;
    retry.not_before = now + DISPLAY_CHECK_INTERVAL;
    retry.last_error.clear();
    retry.last_logged = None;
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

// A lock surface can die while the session stays locked (output replug,
// compositor restart of outputs). The compositor then shows its own blank
// fill and swallows input, so the surface must come back on its own.
fn reconcile(cx: &mut App) {
    let connected: Vec<_> = cx
        .displays()
        .into_iter()
        .map(|display| display.id())
        .collect();
    let covers = std::mem::take(&mut cx.global_mut::<Surfaces>().windows);
    let (alive, dead): (Vec<_>, Vec<_>) = covers
        .into_iter()
        .partition(|cover| cover.handle.read(cx).is_ok());
    if !dead.is_empty() {
        services::log_error!(
            "Lock",
            "A lock surface died on {} display(s), covering them again",
            dead.len()
        );
    }
    let surfaces = cx.global_mut::<Surfaces>();
    surfaces.windows = alive;
    surfaces
        .retries
        .retain(|display, _| connected.contains(display));
    cover_new_displays(cx);

    // GPUI removes the platform surface asynchronously. Wait for a later
    // reconcile pass so the replacement cannot collide with its predecessor.
    let now = Instant::now();
    if cx
        .global::<Surfaces>()
        .windows
        .iter()
        .any(|cover| cover.is_starved(now))
    {
        let covers = std::mem::take(&mut cx.global_mut::<Surfaces>().windows);
        let (keep, stuck): (Vec<_>, Vec<_>) =
            covers.into_iter().partition(|cover| !cover.is_starved(now));
        for cover in stuck {
            services::log_error!(
                "Lock",
                "Lock surface on {:?} never presented a frame, scheduling recreation",
                cover.display
            );
            let _ = cover
                .handle
                .update(cx, |_, window, _| window.remove_window());
            schedule_recreation(cover.display, cover.attempt + 1, now, cx);
        }
        cx.global_mut::<Surfaces>().windows.extend(keep);
    }
}

fn window_options(display: &dyn PlatformDisplay) -> WindowOptions {
    WindowOptions {
        display_id: Some(display.id()),
        titlebar: None,
        window_bounds: Some(WindowBounds::Windowed(display.bounds())),
        app_id: Some("starshell-lock".to_string()),
        linux_window_background: LinuxWindowBackground::Opaque,
        kind: WindowKind::SessionLock(SessionLockOptions {}),
        ..Default::default()
    }
}
