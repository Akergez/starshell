use gpui::{ColorExt, Context, KeyDownEvent, Render, Window, div, img, prelude::*, px, svg};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use ui::components::InputState;
use ui::theme::Theme;
use ui::tokens::{IconSize, Radius, Spacing, TextSize, motion, size, units};

use crate::components::{render_auth_form, render_clock, render_lyrics};
use crate::state::LockState;

const MAX_FINGERPRINT_RETRIES: u32 = 4;

enum FingerprintEvent {
    Status(String),
    Finished(bool),
}

pub struct LockScreen {
    pub username: String,
    pub password_input: InputState,
    auth_failed: bool,
    is_checking: bool,
    fingerprint_available: bool,
    fingerprint_checking: bool,
    fingerprint_failed: bool,
    fingerprint_status: Option<String>,
    fingerprint_generation: u64,
    fingerprint_pulse_start: Instant,
    pub focus_handle: gpui::FocusHandle,
    pub entry_start_time: Option<Instant>,
    last_track_key: String,
    last_track_pos_micros: u64,
    last_track_pos_time: Instant,
    pub current_lyric_idx: usize,
    pub lyric_change_time: Instant,
    pub blurred_wallpaper: Option<PathBuf>,
    fallback_blur_slot: Arc<Mutex<Option<PathBuf>>>,
    _positions: services::PositionWatch,
}

impl LockScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let username = std::env::var("USER").unwrap_or_else(|_| "User".to_string());
        let focus_handle = cx.focus_handle();

        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();

        let positions = cx.global::<LockState>().mpris.watch_positions();
        let mut screen = Self {
            _positions: positions,
            username,
            password_input: InputState::new("").with_masked(true).with_focused(true),
            auth_failed: false,
            is_checking: false,
            fingerprint_available: false,
            fingerprint_checking: false,
            fingerprint_failed: false,
            fingerprint_status: None,
            fingerprint_generation: 0,
            fingerprint_pulse_start: Instant::now(),
            focus_handle,
            entry_start_time: None,
            last_track_key: String::new(),
            last_track_pos_micros: 0,
            last_track_pos_time: Instant::now(),
            current_lyric_idx: 0,
            lyric_change_time: Instant::now(),
            blurred_wallpaper: None,
            fallback_blur_slot: Arc::new(Mutex::new(None)),
        };
        screen.init_fallback_blur();
        screen
    }

    pub fn probe_fingerprint(&mut self, auto_start: bool, cx: &mut Context<Self>) {
        let username = self.username.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        services::spawn_tokio(async move {
            let available = services::PamService::fingerprint_available(&username).await;
            let _ = tx.send(available);
        });
        cx.spawn(async move |this, cx| {
            let available = rx.await.unwrap_or(false);
            if !available {
                return;
            }
            let _ = this.update(cx, |screen, cx| {
                screen.fingerprint_available = true;
                if auto_start {
                    screen.watch_resume(cx);
                    screen.start_fingerprint(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub fn watch_resume(&mut self, cx: &mut Context<Self>) {
        let mut resume_rx = services::idle::subscribe_resume();
        cx.spawn(async move |this, cx| {
            loop {
                match resume_rx.recv().await {
                    Ok(()) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
                cx.background_executor()
                    .timer(Duration::from_millis(700))
                    .await;
                let _ = this.update(cx, |screen, cx| {
                    if screen.fingerprint_available && crate::surfaces::is_locked(cx) {
                        services::log_info!(
                            "Lock",
                            "Resume detected, restarting fingerprint authentication"
                        );
                        screen.restart_fingerprint(cx);
                    }
                });
            }
        })
        .detach();
    }

    fn init_fallback_blur(&mut self) {
        let wallpaper_path = dirs::home_dir().and_then(|h| {
            let conf = h.join(".config/starshell/current_wallpaper");
            std::fs::read_to_string(conf)
                .ok()
                .map(|s| PathBuf::from(s.trim()))
                .filter(|p| p.exists())
        });

        let Some(target) = wallpaper_path else {
            return;
        };

        let slot = self.fallback_blur_slot.clone();
        services::spawn_blocking(move || {
            let res = services::wallpaper::WallpaperService::create_or_get_blur(&target);
            if let Ok(mut guard) = slot.lock() {
                *guard = res;
            }
        });
    }

    pub fn submit_password(&mut self, cx: &mut Context<Self>) {
        let pass = self.password_input.text();
        if pass.is_empty() || self.is_checking {
            return;
        }

        self.is_checking = true;
        self.auth_failed = false;
        cx.notify();

        let (tx, mut rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let res =
                std::panic::catch_unwind(|| match services::PamService::authenticate_current_user(
                    &pass,
                ) {
                    Ok(valid) => valid,
                    Err(error) => {
                        services::log_error!("PAM", "Authentication failed: {error:#}");
                        false
                    }
                })
                .unwrap_or(false);
            let _ = tx.send(res);
        });

        cx.spawn(async move |this, cx| {
            // pam_unix alone can delay a few seconds, and faillock more; a
            // short cap turns a correct password into a failure. The cap only
            // exists so a hung PAM stack cannot freeze input forever.
            let mut is_valid = false;
            for _ in 0..600 {
                if let Ok(res) = rx.try_recv() {
                    is_valid = res;
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
            }

            let _ = this.update(cx, |this: &mut Self, cx| {
                this.is_checking = false;
                if is_valid {
                    cx.defer(|cx| {
                        crate::surfaces::close_all(cx);
                    });
                } else {
                    this.auth_failed = true;
                    this.password_input.clear();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn start_fingerprint(&mut self, cx: &mut Context<Self>) {
        if !self.fingerprint_available || self.fingerprint_checking || self.is_checking {
            return;
        }
        self.begin_fingerprint(cx, self.fingerprint_generation.wrapping_add(1), 0);
    }

    pub fn restart_fingerprint(&mut self, cx: &mut Context<Self>) {
        if !self.fingerprint_available {
            return;
        }
        self.fingerprint_generation = self.fingerprint_generation.wrapping_add(1);
        self.fingerprint_checking = false;
        self.fingerprint_failed = false;
        self.fingerprint_status = None;
        self.begin_fingerprint(cx, self.fingerprint_generation, 0);
    }

    fn begin_fingerprint(&mut self, cx: &mut Context<Self>, generation: u64, attempt: u32) {
        if !self.fingerprint_available
            || self.fingerprint_checking
            || self.is_checking
            || !crate::surfaces::is_locked(cx)
        {
            return;
        }
        self.fingerprint_generation = generation;
        self.fingerprint_checking = true;
        self.fingerprint_failed = false;
        self.fingerprint_pulse_start = Instant::now();
        self.fingerprint_status = Some("Touch sensor to unlock".to_string());
        self.auth_failed = false;
        cx.notify();

        let username = self.username.clone();
        let (msg_tx, mut msg_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<bool>();
        let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel::<FingerprintEvent>();

        std::thread::spawn(move || {
            let ok = match services::PamService::authenticate_fingerprint(&username, msg_tx) {
                Ok(valid) => valid,
                Err(error) => {
                    services::log_error!("PAM", "Fingerprint authentication failed: {error:#}");
                    false
                }
            };
            let _ = done_tx.send(ok);
        });

        services::spawn_tokio(async move {
            let mut done_rx = Box::pin(done_rx);
            let mut messages_open = true;
            let success = tokio::time::timeout(Duration::from_secs(40), async {
                loop {
                    tokio::select! {
                        maybe_msg = msg_rx.recv(), if messages_open => {
                            match maybe_msg {
                                Some(text) => {
                                    let _ = event_tx.send(FingerprintEvent::Status(text));
                                }
                                None => messages_open = false,
                            }
                        }
                        result = &mut done_rx => break result.unwrap_or(false),
                    }
                }
            })
            .await
            .unwrap_or(false);
            let _ = event_tx.send(FingerprintEvent::Finished(success));
        });

        cx.spawn(async move |this, cx| {
            let mut success = false;
            while let Some(event) = event_rx.recv().await {
                match event {
                    FingerprintEvent::Status(text) => {
                        let _ = this.update(cx, |screen, cx| {
                            if screen.fingerprint_generation == generation {
                                screen.fingerprint_status = Some(text);
                                cx.notify();
                            }
                        });
                    }
                    FingerprintEvent::Finished(ok) => {
                        success = ok;
                        break;
                    }
                }
            }

            let _ = this.update(cx, |screen, cx| {
                if screen.fingerprint_generation != generation {
                    return;
                }
                screen.fingerprint_checking = false;
                if success {
                    screen.fingerprint_failed = false;
                    cx.defer(crate::surfaces::close_all);
                } else {
                    screen.fingerprint_failed = true;
                    let hint = screen
                        .fingerprint_status
                        .take()
                        .filter(|text| text != "Touch sensor to unlock")
                        .unwrap_or_else(|| "Fingerprint not recognized".to_string());
                    screen.fingerprint_status = Some(hint);
                    cx.notify();
                }
            });

            if !success && attempt < MAX_FINGERPRINT_RETRIES {
                cx.background_executor()
                    .timer(Duration::from_millis(600 + 600 * u64::from(attempt)))
                    .await;
                let _ = this.update(cx, |screen, cx| {
                    if screen.fingerprint_available
                        && screen.fingerprint_generation == generation
                        && crate::surfaces::is_locked(cx)
                    {
                        screen.begin_fingerprint(cx, generation, attempt + 1);
                    }
                });
            }
        })
        .detach();
    }

    fn render_fingerprint(
        &self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let checking = self.fingerprint_checking;
        let failed = self.fingerprint_failed && !checking;
        let interactive = !checking && !self.is_checking;

        let pulse = if checking {
            window.request_animation_frame();
            let elapsed = self.fingerprint_pulse_start.elapsed().as_secs_f32();
            (elapsed * 3.0).sin() * 0.5 + 0.5
        } else {
            0.0
        };

        let halo_bg = if checking {
            theme.primary().opacity(0.14 + pulse * 0.24)
        } else {
            gpui::transparent_black()
        };

        let button_bg = if checking {
            theme.primary_container()
        } else if failed {
            theme.error_container()
        } else {
            theme.surface_container_high().opacity(0.88)
        };

        let button_hover = if failed {
            theme.state_hover(theme.error_container())
        } else {
            theme.primary_container()
        };

        let button_pressed = if failed {
            theme.state_pressed(theme.error_container())
        } else {
            theme.state_pressed(theme.primary_container())
        };

        let icon_color = if checking {
            theme.on_primary_container()
        } else if failed {
            theme.on_error_container()
        } else {
            theme.primary()
        };

        let sensor = div()
            .flex()
            .items_center()
            .justify_center()
            .p(Spacing::XSmall.rems())
            .when(failed, |wrap| wrap.rounded(Radius::XLarge.rems()))
            .when(!failed, |wrap| wrap.rounded_full())
            .bg(halo_bg)
            .child(
                div()
                    .id("lockscreen-fingerprint")
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(units(size::CONTROL_CENTER_TILE))
                    .when(failed, |btn| btn.rounded(Radius::Large.rems()))
                    .when(!failed, |btn| btn.rounded_full())
                    .bg(button_bg)
                    .transitions(|transitions| transitions.bg(motion::fast_cubic()))
                    .when(interactive, |btn| {
                        btn.cursor_pointer()
                            .hover(move |style| style.bg(button_hover))
                            .active(move |style| style.bg(button_pressed))
                            .on_click(cx.listener(|screen, _, _, cx| {
                                screen.start_fingerprint(cx);
                            }))
                    })
                    .child(
                        svg()
                            .path("fingerprint.svg")
                            .size(IconSize::XLarge.rems())
                            .text_color(icon_color),
                    ),
            );

        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(Spacing::Small.rems())
            .pt(Spacing::XSmall.rems())
            .child(sensor)
            .when_some(self.fingerprint_status.clone(), |col, status| {
                let (pill_bg, pill_fg) = if failed {
                    (
                        theme.error_container().opacity(0.92),
                        theme.on_error_container(),
                    )
                } else {
                    (
                        theme.surface_container_low().opacity(0.78),
                        theme.text().opacity(0.92),
                    )
                };
                col.child(
                    div()
                        .px(Spacing::Large.rems())
                        .py(Spacing::XSmall.rems())
                        .rounded_full()
                        .bg(pill_bg)
                        .font_family(theme.font_family())
                        .text_size(TextSize::XSmall.pixels(theme.font_size))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(pill_fg)
                        .child(status),
                )
            })
            .into_any_element()
    }
}

impl Render for LockScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.blurred_wallpaper.is_none()
            && let Ok(mut guard) = self.fallback_blur_slot.lock()
            && let Some(path) = guard.take()
        {
            self.blurred_wallpaper = Some(path);
        }

        let theme = cx.global::<Theme>().clone();
        let lock_config = cx.global::<LockState>().config.get().lockscreen.clone();

        {
            let app_state = cx.global::<LockState>();
            let track = app_state.mpris.get_current_track();
            if track.has_media {
                let id = format!("{} - {}", track.title, track.artist);
                let raw_pos = track.position_micros.unwrap_or(0).max(0) as u64;

                if self.last_track_key != id || raw_pos != self.last_track_pos_micros {
                    self.last_track_key = id;
                    self.last_track_pos_micros = raw_pos;
                    self.last_track_pos_time = Instant::now();
                }

                let estimated_pos = if track.is_playing {
                    raw_pos + self.last_track_pos_time.elapsed().as_micros() as u64
                } else {
                    raw_pos
                };
                let pos = Duration::from_micros(estimated_pos);

                if let Some(cached_opt) = app_state
                    .lyrics
                    .get_cached_lyrics(&track.title, &track.artist)
                {
                    if let Some(lyrics) = cached_opt.filter(|l| !l.synced_lines.is_empty()) {
                        let active_idx = lyrics
                            .synced_lines
                            .partition_point(|l| l.timestamp <= pos)
                            .saturating_sub(1);

                        if active_idx != self.current_lyric_idx {
                            self.current_lyric_idx = active_idx;
                            self.lyric_change_time = Instant::now();
                        }
                    }
                } else {
                    let dur_secs = track.length_micros.map(|l| (l.max(0) / 1_000_000) as u64);
                    app_state.lyrics.fetch_lyrics_in_background(
                        track.title.clone(),
                        track.artist.clone(),
                        if track.album.is_empty() {
                            None
                        } else {
                            Some(track.album.clone())
                        },
                        dur_secs,
                    );
                }
            }
        }

        let start_time = *self.entry_start_time.get_or_insert_with(Instant::now);
        let elapsed = start_time.elapsed().as_secs_f32() * 1000.0;
        let anim_duration = 600.0;
        let entry_t = (elapsed / anim_duration).min(1.0);
        let eased = 1.0 - (1.0 - entry_t).powi(3);

        if entry_t < 1.0 {
            window.request_animation_frame();
        }

        let lyric_elapsed = self.lyric_change_time.elapsed().as_secs_f32() * 1000.0;
        let lyric_anim_progress = (lyric_elapsed / 300.0).min(1.0);
        if lyric_anim_progress < 1.0 {
            window.request_animation_frame();
        }

        let clock_y = (1.0 - eased) * -28.0;
        let clock_opacity = eased;

        let lyrics_y = (1.0 - eased) * 16.0;
        let lyrics_opacity = eased;

        let user_y = (1.0 - eased) * 36.0;
        let user_opacity = eased;

        let top_bar_opacity = eased;

        let (battery_opt, wifi_icon_opt) = {
            let app_state = cx.global::<LockState>();
            let battery = app_state.power.get_battery();
            let net = app_state.network.get_status();
            let wifi_icon = if net.ethernet_connected {
                Some("ethernet.svg")
            } else if net.wifi_enabled && !net.wifi_ssid.is_empty() {
                if net.wifi_signal > 60 {
                    Some("wifi-high.svg")
                } else if net.wifi_signal > 20 {
                    Some("wifi-low.svg")
                } else {
                    Some("wifi.svg")
                }
            } else if net.wifi_enabled {
                Some("wifi-zero.svg")
            } else {
                None
            };
            (battery, wifi_icon)
        };

        let top_bar = div()
            .absolute()
            .top(Spacing::XXXLarge.rems())
            .right(units(size::CONTROL))
            .flex()
            .flex_row()
            .items_center()
            .gap(Spacing::Large.rems())
            .opacity(top_bar_opacity)
            .when_some(battery_opt, |d, bat| {
                d.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(Spacing::XSmall.rems())
                        .px(Spacing::Small.rems())
                        .py(Spacing::XXSmall.rems())
                        .rounded(Radius::Medium.rems())
                        .bg(theme.success().opacity(0.85))
                        .child(
                            div()
                                .font_family(theme.font_family())
                                .text_size(TextSize::XSmall.pixels(theme.font_size))
                                .font_weight(gpui::FontWeight::BOLD)
                                .text_color(theme.background())
                                .child(bat.percentage.to_string()),
                        )
                        .child(
                            svg()
                                .path(if bat.is_charging {
                                    "battery-charging.svg"
                                } else if bat.percentage <= 15 {
                                    "battery-low.svg"
                                } else if bat.percentage <= 40 {
                                    "battery-medium.svg"
                                } else {
                                    "battery-full.svg"
                                })
                                .size(IconSize::XSmall.rems())
                                .text_color(theme.background()),
                        ),
                )
            })
            .when_some(wifi_icon_opt, |d, icon| {
                d.child(
                    svg()
                        .path(icon)
                        .size(IconSize::Medium.rems())
                        .text_color(theme.text()),
                )
            });

        let content = div()
            .flex()
            .flex_col()
            .justify_between()
            .items_center()
            .size_full()
            .pt(units(size::LAUNCHER_OFFSET))
            .pb(units(size::LAUNCHER_OFFSET))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .opacity(clock_opacity)
                    .mt(px(clock_y))
                    .child(render_clock(&theme, &lock_config)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .w_full()
                    .max_w(units(size::LAUNCHER))
                    .px(Spacing::XXLarge.rems())
                    .opacity(lyrics_opacity)
                    .mt(px(lyrics_y))
                    .child(render_lyrics(
                        &theme,
                        self.current_lyric_idx,
                        lyric_anim_progress,
                        cx,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(Spacing::Medium.rems())
                    .opacity(user_opacity)
                    .mt(px(user_y))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(units(size::PLAYBACK))
                            .h(units(size::PLAYBACK))
                            .rounded_full()
                            .bg(theme.elevated().opacity(0.45))
                            .border_1()
                            .border_color(theme.elevated().opacity(0.35))
                            .child(
                                svg()
                                    .path("user.svg")
                                    .size(IconSize::XLarge.rems())
                                    .text_color(theme.text().opacity(0.95)),
                            ),
                    )
                    .child(
                        div()
                            .font_family(theme.font_family())
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_size(TextSize::Small.pixels(theme.font_size))
                            .text_color(theme.text().opacity(0.9))
                            .child(self.username.clone()),
                    )
                    .child(render_auth_form(
                        &theme,
                        &self.password_input,
                        self.auth_failed,
                        self.is_checking,
                    ))
                    .when(self.fingerprint_available, |col| {
                        col.child(self.render_fingerprint(&theme, window, cx))
                    }),
            );

        div()
            .id("lockscreen-root")
            .key_context("LockScreen")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.is_checking {
                    return;
                }

                let key = event.keystroke.key.as_str();

                match key {
                    "escape" | "Escape" | "esc" | "\u{1b}" => {
                        this.password_input.clear();
                        this.auth_failed = false;
                        cx.notify();
                        return;
                    }
                    _ => {}
                }

                window.focus(&this.focus_handle, cx);

                match key {
                    "enter" | "return" | "numpad_enter" | "kp_enter" | "numpadenter" => {
                        if this.password_input.text().is_empty() {
                            if this.fingerprint_available {
                                this.start_fingerprint(cx);
                            }
                        } else {
                            this.submit_password(cx);
                        }
                    }
                    _ => {
                        if this.password_input.handle_key_down(event, cx) {
                            this.auth_failed = false;
                            cx.notify();
                        }
                    }
                }
            }))
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    window.focus(&this.focus_handle, cx);
                }),
            )
            .relative()
            .w_full()
            .h_full()
            .bg(theme.background())
            .when_some(self.blurred_wallpaper.as_ref(), |this, blur_path| {
                this.child(
                    img(blur_path.clone())
                        .size_full()
                        .absolute()
                        .top_0()
                        .left_0()
                        .object_fit(gpui::ObjectFit::Cover),
                )
            })
            .child(
                div()
                    .size_full()
                    .absolute()
                    .top_0()
                    .left_0()
                    .bg(theme.background().opacity(0.35)),
            )
            .child(top_bar)
            .child(div().relative().size_full().child(content))
            .into_any_element()
    }
}
