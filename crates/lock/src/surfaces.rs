use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui::{
    App, AppContext, DisplayId, Global, LinuxWindowBackground, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, session_lock::SessionLockOptions,
};
use services::{DisplayCandidate, DisplayFailures, DisplayKey, DisplayTarget};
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
    key: DisplayKey,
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
    retries: HashMap<DisplayKey, OpenRetry>,
    failures: DisplayFailures,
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
    if services::display_targets(cx).is_empty() {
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
            if cx.update(|cx| !services::display_targets(cx).is_empty()) {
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
        surfaces.failures.clear();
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
    for target in services::display_targets(cx) {
        let surfaces = cx.global::<Surfaces>();
        let selected = target.selected().id();
        if let Some(index) = surfaces
            .windows
            .iter()
            .position(|cover| cover.key == *target.key())
        {
            if surfaces.windows[index].display == selected {
                continue;
            }
            let cover = cx.global_mut::<Surfaces>().windows.remove(index);
            services::log_info!(
                "Lock",
                "Moving lock surface from {:?} to {:?}",
                cover.display,
                selected
            );
            cx.global_mut::<Surfaces>()
                .failures
                .record_failure(&cover.key, cover.display, now);
            let _ = cover
                .handle
                .update(cx, |_, window, _| window.remove_window());
        }
        let surfaces = cx.global::<Surfaces>();
        let attempt = match surfaces.retries.get(target.key()) {
            Some(retry) if retry.not_before > now => continue,
            Some(retry) => retry.attempt,
            None => 0,
        };
        let Some(candidate) = surfaces
            .failures
            .candidate(&target, now, DISPLAY_CHECK_INTERVAL)
        else {
            continue;
        };
        cover_display(&target, candidate, attempt, cx);
    }
}

fn cover_display(target: &DisplayTarget, candidate: DisplayCandidate, attempt: u32, cx: &mut App) {
    let key = target.key().clone();
    let display = candidate.id();
    let presented = Arc::new(AtomicBool::new(false));
    let frame_seen = presented.clone();
    let frame_key = key.clone();
    let opened = cx.open_window(window_options(candidate), |window, cx| {
        window.on_next_frame(move |_, cx| {
            frame_seen.store(true, Ordering::Relaxed);
            cx.global_mut::<Surfaces>()
                .failures
                .record_presented(&frame_key);
        });
        let view = cx.new(LockScreen::new);
        let focus = view.read(cx).focus_handle.clone();
        window.focus(&focus, cx);
        view
    });
    match opened {
        Ok(handle) => {
            services::log_info!("Lock", "Lock surface opened on {display:?} for {key:?}");
            let surfaces = cx.global_mut::<Surfaces>();
            surfaces.retries.remove(&key);
            surfaces.windows.push(Cover {
                key,
                display,
                handle,
                opened: Instant::now(),
                presented,
                attempt,
            });
        }
        Err(error) => record_open_failure(key, display, attempt, error.to_string(), cx),
    }
}

fn record_open_failure(
    key: DisplayKey,
    display: DisplayId,
    attempt: u32,
    error: String,
    cx: &mut App,
) {
    let now = Instant::now();
    let surfaces = cx.global_mut::<Surfaces>();
    surfaces.failures.record_failure(&key, display, now);
    let retry = surfaces.retries.entry(key).or_insert_with(|| OpenRetry {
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

fn schedule_recreation(cover: &Cover, now: Instant, cx: &mut App) {
    let attempt = cover.attempt + 1;
    let surfaces = cx.global_mut::<Surfaces>();
    surfaces
        .failures
        .record_failure(&cover.key, cover.display, now);
    let retry = surfaces
        .retries
        .entry(cover.key.clone())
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
    let targets = services::display_targets(cx);
    let now = Instant::now();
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
    for cover in &dead {
        surfaces
            .failures
            .record_failure(&cover.key, cover.display, now);
    }
    surfaces.windows = alive;
    surfaces
        .retries
        .retain(|key, _| targets.iter().any(|target| target.key() == key));
    surfaces.failures.retain(&targets);
    cover_new_displays(cx);

    // GPUI removes the platform surface asynchronously. Wait for a later
    // reconcile pass so the replacement cannot collide with its predecessor.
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
            schedule_recreation(&cover, now, cx);
        }
        cx.global_mut::<Surfaces>().windows.extend(keep);
    }
}

fn window_options(candidate: DisplayCandidate) -> WindowOptions {
    WindowOptions {
        display_id: Some(candidate.id()),
        titlebar: None,
        window_bounds: Some(WindowBounds::Windowed(candidate.bounds())),
        app_id: Some("starshell-lock".to_string()),
        linux_window_background: LinuxWindowBackground::Opaque,
        kind: WindowKind::SessionLock(SessionLockOptions {}),
        ..Default::default()
    }
}
