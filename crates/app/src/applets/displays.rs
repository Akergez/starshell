use gpui::{
    Context, ElementId, Entity, FocusHandle, Global, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Render, Styled, Subscription, Window, div, prelude::FluentBuilder, svg,
};
use services::AppState;
use ui::components::{Slider, SliderRow, Switch, caption, card, panel};
use ui::theme::Theme;
use ui::tokens::{IconSize, Spacing, TextSize};

use super::common;
use crate::shell::state::ShellState;

#[derive(Default)]
struct LinkedBrightness(bool);

impl Global for LinkedBrightness {}

pub struct DisplaysApplet {
    state: Entity<ShellState>,
    selected: usize,
    focus: FocusHandle,
    _observe: Subscription,
}

impl DisplaysApplet {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state = ShellState::global(cx);
        let observe = cx.observe(&state, |_, _, cx| cx.notify());
        if !cx.has_global::<LinkedBrightness>() {
            cx.set_global(LinkedBrightness::default());
        }
        Self {
            state,
            selected: 0,
            focus: cx.focus_handle(),
            _observe: observe,
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    fn key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let snapshot = self.state.read(cx).snapshot.clone();
        let displays = &snapshot.displays;
        let keyboards = &snapshot.keyboard_backlights;
        let has_sync = displays.len() > 1;
        let sync_offset = usize::from(has_sync);
        let total = displays.len() + sync_offset + keyboards.len();
        if total == 0 {
            return;
        }
        let idx = self.selected.min(total - 1);
        match event.keystroke.key.as_str() {
            "up" => {
                self.selected = (idx as isize - 1).rem_euclid(total as isize) as usize;
                cx.stop_propagation();
                cx.notify();
            }
            "down" => {
                self.selected = (idx + 1) % total;
                cx.stop_propagation();
                cx.notify();
            }
            "left" | "right" => {
                let delta: i32 = if event.keystroke.key == "left" { -5 } else { 5 };
                let service = &cx.global::<AppState>().displays;
                if idx < displays.len() {
                    let current = displays[idx].brightness as i32;
                    let next = (current + delta).clamp(0, 100) as u32;
                    if cx.global::<LinkedBrightness>().0 {
                        service.set_all(next);
                    } else {
                        service.set_brightness(&displays[idx].id, next);
                    }
                } else if idx >= displays.len() + sync_offset
                    && let Some(keyboard) = keyboards.get(idx - displays.len() - sync_offset)
                {
                    service.step_keyboard_brightness(&keyboard.id, delta);
                }
                ShellState::refresh_now(cx);
                cx.stop_propagation();
                cx.notify();
            }
            "space" | "enter" if has_sync => {
                let linked = &mut cx.global_mut::<LinkedBrightness>().0;
                *linked = !*linked;
                cx.stop_propagation();
                cx.refresh_windows();
            }
            _ => {}
        }
    }
}

impl Render for DisplaysApplet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>().clone();
        let snapshot = &self.state.read(cx).snapshot;
        let displays = snapshot.displays.clone();
        let keyboard_backlights = snapshot.keyboard_backlights.clone();
        let linked = cx.global::<LinkedBrightness>().0;
        let small = TextSize::Small.pixels(theme.font_size);

        let has_sync = displays.len() > 1;
        let sync_offset = usize::from(has_sync);
        let total = displays.len() + sync_offset + keyboard_backlights.len();
        let selected = self.selected.min(total.saturating_sub(1));
        panel(&theme)
            .id("displays-applet")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .w_full()
            .when(displays.is_empty(), |panel| {
                panel.child(caption(&theme, "No display supports brightness control"))
            })
            .children(displays.iter().enumerate().map(|(index, display)| {
                let id = display.id.clone();
                card(&theme)
                    .w_full()
                    .border_1()
                    .border_color(if index == selected {
                        theme.primary()
                    } else {
                        gpui::transparent_black()
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(Spacing::Small.rems())
                            .child(
                                svg()
                                    .path("monitor.svg")
                                    .flex_shrink_0()
                                    .size(IconSize::Medium.rems())
                                    .text_color(theme.text_muted()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().truncate().child(display.name.clone()))
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(small)
                                            .text_color(theme.text_muted())
                                            .child(display.connector.clone()),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(small)
                                    .text_color(theme.text_muted())
                                    .child(display.backend.label()),
                            ),
                    )
                    .child(SliderRow::new(
                        SliderRow::icon(&theme, "sun.svg"),
                        "Brightness",
                        Slider::new(ElementId::named_usize("display-brightness", index)).on_change(
                            move |fraction, _, cx| {
                                let percent = (fraction * 100.0).round() as u32;
                                let displays = &cx.global::<AppState>().displays;
                                if cx.global::<LinkedBrightness>().0 {
                                    displays.set_all(percent);
                                } else {
                                    displays.set_brightness(&id, percent);
                                }
                                ShellState::refresh_now(cx);
                            },
                        ),
                        display.brightness.min(100) as f32 / 100.0,
                    ))
            }))
            .when(has_sync, |panel| {
                panel.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(Spacing::Medium.rems())
                        .px(Spacing::Small.rems())
                        .py(Spacing::XSmall.rems())
                        .rounded(ui::tokens::Radius::Medium.rems())
                        .border_1()
                        .border_color(if selected == displays.len() {
                            theme.primary()
                        } else {
                            gpui::transparent_black()
                        })
                        .child("Change brightness together")
                        .child(Switch::new("displays-linked").checked(linked).on_click(
                            |_, _, cx| {
                                let linked = &mut cx.global_mut::<LinkedBrightness>().0;
                                *linked = !*linked;
                                cx.refresh_windows();
                            },
                        )),
                )
            })
            .children(keyboard_backlights.iter().enumerate().map(|(index, keyboard)| {
                card(&theme)
                    .w_full()
                    .border_1()
                    .border_color(if displays.len() + sync_offset + index == selected {
                        theme.primary()
                    } else {
                        gpui::transparent_black()
                    })
                    .child(common::keyboard_backlight_row(&theme, keyboard))
            }))
    }
}
