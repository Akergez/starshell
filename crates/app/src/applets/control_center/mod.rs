mod header;
mod idle;
mod panels;
mod tiles;

use gpui::{
    AnyElement, Context, Entity, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Render, Styled, Subscription, Window, div, prelude::FluentBuilder,
};
use ui::components::{InputState, card, divider, panel, reveal};
use ui::theme::Theme;
use ui::tokens::Spacing;

use super::common;
use crate::shell::state::{ShellState, Snapshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expanded {
    Wifi,
    Bluetooth,
    Vpn,
    Performance,
    Idle,
    Power,
}

pub struct PasswordPrompt {
    pub ssid: String,
    pub input: InputState,
}

pub struct ControlCenter {
    focus: FocusHandle,
    state: Entity<ShellState>,
    expanded: Option<Expanded>,
    selected: usize,
    pub panel_selected: usize,
    idle: idle::IdlePanel,
    password: Option<PasswordPrompt>,
    _observe: Subscription,
}

impl ControlCenter {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = ShellState::global(cx);
        let observe = cx.observe(&state, |_, _, cx| cx.notify());
        Self {
            focus: cx.focus_handle(),
            state,
            expanded: None,
            selected: header::HEADER_ACTIONS,
            panel_selected: 0,
            idle: idle::IdlePanel::default(),
            password: None,
            _observe: observe,
        }
    }

    pub fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }

    fn toggle_expanded(&mut self, expanded: Expanded, cx: &mut Context<Self>) {
        let next = if self.expanded == Some(expanded) {
            None
        } else {
            Some(expanded)
        };
        if self.expanded == Some(Expanded::Idle) {
            self.idle = idle::IdlePanel::default();
        }
        if next == Some(Expanded::Idle) {
            self.idle.open(cx);
        }
        self.expanded = next;
        self.panel_selected = 0;
        self.password = None;
        cx.notify();
    }

    fn handle_key(&mut self, event: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(prompt) = self.password.as_mut() {
            match event.keystroke.key.as_str() {
                "escape" => {
                    self.password = None;
                }
                "enter" => self.submit_password(cx),
                _ => {
                    prompt.input.handle_key_down(event, cx);
                }
            }
            cx.stop_propagation();
            cx.notify();
            return;
        }

        let snapshot = self.state.read(cx).snapshot.clone();
        let key = event.keystroke.key.as_str();

        if let Some(expanded) = self.expanded {
            if key == "escape" {
                self.expanded = None;
                self.panel_selected = 0;
                self.password = None;
                cx.stop_propagation();
                cx.notify();
                return;
            }
            if panels::handle_key(expanded, self, &snapshot, key, cx) {
                cx.stop_propagation();
                cx.notify();
                return;
            }
        }

        let header_count = header::HEADER_ACTIONS;
        let tile_count = tiles::TILES.len();
        let display_count = snapshot.displays.len();
        let kb_count = snapshot.keyboard_backlights.len();
        let volume_idx = header_count + tile_count;
        let total = volume_idx + 1 + display_count + kb_count;

        match key {
            "left" => {
                if self.selected < header_count {
                    self.selected =
                        (self.selected as isize - 1).rem_euclid(header_count as isize) as usize;
                } else if self.selected < volume_idx {
                    let tile_idx = self.selected - header_count;
                    let next_tile =
                        (tile_idx as isize - 1).rem_euclid(tile_count as isize) as usize;
                    self.selected = header_count + next_tile;
                } else if self.selected == volume_idx {
                    let vol = snapshot.audio.volume.saturating_sub(5);
                    cx.global::<services::AppState>().system.set_volume_fast(vol);
                    ShellState::refresh_now(cx);
                } else if self.selected < volume_idx + 1 + display_count {
                    if let Some(display) = snapshot.displays.get(self.selected - volume_idx - 1) {
                        let level = display.brightness.saturating_sub(5);
                        cx.global::<services::AppState>()
                            .displays
                            .set_brightness(&display.id, level);
                        ShellState::refresh_now(cx);
                    }
                } else if let Some(keyboard) = snapshot
                    .keyboard_backlights
                    .get(self.selected - volume_idx - 1 - display_count)
                {
                    cx.global::<services::AppState>()
                        .displays
                        .step_keyboard_brightness(&keyboard.id, -5);
                    ShellState::refresh_now(cx);
                }
                cx.stop_propagation();
                cx.notify();
            }
            "right" => {
                if self.selected < header_count {
                    self.selected = (self.selected + 1) % header_count;
                } else if self.selected < volume_idx {
                    let tile_idx = self.selected - header_count;
                    self.selected = header_count + (tile_idx + 1) % tile_count;
                } else if self.selected == volume_idx {
                    let vol = (snapshot.audio.volume + 5).min(100);
                    cx.global::<services::AppState>().system.set_volume_fast(vol);
                    ShellState::refresh_now(cx);
                } else if self.selected < volume_idx + 1 + display_count {
                    if let Some(display) = snapshot.displays.get(self.selected - volume_idx - 1) {
                        let level = (display.brightness + 5).min(100);
                        cx.global::<services::AppState>()
                            .displays
                            .set_brightness(&display.id, level);
                        ShellState::refresh_now(cx);
                    }
                } else if let Some(keyboard) = snapshot
                    .keyboard_backlights
                    .get(self.selected - volume_idx - 1 - display_count)
                {
                    cx.global::<services::AppState>()
                        .displays
                        .step_keyboard_brightness(&keyboard.id, 5);
                    ShellState::refresh_now(cx);
                }
                cx.stop_propagation();
                cx.notify();
            }
            "up" => {
                if self.selected < header_count {
                    self.selected = total.saturating_sub(1);
                } else if self.selected < header_count + tiles::COLUMNS {
                    self.selected = header_count - 1;
                } else if self.selected < volume_idx {
                    self.selected -= tiles::COLUMNS;
                } else {
                    self.selected -= 1;
                }
                cx.stop_propagation();
                cx.notify();
            }
            "down" => {
                if self.selected < header_count {
                    self.selected = header_count;
                } else if self.selected < volume_idx {
                    let tile_idx = self.selected - header_count;
                    if tile_idx + tiles::COLUMNS < tile_count {
                        self.selected += tiles::COLUMNS;
                    } else {
                        self.selected = volume_idx;
                    }
                } else {
                    self.selected = (self.selected + 1) % total;
                }
                cx.stop_propagation();
                cx.notify();
            }
            "space" => {
                if self.selected < header_count {
                    header::trigger_header(self.selected, self, cx);
                } else if self.selected < volume_idx {
                    let tile_idx = self.selected - header_count;
                    if let Some(&kind) = tiles::TILES.get(tile_idx) {
                        tiles::toggle_tile(kind, self, &snapshot, cx);
                    }
                } else if self.selected == volume_idx {
                    let system = cx.global::<services::AppState>().system.clone();
                    services::spawn_tokio(async move {
                        let _ = system.toggle_mute().await;
                    });
                }
                cx.stop_propagation();
                cx.notify();
            }
            "enter" => {
                if self.selected < header_count {
                    header::trigger_header(self.selected, self, cx);
                } else if self.selected < volume_idx {
                    let tile_idx = self.selected - header_count;
                    if let Some(&kind) = tiles::TILES.get(tile_idx) {
                        if let Some(panel) = kind.panel() {
                            self.toggle_expanded(panel, cx);
                        } else {
                            tiles::toggle_tile(kind, self, &snapshot, cx);
                        }
                    }
                }
                cx.stop_propagation();
                cx.notify();
            }
            _ => {}
        }
    }

    fn submit_password(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = self.password.take() else {
            return;
        };
        let password = prompt.input.text();
        if !password.is_empty() {
            cx.global::<services::AppState>()
                .network
                .connect_wifi(&prompt.ssid, Some(&password));
        }
        cx.notify();
    }

    fn row(
        &mut self,
        row_offset: usize,
        row: &[tiles::TileKind],
        snapshot: &Snapshot,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let selected = self.selected;
        let header_count = header::HEADER_ACTIONS;
        let tiles = row
            .iter()
            .enumerate()
            .map(|(offset, &kind)| {
                tiles::tile(
                    kind,
                    snapshot,
                    self.expanded,
                    self.expanded.is_none() && header_count + row_offset + offset == selected,
                    cx,
                )
            });
        let mut elements = vec![
            div()
                .flex()
                .w_full()
                .gap(Spacing::Medium.rems())
                .children(tiles)
                .into_any_element(),
        ];
        if let Some(expanded) = self.expanded
            && row.iter().any(|kind| kind.panel() == Some(expanded))
        {
            let content = panels::render(expanded, self, snapshot, theme, cx);
            elements.push(
                reveal(
                    gpui::ElementId::Name(format!("panel-{expanded:?}").into()),
                    card(theme).w_full().child(content),
                )
                .into_any_element(),
            );
        }
        elements
    }
}

impl Render for ControlCenter {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.global::<Theme>().clone();
        let snapshot = self.state.read(cx).snapshot.clone();
        let mut grid = Vec::new();
        for (chunk_idx, row) in tiles::TILES.chunks(tiles::COLUMNS).enumerate() {
            grid.extend(self.row(chunk_idx * tiles::COLUMNS, row, &snapshot, &theme, cx));
        }
        let expanded = self.expanded;

        let header_count = header::HEADER_ACTIONS;
        let tile_count = tiles::TILES.len();
        let display_count = snapshot.displays.len();
        let volume_idx = header_count + tile_count;
        let selected = self.selected;
        let focused_header = (expanded.is_none() && selected < header_count).then_some(selected);
        let power_selected = self.panel_selected.min(2);
        let slider_wrap = |is_focused: bool, child: AnyElement| {
            div()
                .w_full()
                .rounded(ui::tokens::Radius::Medium.rems())
                .border_1()
                .border_color(if is_focused && expanded.is_none() {
                    theme.primary()
                } else {
                    gpui::transparent_black()
                })
                .child(child)
        };

        panel(&theme)
            .id("control-center")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::handle_key))
            .w_full()
            .gap(Spacing::Small.rems())
            .p(Spacing::Large.rems())
            .child(header::render(&snapshot, &theme, expanded, focused_header, cx))
            .when(expanded == Some(Expanded::Power), |panel| {
                panel.child(reveal(
                    "power-actions",
                    header::power_actions(&theme, power_selected, cx),
                ))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(Spacing::XSmall.rems())
                    .children(grid),
            )
            .child(divider(&theme))
            .child(slider_wrap(
                selected == volume_idx,
                common::volume_row(&theme, &snapshot.audio),
            ))
            .children(
                snapshot
                    .displays
                    .iter()
                    .enumerate()
                    .map(|(idx, display)| {
                        slider_wrap(
                            selected == volume_idx + 1 + idx,
                            common::display_row(&theme, display),
                        )
                    }),
            )
            .children(
                snapshot
                    .keyboard_backlights
                    .iter()
                    .enumerate()
                    .map(|(idx, keyboard)| {
                        slider_wrap(
                            selected == volume_idx + 1 + display_count + idx,
                            common::keyboard_backlight_row(&theme, keyboard),
                        )
                    }),
            )
    }
}
