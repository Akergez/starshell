use gpui::{AnyElement, Context, ElementId, IntoElement, ParentElement, Styled, Window, div};
use services::{AppState, IpcCommand, LockScreenConfig};
use ui::theme::Theme;
use ui::tokens::Spacing;

use super::SettingsView;
use super::common::{
    card, control_row, heading, hero_header, pill_button, row_divider, slider_row, toggle_row,
};
use crate::settings::Settings;

pub struct LockScreenView;

const MAX_TIMEOUT_SECS: f32 = 3600.0;
const TIMEOUT_STEP_SECS: f32 = 5.0;

impl LockScreenView {
    pub fn new() -> Self {
        Self
    }
}

fn timeout_row(
    id: &'static str,
    title: &str,
    seconds: u64,
    timeout: fn(&mut LockScreenConfig) -> &mut u64,
    theme: &Theme,
    cx: &Context<Settings>,
) -> AnyElement {
    let display = match (seconds / 60, seconds % 60) {
        (0, 0) => String::from("Disabled"),
        (0, seconds) => format!("{seconds} s"),
        (minutes, 0) => format!("{minutes} min"),
        (minutes, seconds) => format!("{minutes} min {seconds} s"),
    };
    let position = (seconds as f32 / MAX_TIMEOUT_SECS).min(1.0).sqrt();
    let update = cx.listener(move |_, fraction: &f32, _, cx| {
        let seconds = ((fraction.clamp(0.0, 1.0).powi(2) * MAX_TIMEOUT_SECS / TIMEOUT_STEP_SECS)
            .round()
            * TIMEOUT_STEP_SECS) as u64;
        if !cx.has_global::<AppState>() {
            return;
        }
        let config = &cx.global::<AppState>().config;
        let mut current = config.get().lockscreen.clone();
        if *timeout(&mut current) == seconds {
            return;
        }
        match config.update(|cfg| *timeout(&mut cfg.lockscreen) = seconds) {
            Ok(()) => {
                services::spawn_blocking(|| {
                    if let Err(error) =
                        services::send_ipc_command("starshell-lock", &IpcCommand::ReloadConfig)
                    {
                        services::log_warn!("Settings", "Failed to notify starshell-lock: {error}");
                    }
                });
            }
            Err(error) => services::log_warn!("Settings", "Failed to save idle timeout: {error}"),
        }
        cx.notify();
    });
    slider_row(
        ElementId::Name(id.into()),
        title,
        &display,
        position,
        theme,
        move |fraction, window, cx| update(&fraction, window, cx),
    )
}

impl Default for LockScreenView {
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsView for LockScreenView {
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn render(&mut self, _window: &mut Window, cx: &mut Context<Settings>) -> AnyElement {
        let theme = cx.global::<Theme>().clone();
        let config = if cx.has_global::<AppState>() {
            cx.global::<AppState>().config.get()
        } else {
            Default::default()
        };

        let time_presets = [("%H:%M", "24h (14:30)"), ("%I:%M %p", "12h (02:30 PM)")];

        let date_presets = [
            ("%A, %B %e, %Y", "%A, %B %e, %Y"),
            ("%d/%m/%Y", "DD/MM/YYYY"),
            ("%Y-%m-%d", "YYYY-MM-DD"),
        ];

        div()
            .flex()
            .flex_col()
            .gap(Spacing::XLarge.rems())
            .w_full()
            .min_w_0()
            // Hero Header
            .child(hero_header(
                "lock.svg",
                &String::from("Lock Screen"),
                &String::from(
                    "Configure idle timers, clock format, and authentication screen controls.",
                ),
                &theme,
            ))
            // Behavior Card
            .child(
                card(&theme)
                    .child(heading(&String::from("General"), &theme))
                    .child(timeout_row(
                        "slider-lock-timeout",
                        "Lock After",
                        config.lockscreen.lock_timeout,
                        |lockscreen| &mut lockscreen.lock_timeout,
                        &theme,
                        cx,
                    ))
                    .child(row_divider(&theme))
                    .child(timeout_row(
                        "slider-monitor-off-timeout",
                        "Turn Off Monitors After",
                        config.lockscreen.monitor_off_timeout,
                        |lockscreen| &mut lockscreen.monitor_off_timeout,
                        &theme,
                        cx,
                    ))
                    .child(row_divider(&theme))
                    .child(toggle_row(
                        ElementId::Name("lock-show-clock-toggle".into()),
                        &String::from("Show Clock"),
                        Some(&String::from("Shows time and date in screen center.")),
                        config.lockscreen.show_clock,
                        &theme,
                        cx.listener(|_this, _, _, cx| {
                            if cx.has_global::<AppState>() {
                                let _ = cx.global::<AppState>().config.update(|cfg| {
                                    cfg.lockscreen.show_clock = !cfg.lockscreen.show_clock;
                                });
                            }
                            cx.notify();
                        }),
                    ))
                    .child(row_divider(&theme))
                    .child(toggle_row(
                        ElementId::Name("lock-show-media-toggle".into()),
                        &String::from("Media Player"),
                        Some(&String::from(
                            "Shows MPRIS controls and lyrics on lockscreen.",
                        )),
                        config.lockscreen.show_media_player,
                        &theme,
                        cx.listener(|_this, _, _, cx| {
                            if cx.has_global::<AppState>() {
                                let _ = cx.global::<AppState>().config.update(|cfg| {
                                    cfg.lockscreen.show_media_player =
                                        !cfg.lockscreen.show_media_player;
                                });
                            }
                            cx.notify();
                        }),
                    )),
            )
            // Time & Date Formats Card
            .child(
                card(&theme)
                    .child(heading(&String::from("Time & Date Formats"), &theme))
                    .child(control_row(
                        &String::from("Time Format"),
                        Some(&String::from(
                            "Chrono syntax (e.g. %H:%M for 24h, %I:%M %p for 12h).",
                        )),
                        div().flex().gap(Spacing::Small.rems()).children(
                            time_presets
                                .into_iter()
                                .enumerate()
                                .map(|(idx, (fmt, label))| {
                                    let is_selected = config.lockscreen.time_format == fmt;
                                    let fmt_str = fmt.to_string();
                                    pill_button(
                                        ElementId::NamedInteger("time-fmt-pill".into(), idx as u64),
                                        label,
                                        is_selected,
                                        &theme,
                                        cx.listener(move |_this, _, _, cx| {
                                            if cx.has_global::<AppState>() {
                                                let target = fmt_str.clone();
                                                let _ =
                                                    cx.global::<AppState>().config.update(|cfg| {
                                                        cfg.lockscreen.time_format = target;
                                                    });
                                            }
                                            cx.notify();
                                        }),
                                    )
                                }),
                        ),
                        &theme,
                    ))
                    .child(row_divider(&theme))
                    .child(control_row(
                        &String::from("Date Format"),
                        Some(&String::from(
                            "Chrono syntax for date below the main clock.",
                        )),
                        div().flex().gap(Spacing::Small.rems()).children(
                            date_presets
                                .into_iter()
                                .enumerate()
                                .map(|(idx, (fmt, label))| {
                                    let is_selected = config.lockscreen.date_format == fmt;
                                    let fmt_str = fmt.to_string();
                                    pill_button(
                                        ElementId::NamedInteger("date-fmt-pill".into(), idx as u64),
                                        label,
                                        is_selected,
                                        &theme,
                                        cx.listener(move |_this, _, _, cx| {
                                            if cx.has_global::<AppState>() {
                                                let target = fmt_str.clone();
                                                let _ =
                                                    cx.global::<AppState>().config.update(|cfg| {
                                                        cfg.lockscreen.date_format = target;
                                                    });
                                            }
                                            cx.notify();
                                        }),
                                    )
                                }),
                        ),
                        &theme,
                    )),
            )
            .into_any_element()
    }
}
