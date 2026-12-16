use gpui::{AnyElement, Context, FontWeight, IntoElement, ParentElement, Styled, div, svg};
use services::SystemService;
use ui::components::{Button, ButtonVariant, IconButton};
use ui::theme::Theme;
use ui::tokens::{IconSize, Spacing, TextSize};

use super::{ControlCenter, Expanded};
use crate::bar::battery_icon;
use crate::shell::state::Snapshot;
use crate::shell::Shell;

pub const HEADER_ACTIONS: usize = 2;

pub fn trigger_header(
    index: usize,
    center: &mut ControlCenter,
    cx: &mut Context<ControlCenter>,
) {
    match index {
        0 => Shell::open_settings(cx),
        1 => center.toggle_expanded(Expanded::Power, cx),
        _ => {}
    }
}

pub fn trigger_power(index: usize, cx: &mut Context<ControlCenter>) {
    let action = match index {
        0 => PowerAction::Sleep,
        1 => PowerAction::Reboot,
        2 => PowerAction::PowerOff,
        _ => return,
    };
    Shell::close(cx);
    action.run();
}

pub fn render(
    snapshot: &Snapshot,
    theme: &Theme,
    expanded: Option<Expanded>,
    focused_header: Option<usize>,
    cx: &mut Context<ControlCenter>,
) -> AnyElement {
    let (icon, color, title, subtitle) = match snapshot.battery {
        Some(battery) => {
            let color = if battery.is_critical() {
                theme.error()
            } else if battery.is_charging {
                theme.success()
            } else if battery.is_low() {
                theme.warning()
            } else {
                theme.text()
            };
            let subtitle = battery.remaining_label().unwrap_or_else(|| {
                if battery.is_full {
                    "Fully charged".to_string()
                } else if battery.is_charging {
                    "Charging".to_string()
                } else {
                    "On battery".to_string()
                }
            });
            (
                battery_icon(&battery),
                color,
                format!("{}%", battery.percentage),
                subtitle,
            )
        }
        None => (
            "battery.svg",
            theme.text_muted(),
            "AC".to_string(),
            "No battery".to_string(),
        ),
    };

    let wrap_btn = |index: usize, btn: IconButton| {
        div()
            .rounded_full()
            .border_1()
            .border_color(if focused_header == Some(index) {
                theme.primary()
            } else {
                gpui::transparent_black()
            })
            .child(btn)
    };

    div()
        .flex()
        .items_center()
        .w_full()
        .gap(Spacing::Small.rems())
        .child(
            div()
                .flex()
                .items_center()
                .gap(Spacing::Small.rems())
                .px(Spacing::Medium.rems())
                .py(Spacing::XSmall.rems())
                .rounded_full()
                .bg(theme.surface_container_high())
                .child(
                    svg()
                        .path(icon)
                        .flex_shrink_0()
                        .size(IconSize::Medium.rems())
                        .text_color(color),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(TextSize::Small.pixels(theme.font_size))
                .text_color(theme.text_muted())
                .child(subtitle),
        )
        .child(wrap_btn(
            0,
            IconButton::new("settings-button", "settings.svg")
                .variant(ButtonVariant::Secondary)
                .tooltip("Settings")
                .on_click(|_, _, cx| Shell::open_settings(cx)),
        ))
        .child(wrap_btn(
            1,
            IconButton::new("power-button", "power.svg")
                .variant(ButtonVariant::Secondary)
                .selected(expanded == Some(Expanded::Power))
                .tooltip("Power")
                .on_click(cx.listener(|this, _, _, cx| this.toggle_expanded(Expanded::Power, cx))),
        ))
        .into_any_element()
}

#[derive(Clone, Copy)]
enum PowerAction {
    Sleep,
    Reboot,
    PowerOff,
}

impl PowerAction {
    fn run(self) {
        services::spawn_tokio(async move {
            let result = match self {
                Self::Sleep => SystemService::suspend().await,
                Self::Reboot => SystemService::reboot().await,
                Self::PowerOff => SystemService::poweroff().await,
            };
            if let Err(error) = result {
                services::log_error!("Power", "{error}");
            }
        });
    }
}

pub fn power_actions(
    theme: &Theme,
    selected: usize,
    _cx: &mut Context<ControlCenter>,
) -> AnyElement {
    let action = |idx: usize,
                  id: &'static str,
                  icon: &'static str,
                  label: &'static str,
                  variant: ButtonVariant,
                  action: PowerAction| {
        div()
            .flex_1()
            .min_w_0()
            .rounded(ui::tokens::Radius::Medium.rems())
            .border_1()
            .border_color(if idx == selected {
                theme.primary()
            } else {
                gpui::transparent_black()
            })
            .child(
                Button::new(id)
                    .icon(icon)
                    .label(label)
                    .variant(variant)
                    .w_full(true)
                    .on_click(move |_, _, cx| {
                        Shell::close(cx);
                        action.run();
                    }),
            )
    };
    div()
        .flex()
        .w_full()
        .gap(Spacing::Small.rems())
        .text_color(theme.text())
        .child(action(
            0,
            "power-sleep",
            "moon.svg",
            "Sleep",
            ButtonVariant::Secondary,
            PowerAction::Sleep,
        ))
        .child(action(
            1,
            "power-reboot",
            "rotate-ccw.svg",
            "Reboot",
            ButtonVariant::Secondary,
            PowerAction::Reboot,
        ))
        .child(action(
            2,
            "power-off",
            "power.svg",
            "Power off",
            ButtonVariant::Danger,
            PowerAction::PowerOff,
        ))
        .into_any_element()
}
