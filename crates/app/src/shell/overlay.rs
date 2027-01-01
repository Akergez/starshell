use gpui::{
    AnyView, App, Context, Entity, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    MouseButton, ParentElement, Pixels, Render, StatefulInteractiveElement, Styled, Subscription,
    Window, div, prelude::FluentBuilder, px,
};
use services::{BarEdge, BarMode, ClipboardPosition};
use ui::components::fade_in;
use ui::theme::Theme;
use ui::tokens::{Spacing, size, units_to_pixels};

use super::state::ShellState;
use super::{Shell, Surface};
use crate::applets::{self, AppletKind};

pub struct Content {
    pub view: AnyView,
    pub focus: Option<FocusHandle>,
}

pub struct Overlay {
    state: Entity<ShellState>,
    surface: Surface,
    anchor: Option<Pixels>,
    content: Content,
    focus: FocusHandle,
    generation: usize,
    _activation: Subscription,
    _observe: Subscription,
}

impl Overlay {
    pub fn new(
        surface: Surface,
        anchor: Option<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let state = ShellState::global(cx);
        let observe = cx.observe(&state, |overlay, _, cx| {
            if overlay.surface == Surface::Launcher {
                cx.notify();
            }
        });
        let content = applets::build(surface, window, cx);
        let focus = cx.focus_handle();
        let activation = cx.observe_window_activation(window, |overlay, window, cx| {
            if window.is_window_active() && !overlay.focus.contains_focused(window, cx) {
                overlay.request_focus(window, cx);
            }
        });
        let overlay = Self {
            state,
            surface,
            anchor,
            content,
            focus,
            generation: 0,
            _activation: activation,
            _observe: observe,
        };
        overlay.request_focus(window, cx);
        overlay
    }

    pub fn show(
        &mut self,
        surface: Surface,
        anchor: Option<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.surface != surface {
            self.content = applets::build(surface, window, cx);
            self.generation += 1;
        }
        self.surface = surface;
        self.anchor = anchor;
        self.request_focus(window, cx);
        cx.notify();
    }

    pub fn anchor(&self) -> Option<Pixels> {
        self.anchor
    }

    fn request_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.content.focus.as_ref().unwrap_or(&self.focus);
        window.focus(focus, cx);
    }

    fn width(&self, font_size: f32, cx: &App) -> Pixels {
        let units = match self.surface {
            Surface::Applet(kind) => kind.width(),
            Surface::Launcher => {
                let bar = &cx.global::<services::AppState>().config.get().bar;
                if bar.mode == BarMode::Launcher {
                    let snapshot = &self.state.read(cx).snapshot;
                    crate::applets::launcher::unified_width_units(&bar.layout, snapshot)
                } else {
                    size::LAUNCHER
                }
            }
            Surface::Polkit => size::PANEL,
        };
        units_to_pixels(units, font_size)
    }

    fn scale(&self, cx: &App) -> f32 {
        cx.global::<services::AppState>()
            .config
            .get()
            .ui
            .clamped_panel_scale()
    }
}

pub fn horizontal_offset(
    anchor: Option<Pixels>,
    width: Pixels,
    viewport: Pixels,
    inset: Pixels,
) -> Pixels {
    let max = (viewport - width - inset).max(inset);
    match anchor {
        Some(anchor) => (anchor - width / 2.0).clamp(inset, max),
        None => max,
    }
}

pub fn centered_clipboard_top(viewport_height: Pixels, font_size: f32, inset: Pixels) -> Pixels {
    let estimated_height = units_to_pixels(size::APPLET_HEIGHT + 140.0, font_size);
    let max_available = (viewport_height - inset * 2.0).max(px(0.0));
    let target_height = estimated_height.min(max_available);
    ((viewport_height - target_height) / 2.0).max(inset)
}

impl Render for Overlay {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>();
        let font_size = theme.font_size * self.scale(cx);
        window.set_rem_size(px(font_size));
        let viewport = window.viewport_size();
        let app_config = cx.global::<services::AppState>().config.get();
        let bar = app_config.bar.clone();
        let clipboard_centered = self.surface == Surface::Applet(AppletKind::Clipboard)
            && app_config.clipboard.position == ClipboardPosition::Center;
        let hidden_bar = if bar.autohide {
            units_to_pixels(bar.clamped_height() - size::BAR_HIDDEN_STRIP, font_size)
        } else {
            px(0.0)
        };
        let gap = Spacing::Medium.pixels(font_size);
        let applet_gap = gap + hidden_bar;
        let inset = Spacing::XLarge.pixels(font_size);
        let width = self
            .width(font_size, cx)
            .min((viewport.width - inset * 2.0).max(px(0.0)));
        let bottom = Shell::bar_position(cx) == BarEdge::Bottom;
        let center_top = centered_clipboard_top(viewport.height, font_size, inset);
        let max_height = match self.surface {
            Surface::Launcher => {
                (viewport.height - units_to_pixels(size::LAUNCHER_OFFSET, font_size) - inset)
                    .max(px(0.0))
            }
            _ if clipboard_centered => (viewport.height - center_top - inset).max(px(0.0)),
            _ => (viewport.height - gap - hidden_bar - inset).max(px(0.0)),
        };
        let content = fade_in(
            ("overlay-content", self.generation),
            if self.surface == Surface::Launcher {
                div()
                    .id("overlay-scroll")
                    .w(width)
                    .max_h(max_height)
                    .child(self.content.view.clone())
            } else {
                div()
                    .id("overlay-scroll")
                    .w(width)
                    .max_h(max_height)
                    .overflow_y_scroll()
                    .child(self.content.view.clone())
            },
        );

        let positioned = div()
            .absolute()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(content);
        let positioned = match self.surface {
            Surface::Polkit => positioned
                .top((viewport.height / 3.0).max(gap))
                .left(((viewport.width - width) / 2.0).max(px(0.0))),
            Surface::Launcher => positioned
                .top(units_to_pixels(size::LAUNCHER_OFFSET, font_size))
                .left(((viewport.width - width) / 2.0).max(inset)),
            Surface::Applet(AppletKind::Clipboard) if clipboard_centered => positioned
                .top(center_top)
                .left(((viewport.width - width) / 2.0).max(inset)),
            Surface::Applet(kind) => positioned
                .left(horizontal_offset(
                    self.anchor.or_else(|| kind.default_anchor(viewport.width)),
                    width,
                    viewport.width,
                    inset,
                ))
                .when(bottom, |element| element.bottom(applet_gap))
                .when(!bottom, |element| element.top(applet_gap)),
        };

        div()
            .id("overlay")
            .track_focus(&self.focus)
            .size_full()
            .font_family(theme.font_family())
            .text_size(px(font_size))
            .text_color(theme.text())
            .on_key_down(cx.listener(|overlay, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && overlay.surface != Surface::Polkit {
                    Shell::close(cx);
                    cx.stop_propagation();
                }
            }))
            .when(self.surface != Surface::Polkit, |element| {
                element
                    .on_mouse_down(MouseButton::Left, |_, _, cx| Shell::close(cx))
                    .on_mouse_down(MouseButton::Right, |_, _, cx| Shell::close(cx))
            })
            .child(positioned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applets_follow_the_click_and_stay_on_screen() {
        let inset = px(16.0);
        assert_eq!(
            horizontal_offset(Some(px(500.0)), px(200.0), px(1000.0), inset),
            px(400.0)
        );
        assert_eq!(
            horizontal_offset(Some(px(10.0)), px(200.0), px(1000.0), inset),
            inset
        );
        assert_eq!(
            horizontal_offset(Some(px(990.0)), px(200.0), px(1000.0), inset),
            px(784.0)
        );
        assert_eq!(
            horizontal_offset(None, px(200.0), px(1000.0), inset),
            px(784.0)
        );
    }

    #[test]
    fn centered_clipboard_top_centers_and_clamps_to_inset() {
        let inset = px(16.0);
        let top = centered_clipboard_top(px(1080.0), 12.0, inset);
        assert!(
            top > px(200.0) && top < px(350.0),
            "unexpected top: {top:?}"
        );

        let small_top = centered_clipboard_top(px(400.0), 15.0, inset);
        assert_eq!(small_top, inset);
    }
}
