use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext, Context, ElementId, Entity, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, ParentElement, Render,
    ScrollHandle, StatefulInteractiveElement, Styled, Subscription, Task, Window, div, img,
    prelude::FluentBuilder, svg,
};
use services::{
    AppConfig, AppState, BarLayout, BarMode, BarModule, IconSource, PopEvent, PopLauncher,
    PopRequest, PopResponse, SearchResult, description_line, tray::dbus_menu::DBusMenuItem,
};
use ui::components::{Input, InputState, ListRow, caption, card, divider, panel, section_label};
use ui::theme::Theme;
use ui::tokens::{IconSize, Radius, Spacing, TextSize, motion, size, units};

use crate::applets::registry::{self, AppletGui, LauncherPillContext, LauncherView};
use crate::shell::Shell;
use crate::shell::state::{ShellState, Snapshot};

pub struct UnifiedLauncher {
    state: Entity<ShellState>,
    active_module: BarModule,
    focused_module: BarModule,
    rail_focused: bool,
    body: LauncherView,
    focus: FocusHandle,
    _observe: Subscription,
}

impl UnifiedLauncher {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = ShellState::global(cx);
        let observe = cx.observe(&state, |_, _, cx| cx.notify());
        let body = build_launcher_body(BarModule::Launcher, window, cx).unwrap_or_else(|| {
            let view = cx.new(SearchView::new);
            let focus = view.read(cx).focus_handle();
            LauncherView {
                view: view.into(),
                focus: Some(focus),
            }
        });
        let focus = cx.focus_handle();
        let launcher = Self {
            state,
            active_module: BarModule::Launcher,
            focused_module: BarModule::Launcher,
            rail_focused: false,
            body,
            focus,
            _observe: observe,
        };
        launcher.focus_body(window, cx);
        launcher
    }

    pub fn focus_handle(&self) -> FocusHandle {
        if self.rail_focused {
            self.focus.clone()
        } else {
            self.body.focus.clone().unwrap_or_else(|| self.focus.clone())
        }
    }

    fn focus_body(&self, window: &mut Window, cx: &mut Context<Self>) {
        let target = self.body.focus.as_ref().unwrap_or(&self.focus);
        window.focus(target, cx);
    }

    fn configured_modules(cx: &App) -> Vec<BarModule> {
        let layout = &cx.global::<AppState>().config.get().bar.layout;
        let mut modules = vec![BarModule::Launcher];
        for list in [&layout.left, &layout.middle, &layout.right] {
            for module in BarLayout::resolve(list) {
                if !modules.contains(&module) {
                    modules.push(module);
                }
            }
        }
        modules
    }

    fn visible_modules(&self, snapshot: &Snapshot, cx: &App) -> Vec<BarModule> {
        Self::configured_modules(cx)
            .into_iter()
            .filter(|module| match module {
                BarModule::Media => snapshot.player().is_some(),
                BarModule::KeyboardLayout => snapshot.keyboard_layout.is_some(),
                BarModule::Displays => {
                    !snapshot.displays.is_empty() || !snapshot.keyboard_backlights.is_empty()
                }
                _ => true,
            })
            .collect()
    }

    fn select_module(
        &mut self,
        module: BarModule,
        focus_into_body: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focused_module = module;
        match registry::applet(module).gui() {
            AppletGui::Inline => {
                registry::applet(module).activate_inline(cx);
                cx.notify();
            }
            AppletGui::View { build_launcher, .. } => {
                if self.active_module != module {
                    self.active_module = module;
                    self.body = build_launcher(window, cx);
                }
                if focus_into_body {
                    self.rail_focused = false;
                    self.focus_body(window, cx);
                }
                cx.notify();
            }
        }
    }

    fn step_applet(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let snapshot = self.state.read(cx).snapshot.clone();
        let visible = self.visible_modules(&snapshot, cx);
        if visible.is_empty() {
            return;
        }
        let current = visible
            .iter()
            .position(|module| *module == self.focused_module)
            .unwrap_or(0);
        let next = (current as isize + delta).rem_euclid(visible.len() as isize) as usize;
        let module = visible[next];
        self.focused_module = module;
        match registry::applet(module).gui() {
            AppletGui::Inline => {
                self.rail_focused = true;
                window.focus(&self.focus, cx);
            }
            AppletGui::View { build_launcher, .. } => {
                if self.active_module != module {
                    self.active_module = module;
                    self.body = build_launcher(window, cx);
                }
                self.rail_focused = false;
                self.focus_body(window, cx);
            }
        }
        cx.notify();
    }

    fn shift_workspace(&self, delta: isize, cx: &mut App) {
        let state = self.state.read(cx);
        let mut workspaces: Vec<_> = state
            .snapshot
            .workspaces
            .iter()
            .filter(|workspace| !workspace.is_special)
            .collect();
        workspaces.sort_by_key(|workspace| workspace.num);
        if workspaces.len() < 2 {
            return;
        }
        let current_id = state.snapshot.current_workspace.id;
        let current_idx = workspaces
            .iter()
            .position(|workspace| workspace.id == current_id)
            .unwrap_or(0);
        let next_idx =
            (current_idx as isize + delta).rem_euclid(workspaces.len() as isize) as usize;
        let next_id = workspaces[next_idx].id;
        cx.global::<AppState>().compositor.switch_workspace(next_id);
    }

    fn capture_navigation(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let unified = cx.global::<AppState>().config.get().bar.mode == BarMode::Launcher;
        if !unified {
            return;
        }
        let modifiers = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();

        if modifiers.alt
            && !modifiers.control
            && !modifiers.platform
            && let Some(digit) = key.chars().next().filter(|ch| ch.is_ascii_digit())
            && let Some(number) = digit.to_digit(10)
            && number >= 1
        {
            let snapshot = self.state.read(cx).snapshot.clone();
            let visible = self.visible_modules(&snapshot, cx);
            if let Some(&module) = visible.get((number - 1) as usize) {
                self.select_module(module, true, window, cx);
                cx.stop_propagation();
            }
            return;
        }

        if key == "tab" && !modifiers.control && !modifiers.platform && !modifiers.alt {
            let delta = if modifiers.shift { -1 } else { 1 };
            self.step_applet(delta, window, cx);
            cx.stop_propagation();
            return;
        }

        if modifiers.control && !modifiers.alt && !modifiers.platform {
            if key == "left" {
                self.step_applet(-1, window, cx);
                cx.stop_propagation();
                return;
            }
            if key == "right" {
                self.step_applet(1, window, cx);
                cx.stop_propagation();
            }
        }
    }

    fn handle_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let unified = cx.global::<AppState>().config.get().bar.mode == BarMode::Launcher;
        let key = event.keystroke.key.as_str();

        if !unified {
            if key == "escape" {
                Shell::close(cx);
                cx.stop_propagation();
            }
            return;
        }

        if key == "escape" {
            if self.rail_focused || self.active_module != BarModule::Launcher {
                self.select_module(BarModule::Launcher, true, window, cx);
                cx.stop_propagation();
            } else {
                Shell::close(cx);
                cx.stop_propagation();
            }
            return;
        }

        if !self.rail_focused {
            return;
        }

        match self.focused_module {
            BarModule::Workspaces => match key {
                "left" => {
                    self.shift_workspace(-1, cx);
                    cx.stop_propagation();
                }
                "right" | "enter" | "space" => {
                    self.shift_workspace(1, cx);
                    cx.stop_propagation();
                }
                "down" => {
                    self.rail_focused = false;
                    self.focus_body(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }
                _ => {
                    if let Some(digit) = key.chars().next().filter(|ch| ch.is_ascii_digit())
                        && let Some(number) = digit.to_digit(10)
                        && number >= 1
                    {
                        cx.global::<AppState>()
                            .compositor
                            .switch_workspace(number as i64);
                        cx.stop_propagation();
                    }
                }
            },
            BarModule::KeyboardLayout => match key {
                "left" | "right" | "enter" | "space" => {
                    registry::applet(BarModule::KeyboardLayout).activate_inline(cx);
                    cx.stop_propagation();
                }
                "down" => {
                    self.rail_focused = false;
                    self.focus_body(window, cx);
                    cx.stop_propagation();
                    cx.notify();
                }
                _ => {}
            },
            _ => match key {
                "left" => {
                    self.step_applet(-1, window, cx);
                    cx.stop_propagation();
                }
                "right" => {
                    self.step_applet(1, window, cx);
                    cx.stop_propagation();
                }
                "down" | "enter" | "space" => {
                    let module = self.focused_module;
                    self.select_module(module, true, window, cx);
                    cx.stop_propagation();
                }
                _ => {}
            },
        }
    }
}

fn build_launcher_body(
    module: BarModule,
    window: &mut Window,
    cx: &mut App,
) -> Option<LauncherView> {
    match registry::applet(module).gui() {
        AppletGui::Inline => None,
        AppletGui::View { build_launcher, .. } => Some(build_launcher(window, cx)),
    }
}

impl Render for UnifiedLauncher {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>();
        let unified = cx.global::<AppState>().config.get().bar.mode == BarMode::Launcher;
        if !unified {
            return div()
                .id("unified-launcher")
                .track_focus(&self.focus)
                .on_key_down(cx.listener(Self::handle_key_down))
                .w_full()
                .flex()
                .justify_center()
                .child(
                    div()
                        .w_full()
                        .max_w(units(size::LAUNCHER))
                        .child(self.body.view.clone()),
                );
        }
        let snapshot = self.state.read(cx).snapshot.clone();
        let modules = Self::configured_modules(cx);
        let entity = cx.entity().downgrade();
        let on_select = Arc::new(
            move |module: BarModule, window: &mut Window, cx: &mut App| {
                let _ = entity.update(cx, |launcher, cx| {
                    launcher.select_module(module, true, window, cx);
                });
            },
        );

        let pills: Vec<AnyElement> = modules
            .into_iter()
            .filter_map(|module| {
                let ctx = LauncherPillContext {
                    snapshot: &snapshot,
                    theme,
                    active: self.active_module == module,
                    focused: self.rail_focused && self.focused_module == module,
                    on_select: on_select.clone(),
                };
                registry::applet(module).render_launcher_pill(&ctx, cx)
            })
            .collect();

        let viewport_h = _window.viewport_size().height;
        let top_offset = ui::tokens::units_to_pixels(size::LAUNCHER_OFFSET, theme.font_size);
        let bar_and_gaps = ui::tokens::units_to_pixels(
            size::CONTROL + Spacing::Medium.value() + Spacing::XLarge.value() * 2.0,
            theme.font_size,
        );
        let min_h = ui::tokens::units_to_pixels(size::PANEL_MIN_HEIGHT, theme.font_size);
        let body_max_h = (viewport_h - top_offset - bar_and_gaps).max(min_h);

        div()
            .id("unified-launcher")
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(Self::capture_navigation))
            .on_key_down(cx.listener(Self::handle_key_down))
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .gap(Spacing::Medium.rems())
            .child(
                div()
                    .id("launcher-floating-bar")
                    .flex_shrink_0()
                    .w_full()
                    .overflow_x_scroll()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(Spacing::XSmall.rems())
                    .children(pills),
            )
            .child(
                div()
                    .id("launcher-body-scroll")
                    .w_full()
                    .max_h(body_max_h)
                    .overflow_y_scroll()
                    .child(self.body.view.clone()),
            )
    }
}

fn is_open_window(result: &SearchResult) -> bool {
    matches!(
        result.category_icon,
        Some(IconSource::Name(ref name)) if name == "window"
    )
}

fn order_results(results: &[SearchResult], open_windows_first: bool) -> Vec<SearchResult> {
    if !open_windows_first {
        return results.to_vec();
    }
    let (windows, others): (Vec<_>, Vec<_>) = results.iter().cloned().partition(is_open_window);
    let mut ordered = Vec::with_capacity(results.len());
    ordered.extend(windows);
    ordered.extend(others);
    ordered
}

pub struct SearchView {
    query: InputState,
    raw_results: Vec<SearchResult>,
    results: Vec<SearchResult>,
    icons: Vec<Option<PathBuf>>,
    selected: usize,
    error: Option<String>,
    open_windows_first: bool,
    scroll: ScrollHandle,
    focus: FocusHandle,
    backend: PopLauncher,
    _events: Task<()>,
}

impl SearchView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let backend = PopLauncher::new();
        let mut events = {
            let _guard = services::tokio_handle().enter();
            backend.connect()
        };
        let listener = cx.spawn(async move |this, cx| {
            while let Some(event) = events.recv().await {
                if this
                    .update(cx, |view: &mut SearchView, cx| view.handle_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        backend.send(PopRequest::Search(String::new()));
        Self {
            query: InputState::new("")
                .with_placeholder("Search apps, windows and files")
                .with_focused(true)
                .with_max_len(160),
            raw_results: Vec::new(),
            results: Vec::new(),
            icons: Vec::new(),
            selected: 0,
            error: None,
            open_windows_first: AppConfig::load().launcher.open_windows_first,
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle(),
            backend,
            _events: listener,
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    fn search(&mut self) {
        self.backend.send(PopRequest::Search(self.query.text()));
    }

    fn handle_event(&mut self, event: PopEvent, cx: &mut Context<Self>) {
        match event {
            PopEvent::Unavailable(error) => self.error = Some(error),
            PopEvent::Reloaded => {
                self.raw_results.clear();
                self.results.clear();
                self.icons.clear();
                self.selected = 0;
                self.search();
            }
            PopEvent::Response(PopResponse::Update(results)) => {
                self.raw_results = results;
                self.apply_results();
            }
            PopEvent::Response(PopResponse::Fill(text)) => {
                self.query.set_text(text);
                self.search();
            }
            PopEvent::Response(PopResponse::Context { .. }) => {}
            PopEvent::Response(PopResponse::Close) => {
                Shell::close(cx);
            }
            PopEvent::Response(PopResponse::DesktopEntry { path, .. }) => {
                let _ = services::LauncherService::launch_desktop_entry(&path);
                Shell::close(cx);
            }
        }
        cx.notify();
    }

    fn apply_results(&mut self) {
        let ordered = order_results(&self.raw_results, self.open_windows_first);
        self.icons = ordered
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
        self.results = ordered;
        self.selected = 0;
        self.error = None;
    }

    fn toggle_open_windows_first(&mut self, cx: &mut Context<Self>) {
        self.open_windows_first = !self.open_windows_first;
        let mut cfg = AppConfig::load();
        cfg.launcher.open_windows_first = self.open_windows_first;
        let _ = AppConfig::save(&cfg);
        self.apply_results();
        cx.notify();
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.results.is_empty() {
            return;
        }
        let len = self.results.len() as isize;
        self.selected = (self.selected as isize + delta).rem_euclid(len) as usize;
        self.scroll.scroll_to_item(self.selected);
        cx.notify();
    }

    fn activate(&mut self, index: usize) {
        if let Some(result) = self.results.get(index) {
            self.backend.send(PopRequest::Activate(result.id));
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        let plain = !modifiers.control && !modifiers.platform && !modifiers.shift && !modifiers.alt;
        match event.keystroke.key.as_str() {
            "up" if plain => {
                self.move_selection(-1, cx);
                cx.stop_propagation();
            }
            "down" if plain => {
                self.move_selection(1, cx);
                cx.stop_propagation();
            }
            "enter" if plain => {
                self.activate(self.selected);
                cx.stop_propagation();
            }
            "escape" if !self.query.is_empty() => {
                self.query.clear();
                self.search();
                cx.stop_propagation();
                cx.notify();
            }
            _ => {
                if self.query.handle_key_down(event, cx) {
                    self.search();
                    cx.stop_propagation();
                    cx.notify();
                }
            }
        }
    }
}

impl Drop for SearchView {
    fn drop(&mut self) {
        self.backend.disconnect();
    }
}

impl Render for SearchView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>().clone();
        let rows: Vec<AnyElement> = self
            .results
            .iter()
            .enumerate()
            .map(|(index, result)| {
                let selected = index == self.selected;
                let icon_path = self.icons.get(index).cloned().flatten();
                let subtitle = description_line(&result.description);
                let base = if selected {
                    theme.secondary_container()
                } else {
                    gpui::transparent_black()
                };
                let hover = if selected {
                    theme.state_hover(base)
                } else {
                    theme.state_hover(theme.surface_container_high())
                };
                let fg = if selected {
                    theme.on_secondary_container()
                } else {
                    theme.text()
                };
                let sub_fg = if selected {
                    theme.on_secondary_container()
                } else {
                    theme.text_muted()
                };
                div()
                    .id(ElementId::named_usize("launcher-result", index))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap(Spacing::Large.rems())
                    .px(Spacing::Large.rems())
                    .py(Spacing::Medium.rems())
                    .rounded(Radius::Medium.rems())
                    .bg(base)
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .transitions(|transitions| transitions.bg(motion::fast_cubic()))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |view, _, _, _| view.activate(index)))
                    .child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .justify_center()
                            .size(units(size::APPLICATION_ICON + 4.0))
                            .rounded(Radius::Small.rems())
                            .bg(if selected {
                                theme.primary_container()
                            } else {
                                theme.surface_container_high()
                            })
                            .child(match icon_path {
                                Some(path) => img(path)
                                    .size(units(size::APPLICATION_ICON))
                                    .rounded(Radius::XSmall.rems())
                                    .into_any_element(),
                                None => svg()
                                    .path("package.svg")
                                    .size(IconSize::Medium.rems())
                                    .text_color(if selected {
                                        theme.on_primary_container()
                                    } else {
                                        theme.text_muted()
                                    })
                                    .into_any_element(),
                            }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(Spacing::XXSmall.rems())
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(TextSize::Default.pixels(theme.font_size))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(fg)
                                    .child(result.name.clone()),
                            )
                            .when(!subtitle.is_empty(), |col| {
                                col.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(TextSize::Small.pixels(theme.font_size))
                                        .text_color(sub_fg)
                                        .child(subtitle),
                                )
                            }),
                    )
                    .into_any_element()
            })
            .collect();

        panel(&theme)
            .id("launcher-search-panel")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .w_full()
            .child(
                Input::from_state("launcher-search-input", &self.query)
                    .placeholder("Search apps, windows and files")
                    .prefix(
                        svg()
                            .path("search.svg")
                            .size(IconSize::Medium.rems())
                            .text_color(theme.text_muted()),
                    )
                    .focused(true)
                    .w_full(),
            )
            .map(|container| {
                if let Some(error) = &self.error {
                    container.child(
                        div()
                            .text_size(TextSize::Small.pixels(theme.font_size))
                            .text_color(theme.error())
                            .child(error.clone()),
                    )
                } else if rows.is_empty() {
                    container.child(caption(&theme, "No matching results"))
                } else {
                    container.child(
                        div()
                            .id("launcher-results-scroll")
                            .track_scroll(&self.scroll)
                            .flex()
                            .flex_col()
                            .gap(Spacing::XSmall.rems())
                            .max_h(units(size::APPLET_HEIGHT))
                            .overflow_y_scroll()
                            .children(rows),
                    )
                }
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .pt(Spacing::XSmall.rems())
                    .child(
                        div()
                            .id("launcher-windows-first-toggle")
                            .flex()
                            .items_center()
                            .gap(Spacing::XSmall.rems())
                            .px(Spacing::Medium.rems())
                            .py(Spacing::XXSmall.rems())
                            .rounded(Radius::Medium.rems())
                            .cursor_pointer()
                            .text_size(TextSize::Small.pixels(theme.font_size))
                            .bg(if self.open_windows_first {
                                theme.secondary_container()
                            } else {
                                theme.surface_container_high()
                            })
                            .text_color(if self.open_windows_first {
                                theme.on_secondary_container()
                            } else {
                                theme.text_muted()
                            })
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.toggle_open_windows_first(cx);
                            }))
                            .child("Windows first"),
                    ),
            )
    }
}

pub struct TrayLauncherApplet {
    state: Entity<ShellState>,
    selected: usize,
    menu_focused: bool,
    selected_menu: usize,
    focus: FocusHandle,
    _observe: Subscription,
}

impl TrayLauncherApplet {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state = ShellState::global(cx);
        let observe = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            state,
            selected: 0,
            menu_focused: false,
            selected_menu: 0,
            focus: cx.focus_handle(),
            _observe: observe,
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    fn flat_menu_actions(items: &[DBusMenuItem], out: &mut Vec<i32>) {
        for item in items.iter().filter(|item| item.visible) {
            if !item.is_separator && item.enabled && item.children.is_empty() {
                out.push(item.id);
            }
            Self::flat_menu_actions(&item.children, out);
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let tray = self.state.read(cx).snapshot.tray.clone();
        if tray.is_empty() {
            return;
        }
        let app_idx = self.selected.min(tray.len() - 1);
        let mut actions = Vec::new();
        Self::flat_menu_actions(&tray[app_idx].menu_items, &mut actions);

        match event.keystroke.key.as_str() {
            "right" if !self.menu_focused && !actions.is_empty() => {
                self.menu_focused = true;
                self.selected_menu = 0;
                cx.stop_propagation();
                cx.notify();
            }
            "left" | "escape" if self.menu_focused => {
                self.menu_focused = false;
                cx.stop_propagation();
                cx.notify();
            }
            "up" => {
                if self.menu_focused && !actions.is_empty() {
                    self.selected_menu = (self.selected_menu as isize - 1)
                        .rem_euclid(actions.len() as isize) as usize;
                } else {
                    self.selected =
                        (self.selected as isize - 1).rem_euclid(tray.len() as isize) as usize;
                    self.selected_menu = 0;
                }
                cx.stop_propagation();
                cx.notify();
            }
            "down" => {
                if self.menu_focused && !actions.is_empty() {
                    self.selected_menu = (self.selected_menu + 1) % actions.len();
                } else {
                    self.selected = (self.selected + 1) % tray.len();
                    self.selected_menu = 0;
                }
                cx.stop_propagation();
                cx.notify();
            }
            "enter" | "space" => {
                if self.menu_focused
                    && let Some(&action_id) = actions.get(self.selected_menu)
                    && let Some(menu) = &tray[app_idx].menu_path
                {
                    cx.global::<AppState>().sni_host.trigger_menu(
                        tray[app_idx].bus_name.clone(),
                        menu.clone(),
                        action_id,
                    );
                    Shell::close(cx);
                } else {
                    cx.global::<AppState>().sni_host.activate_item(app_idx);
                    Shell::close(cx);
                }
                cx.stop_propagation();
            }
            _ => {}
        }
    }
}

fn tray_menu_rows(
    items: &[DBusMenuItem],
    depth: usize,
    bus: &str,
    menu: &str,
    focused_action: Option<i32>,
    theme: &Theme,
    output: &mut Vec<AnyElement>,
) {
    for item in items.iter().filter(|item| item.visible) {
        if item.is_separator {
            output.push(divider(theme).into_any_element());
            continue;
        }
        let label = item.label.replace('_', "");
        let id = item.id;
        let bus_name = bus.to_string();
        let menu_path = menu.to_string();
        let selected = focused_action == Some(id);
        let row = ListRow::new(
            ElementId::named_usize("launcher-tray-menu", id.max(0) as usize),
            label,
        )
        .selected(selected)
        .disabled(!item.enabled || !item.children.is_empty());
        let row = if item.children.is_empty() {
            row.on_click(move |_, _, cx| {
                cx.global::<AppState>().sni_host.trigger_menu(
                    bus_name.clone(),
                    menu_path.clone(),
                    id,
                );
                Shell::close(cx);
            })
        } else {
            row
        };
        output.push(
            div()
                .pl(units(Spacing::Large.value() * depth as f32))
                .child(row)
                .into_any_element(),
        );
        tray_menu_rows(
            &item.children,
            depth + 1,
            bus,
            menu,
            focused_action,
            theme,
            output,
        );
    }
}

impl Render for TrayLauncherApplet {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>().clone();
        let tray = self.state.read(cx).snapshot.tray.clone();
        if tray.is_empty() {
            return panel(&theme)
                .id("launcher-tray-empty")
                .track_focus(&self.focus)
                .w_full()
                .child(caption(&theme, "No tray applications"));
        }

        let selected = self.selected.min(tray.len() - 1);
        let app_rows: Vec<AnyElement> = tray
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let is_selected = index == selected;
                let image = item
                    .icon_file_path
                    .clone()
                    .map(PathBuf::from)
                    .or_else(|| services::icons::resolve_icon_name(&item.icon_name));
                let title = if item.title.is_empty() {
                    item.id.clone()
                } else {
                    item.title.clone()
                };
                let base = if is_selected {
                    theme.secondary_container()
                } else {
                    gpui::transparent_black()
                };
                let hover = if is_selected {
                    theme.state_hover(base)
                } else {
                    theme.state_hover(theme.surface_container_high())
                };
                let fg = if is_selected {
                    theme.on_secondary_container()
                } else {
                    theme.text()
                };
                div()
                    .id(ElementId::named_usize("launcher-tray-app", index))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(Spacing::Medium.rems())
                    .px(Spacing::Large.rems())
                    .py(Spacing::Medium.rems())
                    .rounded(Radius::Medium.rems())
                    .bg(base)
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .transitions(|transitions| transitions.bg(motion::fast_cubic()))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |applet, _, _, cx| {
                        if applet.selected == index {
                            cx.global::<AppState>().sni_host.activate_item(index);
                            Shell::close(cx);
                        } else {
                            applet.selected = index;
                            cx.notify();
                        }
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(Spacing::Medium.rems())
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .justify_center()
                                    .size(units(size::APPLICATION_ICON))
                                    .rounded_full()
                                    .bg(theme.surface_container_high())
                                    .child(match image {
                                        Some(path) => img(path)
                                            .size(IconSize::Medium.rems())
                                            .into_any_element(),
                                        None => svg()
                                            .path("package.svg")
                                            .size(IconSize::Small.rems())
                                            .text_color(fg)
                                            .into_any_element(),
                                    }),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(TextSize::Default.pixels(theme.font_size))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(fg)
                                    .child(title),
                            ),
                    )
                    .child(
                        svg()
                            .path("chevron-right.svg")
                            .flex_shrink_0()
                            .size(IconSize::Small.rems())
                            .text_color(if is_selected {
                                theme.on_secondary_container()
                            } else {
                                theme.text_muted()
                            }),
                    )
                    .into_any_element()
            })
            .collect();

        let current_item = &tray[selected];
        let current_title = if current_item.title.is_empty() {
            current_item.id.clone()
        } else {
            current_item.title.clone()
        };
        let mut actions = Vec::new();
        Self::flat_menu_actions(&current_item.menu_items, &mut actions);
        let focused_action = if self.menu_focused {
            actions.get(self.selected_menu).copied()
        } else {
            None
        };
        let mut menu_rows = Vec::new();
        if let Some(menu) = &current_item.menu_path {
            tray_menu_rows(
                &current_item.menu_items,
                0,
                &current_item.bus_name,
                menu,
                focused_action,
                &theme,
                &mut menu_rows,
            );
        }

        panel(&theme)
            .id("launcher-tray-panel")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .w_full()
            .child(
                div()
                    .w_full()
                    .flex()
                    .gap(Spacing::Large.rems())
                    .child(
                        div()
                            .w(units(260.0))
                            .flex_shrink_0()
                            .flex()
                            .flex_col()
                            .gap(Spacing::XSmall.rems())
                            .children(app_rows),
                    )
                    .child(
                        card(&theme)
                            .flex_1()
                            .min_w_0()
                            .child(section_label(&theme, current_title))
                            .map(|menu_card| {
                                if menu_rows.is_empty() {
                                    menu_card.child(caption(&theme, "No menu actions"))
                                } else {
                                    menu_card.children(menu_rows)
                                }
                            }),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(id: u32, name: &str, category_icon: Option<&str>) -> SearchResult {
        SearchResult {
            id,
            name: name.to_string(),
            description: String::new(),
            icon: None,
            category_icon: category_icon.map(|s| IconSource::Name(s.to_string())),
        }
    }

    #[test]
    fn open_windows_first_moves_window_entries_to_front_preserving_order() {
        let input = vec![
            result(0, "Telegram", Some("new-window-symbolic")),
            result(1, "Telegram (7050)", Some("window")),
            result(2, "Antigravity", Some("new-window-symbolic")),
            result(3, "Antigravity Window", Some("window")),
        ];

        let unchanged = order_results(&input, false);
        assert_eq!(
            unchanged.iter().map(|r| r.id).collect::<Vec<_>>(),
            vec![0, 1, 2, 3]
        );

        let reordered = order_results(&input, true);
        assert_eq!(
            reordered.iter().map(|r| r.id).collect::<Vec<_>>(),
            vec![1, 3, 0, 2]
        );
    }
}
