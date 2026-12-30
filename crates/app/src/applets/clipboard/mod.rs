mod model;
mod worker;

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{
    AnyElement, Context, ElementId, FocusHandle, Global, InteractiveElement, IntoElement,
    KeyDownEvent, ParentElement, Render, ScrollHandle, StatefulInteractiveElement, Styled, Task,
    Window, div, img, prelude::FluentBuilder, svg,
};
use model::{ClipboardModel, ClipboardTab};
use services::{AppState, FocusedWindowTarget, clipboard::ClipboardContent};
use ui::components::{
    Button, ButtonSize, ButtonVariant, IconButton, Input, InputState, ListRow, SegmentedControl,
    caption, panel,
};
use ui::theme::{Theme, mix};
use ui::tokens::{IconSize, Radius, Spacing, TextSize, motion, size, units};
use worker::Request;

use crate::shell::Shell;

const INITIAL_VISIBLE_ROWS: usize = 50;
const VISIBLE_ROWS_STEP: usize = 50;

#[derive(Default)]
struct ClipboardUiCache {
    images: HashMap<String, Arc<gpui::Image>>,
    pinned: Vec<String>,
}

impl Global for ClipboardUiCache {}

pub struct ClipboardApplet {
    model: ClipboardModel,
    search: InputState,
    loading: bool,
    busy: bool,
    error: Option<String>,
    pinned: Vec<String>,
    images: HashMap<String, Arc<gpui::Image>>,
    visible_limit: usize,
    target_window: Option<FocusedWindowTarget>,
    scroll: ScrollHandle,
    focus: FocusHandle,
    sender: tokio::sync::mpsc::UnboundedSender<Request>,
    worker: tokio::task::JoinHandle<()>,
    _replies: Task<()>,
}

impl ClipboardApplet {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let target_window = Shell::last_focused_window(cx);
        let clipboard = cx.global::<AppState>().clipboard.clone();
        let (initial_stamp, initial_items) = clipboard.fresh_or_cached_history();
        let snippets = clipboard.get_snippets();
        let ui_cache = cx.default_global::<ClipboardUiCache>();
        let initial_images = ui_cache.images.clone();
        let initial_pinned = ui_cache.pinned.clone();
        let loading = false;

        let mut model = ClipboardModel::default();
        model.update(initial_items.clone(), snippets);

        let (sender, mut receiver, worker) = {
            let _guard = services::tokio_handle().enter();
            worker::start(
                clipboard,
                initial_stamp,
                initial_items,
                initial_images.clone(),
            )
        };

        let replies = cx.spawn(async move |this, cx| {
            while let Some(reply) = receiver.recv().await {
                let updated = this.update(cx, |applet: &mut ClipboardApplet, cx| {
                    applet.loading = false;
                    if reply.finished {
                        applet.busy = false;
                    }
                    if reply.finished || reply.error.is_some() {
                        applet.error = reply.error;
                    }
                    if let Some(pinned) = reply.pinned {
                        applet.pinned = pinned.clone();
                        cx.default_global::<ClipboardUiCache>().pinned = pinned;
                    }
                    if let Some(images) = reply.images {
                        applet.images = images.clone();
                        cx.default_global::<ClipboardUiCache>().images = images;
                    }
                    match (reply.items, reply.snippets) {
                        (Some(items), Some(snippets)) => applet.model.update(items, snippets),
                        (Some(items), None) => {
                            let snippets = applet.model.snippets.clone();
                            applet.model.update(items, snippets);
                        }
                        (None, Some(snippets)) => {
                            let items = applet.model.items.clone();
                            applet.model.update(items, snippets);
                        }
                        (None, None) => {}
                    }
                    if let Some(copied) = reply.copied {
                        if !copied.copied_via_wl_copy
                            && let ClipboardContent::Text(text) = copied.content
                        {
                            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                        }
                        let state = cx.global::<AppState>();
                        let auto_paste = state.config.get().clipboard.auto_paste;
                        let compositor = state.compositor.clone();
                        let target = applet.target_window.clone();
                        Shell::close(cx);
                        if auto_paste {
                            services::clipboard::auto_paste_after_close(compositor, target);
                        }
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        let _ = sender.send(Request::Active(true));
        let _ = sender.send(Request::Refresh { force: false });
        Self {
            model,
            search: InputState::new("")
                .with_placeholder("Search history")
                .with_focused(true)
                .with_max_len(120),
            loading,
            busy: false,
            error: None,
            pinned: initial_pinned,
            images: initial_images,
            visible_limit: INITIAL_VISIBLE_ROWS,
            target_window,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            sender,
            worker,
            _replies: replies,
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    fn request(&mut self, request: Request, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.error = None;
        if self.sender.send(request).is_ok() {
            self.busy = true;
        } else {
            self.error = Some("Could not update clipboard history".to_string());
        }
        cx.notify();
    }

    fn copy(&mut self, position: usize, cx: &mut Context<Self>) {
        let Some(&index) = self.model.filtered.get(position) else {
            return;
        };
        let request = match self.model.tab {
            ClipboardTab::History => Request::Copy(self.model.items[index].clone()),
            ClipboardTab::Snippets => Request::CopyText(self.model.snippets[index].content.clone()),
        };
        self.request(request, cx);
    }

    fn switch_tab(&mut self, tab: ClipboardTab, cx: &mut Context<Self>) {
        self.model.switch(tab);
        self.visible_limit = INITIAL_VISIBLE_ROWS;
        self.scroll.scroll_to_item(0);
        cx.notify();
    }

    fn ensure_selection_visible(&mut self) {
        if self.model.selected + 10 >= self.visible_limit
            && self.visible_limit < self.model.filtered.len()
        {
            self.visible_limit = (self.model.selected + VISIBLE_ROWS_STEP)
                .min(self.model.filtered.len());
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        let plain = !modifiers.control && !modifiers.platform && !modifiers.shift;
        match event.keystroke.key.as_str() {
            "escape" => {
                if self.search.is_empty() {
                    return;
                }
                self.search.clear();
                self.model.search(String::new());
                self.visible_limit = INITIAL_VISIBLE_ROWS;
            }
            "enter" => {
                let selected = self.model.selected;
                self.copy(selected, cx);
            }
            "tab" if plain => {
                let tab = match self.model.tab {
                    ClipboardTab::History => ClipboardTab::Snippets,
                    ClipboardTab::Snippets => ClipboardTab::History,
                };
                self.switch_tab(tab, cx);
            }
            "left" | "right" if plain && self.search.is_empty() => {
                let tab = match self.model.tab {
                    ClipboardTab::History => ClipboardTab::Snippets,
                    ClipboardTab::Snippets => ClipboardTab::History,
                };
                self.switch_tab(tab, cx);
            }
            "delete" if plain && self.model.tab == ClipboardTab::History => {
                if let Some(&index) = self.model.filtered.get(self.model.selected) {
                    let id = self.model.items[index].id.clone();
                    self.request(Request::RemoveHistory(id), cx);
                }
            }
            "p" if modifiers.control && self.model.tab == ClipboardTab::History => {
                if let Some(&index) = self.model.filtered.get(self.model.selected) {
                    let item = self.model.items[index].clone();
                    self.request(Request::Pin(item), cx);
                }
            }
            "up" | "down" if plain => {
                self.model
                    .navigate(if event.keystroke.key == "up" { -1 } else { 1 });
                self.ensure_selection_visible();
                self.scroll.scroll_to_item(self.model.selected);
            }
            _ => {
                if !self.search.handle_key_down(event, cx) {
                    return;
                }
                self.model.search(self.search.text());
                self.visible_limit = INITIAL_VISIBLE_ROWS;
                self.scroll.scroll_to_item(0);
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn row(&self, position: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let index = self.model.filtered[position];
        let selected = position == self.model.selected;
        let id = ElementId::named_usize("clipboard-item", position);
        match self.model.tab {
            ClipboardTab::History => {
                let item = &self.model.items[index];
                if item.is_image {
                    let hover = mix(theme.elevated(), theme.text(), 0.06);
                    return div()
                        .id(id)
                        .w_full()
                        .h(units(size::COVER))
                        .rounded(Radius::Medium.rems())
                        .overflow_hidden()
                        .border_1()
                        .border_color(if selected {
                            theme.accent()
                        } else {
                            gpui::transparent_black()
                        })
                        .bg(theme.elevated())
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .transitions(|transitions| {
                            transitions
                                .bg(motion::fast_cubic())
                                .border_color(motion::fast_cubic())
                        })
                        .on_click(cx.listener(move |applet, _, _, cx| applet.copy(position, cx)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .map(|frame| match self.images.get(&item.id) {
                            Some(image) => frame.child(img(image.clone()).size_full()),
                            None => frame.child(
                                svg()
                                    .path("image.svg")
                                    .size(IconSize::XLarge.rems())
                                    .text_color(theme.text_muted()),
                            ),
                        })
                        .into_any_element();
                }
                let pinned = self.pinned.contains(&item.id);
                let preview = if item.preview.is_empty() {
                    "[Empty item]".to_string()
                } else {
                    item.preview.replace('\n', " ")
                };
                ListRow::new(id, preview)
                    .selected(selected)
                    .on_click(cx.listener(move |applet, _, _, cx| applet.copy(position, cx)))
                    .action(
                        IconButton::new(
                            ElementId::named_usize("clipboard-pin", position),
                            if pinned { "pin.svg" } else { "pin-tilted.svg" },
                        )
                        .tooltip("Pin snippet")
                        .when(pinned, |button| button.icon_color(theme.accent()))
                        .on_click(cx.listener(move |applet, _, _, cx| {
                            let Some(&index) = applet.model.filtered.get(position) else {
                                return;
                            };
                            let item = applet.model.items[index].clone();
                            applet.request(Request::Pin(item), cx);
                        })),
                    )
                    .into_any_element()
            }
            ClipboardTab::Snippets => {
                let snippet = &self.model.snippets[index];
                ListRow::new(id, snippet.title.clone())
                    .status(snippet.content.replace('\n', " "))
                    .selected(selected)
                    .on_click(cx.listener(move |applet, _, _, cx| applet.copy(position, cx)))
                    .action(
                        IconButton::new(
                            ElementId::named_usize("clipboard-remove", position),
                            "trash.svg",
                        )
                        .tooltip("Delete snippet")
                        .on_click(cx.listener(move |applet, _, _, cx| {
                            let Some(&index) = applet.model.filtered.get(position) else {
                                return;
                            };
                            let id = applet.model.snippets[index].id.clone();
                            applet.request(Request::RemoveSnippet(id), cx);
                        })),
                    )
                    .into_any_element()
            }
        }
    }
}

impl Drop for ClipboardApplet {
    fn drop(&mut self) {
        let _ = self.sender.send(Request::Active(false));
        self.worker.abort();
    }
}

impl Render for ClipboardApplet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>().clone();
        let auto_paste = cx.global::<AppState>().config.get().clipboard.auto_paste;
        let total = self.model.filtered.len();
        let rendered_count = total.min(self.visible_limit);
        let remaining = total.saturating_sub(rendered_count);
        let rows: Vec<AnyElement> = (0..rendered_count)
            .map(|position| self.row(position, &theme, cx))
            .collect();
        let empty = if self.loading {
            "Working…"
        } else if !self.model.query.is_empty() {
            "No matching items"
        } else if self.model.tab == ClipboardTab::History {
            "No items in history"
        } else {
            "No pinned snippets"
        };
        let history = self.model.tab == ClipboardTab::History;
        let footer_hint = if auto_paste {
            "↑↓ select · Enter paste · Tab switch"
        } else {
            "↑↓ select · Enter copy · Tab switch"
        };

        panel(&theme)
            .id("clipboard")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .w_full()
            .child(
                Input::from_state("clipboard-search", &self.search)
                    .placeholder("Search history")
                    .prefix(
                        svg()
                            .path("search.svg")
                            .size(IconSize::Small.rems())
                            .text_color(theme.text_muted()),
                    )
                    .focused(true)
                    .w_full(),
            )
            .child(
                SegmentedControl::new("clipboard-tabs")
                    .option("History")
                    .option("Snippets")
                    .selected(Some(if history { 0 } else { 1 }))
                    .on_select({
                        let entity = cx.entity().downgrade();
                        move |index, _, cx| {
                            let tab = if index == 0 {
                                ClipboardTab::History
                            } else {
                                ClipboardTab::Snippets
                            };
                            let _ = entity.update(cx, |applet, cx| applet.switch_tab(tab, cx));
                        }
                    }),
            )
            .map(|panel| {
                if rows.is_empty() {
                    panel.child(caption(&theme, empty))
                } else {
                    panel.child(
                        div()
                            .id("clipboard-list")
                            .track_scroll(&self.scroll)
                            .flex()
                            .flex_col()
                            .gap(Spacing::XXSmall.rems())
                            .max_h(units(size::APPLET_HEIGHT))
                            .overflow_y_scroll()
                            .children(rows)
                            .when(remaining > 0, |list| {
                                list.child(
                                    div().w_full().flex().justify_center().pt(Spacing::XSmall.rems()).child(
                                        Button::new("clipboard-load-more")
                                            .label(format!("Show more ({remaining} more)"))
                                            .variant(ButtonVariant::Ghost)
                                            .size(ButtonSize::Sm)
                                            .on_click(cx.listener(|applet, _, _, cx| {
                                                applet.visible_limit = applet
                                                    .visible_limit
                                                    .saturating_add(VISIBLE_ROWS_STEP);
                                                cx.notify();
                                            })),
                                    ),
                                )
                            }),
                    )
                }
            })
            .when_some(self.error.clone(), |panel, error| {
                panel.child(
                    div()
                        .text_size(TextSize::Small.pixels(theme.font_size))
                        .text_color(theme.error())
                        .child(error),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(Spacing::Medium.rems())
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(TextSize::XSmall.pixels(theme.font_size))
                            .text_color(theme.text_muted())
                            .child(footer_hint),
                    )
                    .when(history, |footer| {
                        footer.child(
                            Button::new("clipboard-clear")
                                .label("Clear history")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::Sm)
                                .disabled(self.busy || self.model.items.is_empty())
                                .on_click(cx.listener(|applet, _, _, cx| {
                                    applet.request(Request::Clear, cx)
                                })),
                        )
                    }),
            )
    }
}
