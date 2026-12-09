use std::path::PathBuf;

use fiber::{
    ActivePalette, ActiveScale, Banner, Collection, Command, Empty, FieldEvent, FieldKey, Icon,
    ItemActions, ListRow, Lucide, Purpose, TextField, TextFieldState, Tone,
};
use gpui_kit::component::{ActiveTheme, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, Entity, KeyDownEvent, Render, SharedString, Subscription, Task, Window, div, img,
    px,
};
use services::{
    ContextOption, PopEvent, PopLauncher, PopRequest, PopResponse, SearchResult, description_line,
};

use crate::window;

const PREFIX_HINTS: &str = "/ files  ·  = calculate  ·  ? plugins";

pub struct Launcher {
    query: Entity<TextFieldState>,
    results: Vec<SearchResult>,
    icons: Vec<Option<PathBuf>>,
    selected: usize,
    actions: Option<(u32, Vec<ContextOption>)>,
    error: Option<String>,
    backend: PopLauncher,
    _events: Task<()>,
    _query_sub: Subscription,
}

impl Launcher {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| {
            let mut field = TextFieldState::new(Purpose::Plain, window, cx);
            field.set_placeholder("Search apps, windows and files", window, cx);
            field
        });
        let query_sub = cx.subscribe(&query, |this: &mut Self, _, event: &FieldEvent, cx| {
            if matches!(event, FieldEvent::Change) {
                this.search(cx);
                cx.notify();
            }
        });

        let backend = PopLauncher::new();
        let mut events = {
            let _guard = services::tokio_handle().enter();
            backend.connect()
        };
        let listener = cx.spawn(async move |this, cx| {
            while let Some(event) = events.recv().await {
                if this
                    .update(cx, |launcher: &mut Launcher, cx| {
                        launcher.handle_event(event, cx)
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        backend.send(PopRequest::Search(String::new()));
        query.update(cx, |field, cx| field.focus(window, cx));

        Self {
            query,
            results: Vec::new(),
            icons: Vec::new(),
            selected: 0,
            actions: None,
            error: None,
            backend,
            _events: listener,
            _query_sub: query_sub,
        }
    }

    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query.update(cx, |field, cx| {
            field.set_value("", window, cx);
            field.focus(window, cx);
        });
        self.selected = 0;
        self.actions = None;
        if self.error.take().is_some() {
            let mut events = {
                let _guard = services::tokio_handle().enter();
                self.backend.connect()
            };
            self._events = cx.spawn(async move |this, cx| {
                while let Some(event) = events.recv().await {
                    if this
                        .update(cx, |launcher: &mut Launcher, cx| {
                            launcher.handle_event(event, cx)
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
        self.search(cx);
        cx.notify();
    }

    fn search(&mut self, cx: &App) {
        self.actions = None;
        let text = self.query.read(cx).value(cx).to_string();
        self.backend.send(PopRequest::Search(text));
    }

    fn handle_event(&mut self, event: PopEvent, cx: &mut Context<Self>) {
        match event {
            PopEvent::Unavailable(error) => self.error = Some(error),
            PopEvent::Reloaded => {
                self.results.clear();
                self.icons.clear();
                self.selected = 0;
                self.search(cx);
            }
            PopEvent::Response(PopResponse::Update(results)) => {
                self.icons = results
                    .iter()
                    .map(|result| {
                        result
                            .icon
                            .as_ref()
                            .and_then(|icon| icon.resolve())
                            .or_else(|| {
                                result
                                    .category_icon
                                    .as_ref()
                                    .and_then(|icon| icon.resolve())
                            })
                    })
                    .collect();
                self.results = results;
                self.selected = 0;
                self.actions = None;
                self.error = None;
            }
            PopEvent::Response(PopResponse::Fill(text)) => {
                let _ = text;
            }
            PopEvent::Response(PopResponse::Context { id, options }) => {
                self.actions = (!options.is_empty()).then_some((id, options));
            }
            PopEvent::Response(PopResponse::Close) => {
                window::close(cx);
            }
            PopEvent::Response(PopResponse::DesktopEntry { path, .. }) => {
                let _ = services::LauncherService::launch_desktop_entry(&path);
                window::close(cx);
            }
        }
        cx.notify();
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.results.is_empty() {
            return;
        }
        let len = self.results.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(len) as usize;
        self.actions = None;
        cx.notify();
    }

    fn activate(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(result) = self.results.get(index) else {
            return;
        };
        self.backend.send(PopRequest::Activate(result.id));
        cx.notify();
    }

    fn complete(&mut self) {
        if let Some(result) = self.results.get(self.selected) {
            self.backend.send(PopRequest::Complete(result.id));
        }
    }

    fn request_context(&mut self, id: u32) {
        self.backend.send(PopRequest::Context(id));
    }

    fn activate_context(&mut self, id: u32, context_id: u32) {
        self.backend.send(PopRequest::ActivateContext {
            id,
            context: context_id,
        });
    }
}

impl Render for Launcher {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = cx.palette();
        let scale = cx.scale();
        let this = cx.entity();

        let search_input = TextField::new(&self.query).borderless(true).on_key({
            let this = this.clone();
            move |key, _, cx| match key {
                FieldKey::Up => {
                    this.update(cx, |launcher, cx| launcher.move_selection(-1, cx));
                    true
                }
                FieldKey::Down => {
                    this.update(cx, |launcher, cx| launcher.move_selection(1, cx));
                    true
                }
                FieldKey::Enter => {
                    this.update(cx, |launcher, cx| {
                        let selected = launcher.selected;
                        launcher.activate(selected, cx);
                    });
                    true
                }
                FieldKey::Tab => {
                    this.update(cx, |launcher, _| launcher.complete());
                    true
                }
                FieldKey::Escape => {
                    window::close(cx);
                    true
                }
            }
        });

        let search_field = h_flex()
            .w_full()
            .h(px(48.))
            .px_4()
            .gap_3()
            .items_center()
            .rounded_full()
            .bg(palette.surface_high)
            .child(
                Icon::new(Lucide::Search)
                    .size(px(18.))
                    .text_color(palette.on_surface_variant),
            )
            .child(div().flex_1().min_w_0().child(search_input));

        let rows: Vec<ListRow> = self
            .results
            .iter()
            .enumerate()
            .map(|(index, result)| {
                let id = result.id;
                let selected = index == self.selected;
                let icon_path = self.icons.get(index).cloned().flatten();
                let subtitle = description_line(&result.description);

                let leading = match icon_path {
                    Some(path) => img(path).size(px(28.)).rounded_md().into_any_element(),
                    None => Icon::new(Lucide::AppWindow)
                        .size(px(20.))
                        .text_color(palette.on_surface_variant)
                        .into_any_element(),
                };

                let mut row = ListRow::new(("launcher-result", id), result.name.clone())
                    .leading(leading)
                    .selected(selected)
                    .on_activate({
                        let this = this.clone();
                        move |_, cx| {
                            this.update(cx, |launcher, cx| launcher.activate(index, cx));
                        }
                    });

                if !subtitle.is_empty() {
                    row = row.subtitle(subtitle);
                }

                let mut item_actions = ItemActions::new();
                if let Some((action_id, ref options)) = self.actions
                    && action_id == id
                {
                    for option in options {
                        let option_id = option.id;
                        let this_action = this.clone();
                        item_actions = item_actions.command(
                            Command::new(format!("ctx-{id}-{option_id}"), option.name.clone())
                                .icon(Lucide::CornerDownRight)
                                .on_trigger(move |_, cx| {
                                    this_action.update(cx, |launcher, _| {
                                        launcher.activate_context(id, option_id);
                                    });
                                }),
                        );
                    }
                } else {
                    let this_ctx = this.clone();
                    item_actions = item_actions.command(
                        Command::new(format!("more-{id}"), "Actions")
                            .icon(Lucide::Ellipsis)
                            .on_trigger(move |_, cx| {
                                this_ctx.update(cx, |launcher, _| launcher.request_context(id));
                            }),
                    );
                }

                row.actions(item_actions)
            })
            .collect();

        let body = if let Some(error) = &self.error {
            div()
                .p_3()
                .child(Banner::new("launcher-error", error.clone()).tone(Tone::Danger))
                .into_any_element()
        } else if rows.is_empty() {
            Empty::new(Lucide::Search, "No matching results")
                .body("Try another query or use / for files and = to calculate")
                .into_any_element()
        } else {
            let selected_index = self.selected;
            let selected_bg = palette.secondary_container;
            let selected_fg = palette.on_secondary_container;
            let highlighted_rows = rows.into_iter().enumerate().map(|(index, row)| {
                let is_selected = index == selected_index;
                div()
                    .w_full()
                    .rounded(px(14.))
                    .when(is_selected, |el| el.bg(selected_bg).text_color(selected_fg))
                    .child(row)
            });
            Collection::new("launcher-results")
                .scrolls(true)
                .children(highlighted_rows)
                .into_any_element()
        };

        v_flex()
            .size_full()
            .font_family(cx.theme().font_family.clone())
            .bg(palette.surface_low)
            .text_color(palette.on_surface)
            .border_1()
            .border_color(palette.outline_variant)
            .rounded(px(28.))
            .overflow_hidden()
            .p_4()
            .gap_3()
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "up" => {
                        this.move_selection(-1, cx);
                        cx.stop_propagation();
                    }
                    "down" => {
                        this.move_selection(1, cx);
                        cx.stop_propagation();
                    }
                    "enter" => {
                        let selected = this.selected;
                        this.activate(selected, cx);
                        cx.stop_propagation();
                    }
                    "tab" => {
                        this.complete();
                        cx.stop_propagation();
                    }
                    "escape" => {
                        window::close(cx);
                        cx.stop_propagation();
                    }
                    _ => {}
                }
            }))
            .child(search_field)
            .child(div().flex_1().min_h_0().overflow_hidden().child(body))
            .child(
                h_flex()
                    .justify_between()
                    .px_2()
                    .pt_1()
                    .text_size(scale.small)
                    .text_color(palette.on_surface_variant)
                    .child(SharedString::from(PREFIX_HINTS))
                    .child(SharedString::from("Enter launch · Esc close")),
            )
    }
}
