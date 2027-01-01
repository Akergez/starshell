use crate::theme::Theme;
use crate::tokens::{Radius, Spacing, TextSize, motion, units};
use gpui::{
    Animation, AnimationExt, Div, ElementId, FontWeight, IntoElement, ParentElement, SharedString,
    Styled, div,
};

pub fn panel(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(Spacing::Large.rems())
        .p(Spacing::XLarge.rems())
        .bg(theme.surface_container_low())
        .border_1()
        .border_color(theme.outline_variant())
        .rounded(Radius::XLarge.rems())
        .text_color(theme.text())
        .font_family(theme.font_family())
        .text_size(theme.font_size())
}

pub fn card(theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(Spacing::Small.rems())
        .p(Spacing::Large.rems())
        .bg(theme.surface_container_high())
        .rounded(Radius::Large.rems())
}

pub fn divider(theme: &Theme) -> Div {
    div()
        .flex_shrink_0()
        .w_full()
        .h(Spacing::Hairline.rems())
        .bg(theme.outline_variant())
}

pub fn vertical_divider(theme: &Theme) -> Div {
    div()
        .flex_shrink_0()
        .h_full()
        .w(Spacing::Hairline.rems())
        .bg(theme.outline_variant())
}

pub fn caption(theme: &Theme, text: impl Into<SharedString>) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(TextSize::Small.rems())
        .text_color(theme.text_muted())
        .child(text.into())
}

pub fn section_label(theme: &Theme, text: impl Into<SharedString>) -> Div {
    caption(theme, text)
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme.primary())
}

pub fn reveal(id: impl Into<ElementId>, content: impl IntoElement) -> impl IntoElement {
    let offset = Spacing::Medium.value();
    div().child(content).with_animation(
        id,
        Animation::new(motion::EXPRESSIVE_SPATIAL).with_easing(motion::ease_out_back),
        move |element, progress| {
            element
                .opacity(progress.clamp(0.0, 1.0))
                .relative()
                .top(units(-offset * (1.0 - progress)))
        },
    )
}

pub fn fade_in(id: impl Into<ElementId>, content: impl IntoElement) -> impl IntoElement {
    let offset = Spacing::XSmall.value();
    div().w_full().child(content).with_animation(
        id,
        Animation::new(motion::APPEAR).with_easing(motion::ease_out_cubic),
        move |element, progress| {
            element
                .opacity(progress)
                .relative()
                .top(units(-offset * (1.0 - progress)))
        },
    )
}

pub fn fade_out(id: impl Into<ElementId>, content: impl IntoElement) -> impl IntoElement {
    let offset = Spacing::Medium.value();
    div().w_full().child(content).with_animation(
        id,
        Animation::new(motion::FAST).with_easing(motion::ease_out_cubic),
        move |element, progress| {
            element
                .opacity(1.0 - progress)
                .relative()
                .top(units(-offset * progress))
        },
    )
}
