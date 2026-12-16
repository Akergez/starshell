mod icons;

use gpui::{
    App, Context, DisplayId, DurationWithEasing, ElementId, Entity, FontWeight, Hsla,
    InteractiveElement, IntoElement, MouseButton, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Task, Window, div, img,
    prelude::FluentBuilder, svg,
};
use services::{AppState, BarConfig, BarEdge, BarLayout, BarModule};
use ui::theme::Theme;
use ui::tokens::{IconSize, Spacing, TextSize, motion, size, units};

use crate::applets::registry::{self, BarContext};
use crate::shell::state::{ShellState, Snapshot};
use crate::shell::{Shell, Surface};

pub use icons::{battery_icon, network_icon, volume_icon};

pub struct Bar {
    display: Option<DisplayId>,
    state: Entity<ShellState>,
    revealed: bool,
    pointer_inside: bool,
    drag: Option<Task<()>>,
    applied_region: Option<(bool, gpui::Size<gpui::Pixels>)>,
    hide: Option<Task<()>>,
    _observe: Subscription,
    _bounds: Subscription,
}

fn autohide_enabled(cx: &App) -> bool {
    cx.global::<AppState>().config.get().bar.autohide
}

impl Bar {
    pub fn new(display: Option<DisplayId>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = ShellState::global(cx);
        let observe = cx.observe(&state, |_, _, cx| cx.notify());
        let bounds = cx.observe_window_bounds(window, Self::apply_input_region);
        cx.defer_in(window, |bar: &mut Bar, window, cx| {
            bar.sync_visibility(window, cx)
        });
        Self {
            display,
            state,
            revealed: !autohide_enabled(cx),
            pointer_inside: false,
            drag: None,
            applied_region: None,
            hide: None,
            _observe: observe,
            _bounds: bounds,
        }
    }

    fn apply_input_region(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let full = self.revealed || !autohide_enabled(cx);
        let viewport = window.viewport_size();
        if self.applied_region == Some((full, viewport)) {
            return;
        }
        self.applied_region = Some((full, viewport));
        if full {
            window.set_input_region(None);
            return;
        }
        let strip =
            ui::tokens::units_to_pixels(size::BAR_HIDDEN_STRIP, cx.global::<Theme>().font_size)
                .ceil()
                .min(viewport.height);
        let top = match Shell::bar_position(cx) {
            BarEdge::Top => gpui::px(0.0),
            BarEdge::Bottom => viewport.height - strip,
        };
        window.set_input_region(Some(&[gpui::Bounds {
            origin: gpui::point(gpui::px(0.0), top),
            size: gpui::size(viewport.width, strip),
        }]));
    }

    fn set_revealed(&mut self, revealed: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.revealed != revealed {
            self.revealed = revealed;
            cx.notify();
        }
        self.apply_input_region(window, cx);
    }

    fn hovered(&mut self, hovered: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.pointer_inside = hovered && window.is_window_hovered();
        self.sync_visibility(window, cx);
    }

    fn drag_entered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.drag.is_some() {
            return;
        }
        let delay = std::time::Duration::from_millis(
            cx.global::<AppState>().config.get().bar.autohide_delay_ms,
        );
        self.drag = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(delay).await;
                let ended = this.update_in(cx, |bar: &mut Bar, window, cx| {
                    if cx.has_active_drag() {
                        return false;
                    }
                    bar.drag = None;
                    bar.sync_visibility(window, cx);
                    true
                });
                if ended.unwrap_or(true) {
                    break;
                }
            }
        }));
        self.sync_visibility(window, cx);
    }

    pub(crate) fn sync_visibility(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !autohide_enabled(cx) {
            self.hide = None;
            self.set_revealed(true, window, cx);
            return;
        }
        if self.pointer_inside || self.drag.is_some() || Shell::current(cx).is_some() {
            self.hide = None;
            self.set_revealed(true, window, cx);
            return;
        }
        self.apply_input_region(window, cx);
        if !self.revealed || self.hide.is_some() {
            return;
        }
        let delay = std::time::Duration::from_millis(
            cx.global::<AppState>().config.get().bar.autohide_delay_ms,
        );
        self.hide = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update_in(cx, |bar: &mut Bar, window, cx| {
                bar.hide = None;
                if !bar.pointer_inside && bar.drag.is_none() && Shell::current(cx).is_none() {
                    bar.set_revealed(false, window, cx);
                }
            });
        }));
    }
}

pub(crate) struct Chip {
    id: ElementId,
    icon: Option<SharedString>,
    icon_color: Option<Hsla>,
    image: Option<std::path::PathBuf>,
    label: Option<SharedString>,
    selected: bool,
    max_width: Option<f32>,
}

impl gpui::prelude::FluentBuilder for Chip {}

impl Chip {
    pub(crate) fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            icon: None,
            icon_color: None,
            image: None,
            label: None,
            selected: false,
            max_width: None,
        }
    }

    pub(crate) fn icon(mut self, icon: impl Into<SharedString>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    pub(crate) fn icon_color(mut self, color: Hsla) -> Self {
        self.icon_color = Some(color);
        self
    }

    pub(crate) fn image(mut self, path: Option<std::path::PathBuf>) -> Self {
        self.image = path;
        self
    }

    pub(crate) fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub(crate) fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub(crate) fn max_width(mut self, width: f32) -> Self {
        self.max_width = Some(width);
        self
    }

    pub(crate) fn render(self, theme: &Theme) -> gpui::Stateful<gpui::Div> {
        let base = if self.selected {
            theme.secondary_container()
        } else {
            gpui::transparent_black()
        };
        let hover = if self.selected {
            theme.state_hover(base)
        } else {
            theme.state_hover(theme.surface_container_high())
        };
        let active = if self.selected {
            theme.state_pressed(base)
        } else {
            theme.state_pressed(theme.surface_container_high())
        };
        let foreground = if self.selected {
            theme.on_secondary_container()
        } else {
            theme.text()
        };
        div()
            .id(self.id)
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(Spacing::XSmall.rems())
            .h(units(size::BAR_CHIP))
            .min_w(units(size::BAR_CHIP))
            .justify_center()
            .px(Spacing::Medium.rems())
            .rounded_full()
            .bg(base)
            .text_color(foreground)
            .text_size(TextSize::Small.pixels(theme.font_size))
            .font_weight(if self.selected {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .active(move |style| style.bg(active))
            .transitions(|transitions| {
                transitions
                    .bg(motion::fast_cubic())
                    .text_color(motion::fast_cubic())
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when_some(self.max_width, |chip, width| chip.max_w(units(width)))
            .when_some(self.image, |chip, path| {
                chip.child(img(path).flex_shrink_0().size(IconSize::Medium.rems()))
            })
            .when_some(self.icon, |chip, icon| {
                chip.child(
                    svg()
                        .path(icon)
                        .flex_shrink_0()
                        .size(IconSize::Small.rems())
                        .text_color(self.icon_color.unwrap_or(foreground)),
                )
            })
            .when_some(self.label, |chip, label| {
                chip.child(div().min_w_0().truncate().child(label))
            })
    }
}

impl Bar {
    fn section(
        &self,
        modules: &[BarModule],
        snapshot: &Snapshot,
        theme: &Theme,
        current: Option<Surface>,
        cx: &App,
    ) -> gpui::Div {
        let ctx = BarContext {
            display: self.display,
            snapshot,
            theme,
            current,
        };
        div()
            .flex()
            .items_center()
            .gap(Spacing::XSmall.rems())
            .children(
                modules
                    .iter()
                    .filter_map(|module| registry::applet(*module).render_bar(&ctx, cx)),
            )
    }
}

impl Render for Bar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>();
        let config = cx.global::<AppState>().config.get();
        let bar: &BarConfig = &config.bar;
        let snapshot = self.state.read(cx).snapshot.clone();
        let current = Shell::current(cx);
        let bottom = bar.edge == BarEdge::Bottom;
        let start = self.section(
            &BarLayout::resolve(&bar.layout.left),
            &snapshot,
            theme,
            current,
            cx,
        );
        let center = self.section(
            &BarLayout::resolve(&bar.layout.middle),
            &snapshot,
            theme,
            current,
            cx,
        );
        let end = self.section(
            &BarLayout::resolve(&bar.layout.right),
            &snapshot,
            theme,
            current,
            cx,
        );

        let hidden_offset = if self.revealed || !bar.autohide {
            0.0
        } else if bottom {
            bar.clamped_height()
        } else {
            -bar.clamped_height()
        };

        let content = div()
            .id("bar-content")
            .relative()
            .size_full()
            .top(units(hidden_offset))
            .transitions(|transitions| {
                transitions.top(ui::tokens::motion::BAR.with_easing(motion::ease_out_cubic))
            })
            .flex()
            .items_center()
            .justify_between()
            .px(Spacing::Medium.rems())
            .bg(theme.surface_container_low())
            .when(!bottom, |bar| bar.border_b_1())
            .when(bottom, |bar| bar.border_t_1())
            .border_color(theme.outline_variant())
            .font_family(theme.font_family())
            .text_size(TextSize::Small.pixels(theme.font_size))
            .text_color(theme.text())
            .on_mouse_down(MouseButton::Left, |_, _, cx| Shell::close(cx))
            .child(start)
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(center),
            )
            .child(end);

        div()
            .id("bar")
            .size_full()
            .overflow_hidden()
            .on_mouse_move(cx.listener(|bar, _, window, cx| {
                if cx.has_active_drag() {
                    bar.drag_entered(window, cx);
                } else if !bar.pointer_inside {
                    bar.hovered(true, window, cx);
                }
            }))
            .on_hover(
                cx.listener(|bar, hovered: &bool, window, cx| bar.hovered(*hovered, window, cx)),
            )
            .child(content)
    }
}
