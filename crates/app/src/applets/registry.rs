use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    AnyElement, AnyView, App, AppContext, Context, DisplayId, ElementId, ExternalPaths,
    FocusHandle, FontWeight, Hsla, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, div, img,
    prelude::FluentBuilder, svg,
};
use services::{AppState, BarMode, BarModule, RecordStatus};
use ui::theme::{Theme, mix};
use ui::tokens::{IconSize, Spacing, TextSize, motion, size, units};

use crate::applets::{
    AppletKind, audio, calendar, clipboard, control_center, displays, launcher, media,
    notifications, record, shelf, system,
};
use crate::bar::{Chip, battery_icon, network_icon, volume_icon};
use crate::shell::overlay::{Content, Overlay};
use crate::shell::state::{ShellState, Snapshot};
use crate::shell::{Placement, Shell, Surface};

pub struct LauncherView {
    pub view: AnyView,
    pub focus: Option<FocusHandle>,
}

pub enum AppletGui {
    Inline,
    View {
        build_bar: fn(&mut Window, &mut Context<Overlay>) -> Content,
        build_launcher: fn(&mut Window, &mut App) -> LauncherView,
    },
}

pub struct BarContext<'a> {
    pub display: Option<DisplayId>,
    pub snapshot: &'a Snapshot,
    pub theme: &'a Theme,
    pub current: Option<Surface>,
    pub sticky_window_controls: bool,
    pub show_window_controls: bool,
}

impl BarContext<'_> {
    pub fn toggle(
        &self,
        surface: Surface,
    ) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
        let display = self.display;
        move |event, _, cx| {
            cx.stop_propagation();
            Shell::toggle(surface, Placement::at(display, event.position.x), cx);
        }
    }

    pub(crate) fn applet_chip(&self, kind: AppletKind, chip: Chip) -> AnyElement {
        chip.selected(self.current == Some(Surface::Applet(kind)))
            .render(self.theme)
            .on_mouse_down(MouseButton::Left, self.toggle(Surface::Applet(kind)))
            .into_any_element()
    }
}

pub type SelectAppletHandler = Arc<dyn Fn(BarModule, &mut Window, &mut App) + 'static>;

pub struct LauncherPillContext<'a> {
    pub snapshot: &'a Snapshot,
    pub theme: &'a Theme,
    pub active: bool,
    pub focused: bool,
    pub on_select: SelectAppletHandler,
}

impl LauncherPillContext<'_> {
    pub fn floating_pill(
        &self,
        id: impl Into<ElementId>,
        module: BarModule,
    ) -> gpui::Stateful<gpui::Div> {
        let theme = self.theme;
        let base = if self.active {
            theme.primary()
        } else {
            gpui::transparent_black()
        };
        let hover = if self.active {
            mix(theme.primary(), theme.on_primary(), 0.08)
        } else {
            theme.state_hover(theme.surface_container_high())
        };
        let pressed = if self.active {
            mix(theme.primary(), theme.on_primary(), 0.16)
        } else {
            theme.state_pressed(theme.surface_container_high())
        };
        let foreground = if self.active {
            theme.on_primary()
        } else {
            theme.text()
        };
        let border = if self.focused {
            theme.primary()
        } else {
            gpui::transparent_black()
        };
        let on_select = self.on_select.clone();
        div()
            .id(id)
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .gap(Spacing::XSmall.rems())
            .h(units(size::CONTROL))
            .min_w(units(size::CONTROL))
            .px(Spacing::Medium.rems())
            .rounded_full()
            .bg(base)
            .border_2()
            .border_color(border)
            .text_color(foreground)
            .text_size(TextSize::Small.pixels(theme.font_size))
            .font_weight(if self.active {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::MEDIUM
            })
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .active(move |style| style.bg(pressed))
            .transitions(|transitions| {
                transitions
                    .bg(motion::fast_cubic())
                    .border_color(motion::fast_cubic())
                    .text_color(motion::fast_cubic())
            })
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| on_select(module, window, cx))
    }

    pub fn icon_color(&self) -> Hsla {
        if self.active {
            self.theme.on_primary()
        } else {
            self.theme.text_muted()
        }
    }
}

pub trait ShellApplet: Sync {
    fn module(&self) -> BarModule;
    fn render_bar(&self, ctx: &BarContext<'_>, cx: &App) -> Option<AnyElement>;
    fn render_launcher_pill(&self, ctx: &LauncherPillContext<'_>, cx: &App) -> Option<AnyElement>;
    fn gui(&self) -> AppletGui;
    fn activate_inline(&self, _cx: &mut App) {}
}

struct SearchApplet;
struct WorkspacesApplet;
struct MediaAppletDef;
struct ClockAppletDef;
struct TrayAppletDef;
struct NotificationsAppletDef;
struct ClipboardAppletDef;
struct RecorderAppletDef;
struct ShelfAppletDef;
struct KeyboardLayoutApplet;
struct SystemAppletDef;
struct AudioAppletDef;
struct DisplaysAppletDef;
struct ControlCenterAppletDef;
struct WindowControlsAppletDef;

static SEARCH: SearchApplet = SearchApplet;
static WORKSPACES: WorkspacesApplet = WorkspacesApplet;
static MEDIA: MediaAppletDef = MediaAppletDef;
static CLOCK: ClockAppletDef = ClockAppletDef;
static TRAY: TrayAppletDef = TrayAppletDef;
static NOTIFICATIONS: NotificationsAppletDef = NotificationsAppletDef;
static CLIPBOARD: ClipboardAppletDef = ClipboardAppletDef;
static RECORDER: RecorderAppletDef = RecorderAppletDef;
static SHELF: ShelfAppletDef = ShelfAppletDef;
static KEYBOARD_LAYOUT: KeyboardLayoutApplet = KeyboardLayoutApplet;
static SYSTEM: SystemAppletDef = SystemAppletDef;
static AUDIO: AudioAppletDef = AudioAppletDef;
static DISPLAYS: DisplaysAppletDef = DisplaysAppletDef;
static CONTROL_CENTER: ControlCenterAppletDef = ControlCenterAppletDef;
static WINDOW_CONTROLS: WindowControlsAppletDef = WindowControlsAppletDef;

pub fn applet(module: BarModule) -> &'static dyn ShellApplet {
    match module {
        BarModule::Launcher => &SEARCH,
        BarModule::Workspaces => &WORKSPACES,
        BarModule::Media => &MEDIA,
        BarModule::Clock => &CLOCK,
        BarModule::Tray => &TRAY,
        BarModule::Notifications => &NOTIFICATIONS,
        BarModule::Clipboard => &CLIPBOARD,
        BarModule::Recorder => &RECORDER,
        BarModule::Shelf => &SHELF,
        BarModule::KeyboardLayout => &KEYBOARD_LAYOUT,
        BarModule::System => &SYSTEM,
        BarModule::Audio => &AUDIO,
        BarModule::Displays => &DISPLAYS,
        BarModule::ControlCenter => &CONTROL_CENTER,
        BarModule::WindowControls => &WINDOW_CONTROLS,
    }
}

fn render_workspaces_items(
    prefix: &'static str,
    snapshot: &Snapshot,
    theme: &Theme,
    pill_height: f32,
) -> Vec<AnyElement> {
    let mut workspaces: Vec<_> = snapshot
        .workspaces
        .iter()
        .filter(|workspace| !workspace.is_special)
        .cloned()
        .collect();
    if workspaces.is_empty() {
        workspaces.push(snapshot.current_workspace.clone());
    }
    workspaces.sort_by_key(|workspace| workspace.num);
    let current = snapshot.current_workspace.id;
    workspaces
        .into_iter()
        .map(|workspace| {
            let id = workspace.id;
            let is_current = id == current;
            let base = if is_current {
                theme.primary()
            } else {
                gpui::transparent_black()
            };
            let hover = if is_current {
                mix(base, theme.text(), 0.12)
            } else {
                theme.state_hover(theme.surface_container_high())
            };
            let foreground = if is_current {
                theme.on_primary()
            } else {
                theme.text_muted()
            };
            div()
                .id(ElementId::named_usize(
                    prefix,
                    workspace.num.max(0) as usize,
                ))
                .flex()
                .items_center()
                .justify_center()
                .h(units(pill_height))
                .min_w(units(if is_current {
                    pill_height + 6.0
                } else {
                    pill_height
                }))
                .px(if is_current {
                    Spacing::Medium.rems()
                } else {
                    Spacing::Small.rems()
                })
                .rounded_full()
                .bg(base)
                .text_color(foreground)
                .text_size(TextSize::Small.pixels(theme.font_size))
                .font_weight(if is_current {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .transitions(|transitions| {
                    transitions
                        .bg(motion::fast_cubic())
                        .text_color(motion::fast_cubic())
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.global::<AppState>().compositor.switch_workspace(id);
                })
                .child(workspace.num.to_string())
                .into_any_element()
        })
        .collect()
}

fn control_center_icons(snapshot: &Snapshot, theme: &Theme) -> Vec<(SharedString, Hsla)> {
    let network = &snapshot.network;
    let mut icons: Vec<(SharedString, Hsla)> = vec![(network_icon(network).into(), theme.text())];
    if network.bluetooth_enabled {
        icons.push(("bluetooth.svg".into(), theme.text()));
    }
    if snapshot.vpn.active().is_some() {
        icons.push(("lock.svg".into(), theme.accent()));
    }
    if snapshot.capture.microphone_in_use {
        icons.push(("mic.svg".into(), theme.warning()));
    }
    if snapshot.capture.camera_in_use {
        icons.push(("camera.svg".into(), theme.warning()));
    }
    icons
}

fn battery_color(battery: &services::BatteryStatus, theme: &Theme, selected: bool) -> Hsla {
    if battery.is_critical() {
        theme.error()
    } else if battery.is_charging {
        theme.success()
    } else if battery.is_low() {
        theme.warning()
    } else if selected {
        theme.on_primary_container()
    } else {
        theme.text()
    }
}

impl ShellApplet for SearchApplet {
    fn module(&self) -> BarModule {
        BarModule::Launcher
    }

    fn render_bar(&self, ctx: &BarContext<'_>, _cx: &App) -> Option<AnyElement> {
        let display = ctx.display;
        Some(
            Chip::new("bar-launcher")
                .icon("layout-grid.svg")
                .selected(ctx.current == Some(Surface::Launcher))
                .render(ctx.theme)
                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                    cx.stop_propagation();
                    Shell::toggle(Surface::Launcher, Placement { display, x: None }, cx);
                })
                .into_any_element(),
        )
    }

    fn render_launcher_pill(&self, ctx: &LauncherPillContext<'_>, _cx: &App) -> Option<AnyElement> {
        Some(
            ctx.floating_pill("launcher-pill-search", BarModule::Launcher)
                .child(
                    svg()
                        .path("search.svg")
                        .flex_shrink_0()
                        .size(IconSize::Small.rems())
                        .text_color(ctx.icon_color()),
                )
                .child("Search")
                .into_any_element(),
        )
    }

    fn gui(&self) -> AppletGui {
        AppletGui::View {
            build_bar: |window, cx| {
                let view = cx.new(|cx| launcher::UnifiedLauncher::new(window, cx));
                Content {
                    focus: Some(view.read(cx).focus_handle()),
                    view: view.into(),
                }
            },
            build_launcher: |_window, cx| {
                let view = cx.new(launcher::SearchView::new);
                let focus = view.read(cx).focus_handle();
                LauncherView {
                    view: view.into(),
                    focus: Some(focus),
                }
            },
        }
    }
}

impl ShellApplet for WorkspacesApplet {
    fn module(&self) -> BarModule {
        BarModule::Workspaces
    }

    fn render_bar(&self, ctx: &BarContext<'_>, _cx: &App) -> Option<AnyElement> {
        Some(
            div()
                .flex()
                .items_center()
                .gap(Spacing::XXSmall.rems())
                .p(Spacing::XXSmall.rems())
                .rounded_full()
                .bg(ctx.theme.surface_container_high())
                .children(render_workspaces_items(
                    "bar-workspace",
                    ctx.snapshot,
                    ctx.theme,
                    size::BAR_CHIP - 4.0,
                ))
                .into_any_element(),
        )
    }

    fn render_launcher_pill(&self, ctx: &LauncherPillContext<'_>, _cx: &App) -> Option<AnyElement> {
        let theme = ctx.theme;
        let border = if ctx.focused {
            theme.primary()
        } else {
            gpui::transparent_black()
        };
        Some(
            div()
                .id("launcher-pill-workspaces")
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(Spacing::XXSmall.rems())
                .h(units(size::CONTROL))
                .px(Spacing::XSmall.rems())
                .rounded_full()
                .bg(theme.surface_container_high())
                .border_2()
                .border_color(border)
                .children(render_workspaces_items(
                    "launcher-workspace",
                    ctx.snapshot,
                    theme,
                    size::BAR_CHIP - 4.0,
                ))
                .into_any_element(),
        )
    }

    fn gui(&self) -> AppletGui {
        AppletGui::Inline
    }

    fn activate_inline(&self, cx: &mut App) {
        let state = ShellState::global(cx).read(cx);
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
        let next_id = workspaces[(current_idx + 1) % workspaces.len()].id;
        cx.global::<AppState>().compositor.switch_workspace(next_id);
    }
}

impl ShellApplet for MediaAppletDef {
    fn module(&self) -> BarModule {
        BarModule::Media
    }

    fn render_bar(&self, ctx: &BarContext<'_>, _cx: &App) -> Option<AnyElement> {
        let player = ctx.snapshot.player()?;
        let title = if player.artist.is_empty() {
            player.title.clone()
        } else {
            format!("{} — {}", player.title, player.artist)
        };
        Some(
            ctx.applet_chip(
                AppletKind::Media,
                Chip::new("bar-media")
                    .icon(if player.is_playing {
                        "music.svg"
                    } else {
                        "pause.svg"
                    })
                    .label(title)
                    .max_width(240.0),
            ),
        )
    }

    fn render_launcher_pill(&self, ctx: &LauncherPillContext<'_>, _cx: &App) -> Option<AnyElement> {
        let player = ctx.snapshot.player()?;
        let icon_color = if ctx.active {
            ctx.theme.on_primary()
        } else {
            ctx.theme.primary()
        };
        Some(
            ctx.floating_pill("launcher-pill-media", BarModule::Media)
                .when(!ctx.active, |pill| {
                    pill.bg(ctx.theme.surface_container_high())
                })
                .max_w(units(148.0))
                .child(
                    svg()
                        .path(if player.is_playing {
                            "music.svg"
                        } else {
                            "pause.svg"
                        })
                        .flex_shrink_0()
                        .size(IconSize::Small.rems())
                        .text_color(icon_color),
                )
                .child(div().min_w_0().truncate().child(player.title.clone()))
                .into_any_element(),
        )
    }

    fn gui(&self) -> AppletGui {
        AppletGui::View {
            build_bar: |_window, cx| Content {
                view: cx.new(media::MediaApplet::new).into(),
                focus: None,
            },
            build_launcher: |_window, cx| {
                let view = cx.new(media::MediaApplet::new);
                let focus = view.read(cx).focus_handle();
                LauncherView {
                    view: view.into(),
                    focus: Some(focus),
                }
            },
        }
    }
}

impl ShellApplet for ClockAppletDef {
    fn module(&self) -> BarModule {
        BarModule::Clock
    }

    fn render_bar(&self, ctx: &BarContext<'_>, _cx: &App) -> Option<AnyElement> {
        Some(ctx.applet_chip(
            AppletKind::Calendar,
            Chip::new("bar-clock").label(format!("{}  {}", ctx.snapshot.date, ctx.snapshot.time)),
        ))
    }

    fn render_launcher_pill(&self, ctx: &LauncherPillContext<'_>, _cx: &App) -> Option<AnyElement> {
        Some(
            ctx.floating_pill("launcher-pill-clock", BarModule::Clock)
                .child(ctx.snapshot.time.clone())
                .into_any_element(),
        )
    }

    fn gui(&self) -> AppletGui {
        AppletGui::View {
            build_bar: |_window, cx| Content {
                view: cx.new(calendar::CalendarApplet::new).into(),
                focus: None,
            },
            build_launcher: |_window, cx| {
                let view = cx.new(calendar::CalendarApplet::new);
                let focus = view.read(cx).focus_handle();
                LauncherView {
                    view: view.into(),
                    focus: Some(focus),
                }
            },
        }
    }
}

impl ShellApplet for TrayAppletDef {
    fn module(&self) -> BarModule {
        BarModule::Tray
    }

    fn render_bar(&self, ctx: &BarContext<'_>, _cx: &App) -> Option<AnyElement> {
        if ctx.snapshot.tray.is_empty() {
            return Some(
                Chip::new("bar-tray-empty")
                    .icon("package.svg")
                    .icon_color(ctx.theme.text_muted())
                    .render(ctx.theme)
                    .into_any_element(),
            );
        }
        let display = ctx.display;
        Some(
            div()
                .flex()
                .items_center()
                .gap(Spacing::XXSmall.rems())
                .children(ctx.snapshot.tray.iter().enumerate().map(|(index, item)| {
                    let image = item
                        .icon_file_path
                        .clone()
                        .map(PathBuf::from)
                        .or_else(|| services::icons::resolve_icon_name(&item.icon_name));
                    let chip = Chip::new(ElementId::named_usize("bar-tray", index));
                    let chip = if image.is_some() {
                        chip.image(image)
                    } else {
                        chip.icon("package.svg")
                    };
                    let has_menu = !item.menu_items.is_empty();
                    chip.render(ctx.theme)
                        .on_click(move |_, _, cx| {
                            cx.global::<AppState>().sni_host.activate_item(index);
                        })
                        .on_mouse_down(MouseButton::Right, move |event, _, cx| {
                            cx.stop_propagation();
                            if has_menu {
                                Shell::toggle(
                                    Surface::Applet(AppletKind::TrayMenu(index)),
                                    Placement::at(display, event.position.x),
                                    cx,
                                );
                            }
                        })
                }))
                .into_any_element(),
        )
    }

    fn render_launcher_pill(&self, ctx: &LauncherPillContext<'_>, _cx: &App) -> Option<AnyElement> {
        let theme = ctx.theme;
        let icon_color = ctx.icon_color();
        if ctx.snapshot.tray.is_empty() {
            return Some(
                ctx.floating_pill("launcher-pill-tray", BarModule::Tray)
                    .px(Spacing::Medium.rems())
                    .child(
                        svg()
                            .path("package.svg")
                            .flex_shrink_0()
                            .size(IconSize::Small.rems())
                            .text_color(icon_color),
                    )
                    .into_any_element(),
            );
        }
        Some(
            ctx.floating_pill("launcher-pill-tray", BarModule::Tray)
                .when(!ctx.active, |pill| pill.bg(theme.surface_container_high()))
                .px(Spacing::Small.rems())
                .gap(Spacing::XSmall.rems())
                .children(
                    ctx.snapshot
                        .tray
                        .iter()
                        .take(4)
                        .enumerate()
                        .map(|(idx, item)| {
                            let image =
                                item.icon_file_path.clone().map(PathBuf::from).or_else(|| {
                                    services::icons::resolve_icon_name(&item.icon_name)
                                });
                            div()
                                .id(ElementId::named_usize("launcher-tray-icon", idx))
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(units(22.0))
                                .rounded_full()
                                .bg(if ctx.active {
                                    theme.primary_container()
                                } else {
                                    theme.surface_container_highest()
                                })
                                .child(match image {
                                    Some(path) => {
                                        img(path).size(IconSize::Small.rems()).into_any_element()
                                    }
                                    None => svg()
                                        .path("package.svg")
                                        .size(IconSize::XSmall.rems())
                                        .text_color(icon_color)
                                        .into_any_element(),
                                })
                        }),
                )
                .into_any_element(),
        )
    }

    fn gui(&self) -> AppletGui {
        AppletGui::View {
            build_bar: |_window, cx| Content {
                view: cx.new(launcher::TrayLauncherApplet::new).into(),
                focus: None,
            },
            build_launcher: |_window, cx| {
                let view = cx.new(launcher::TrayLauncherApplet::new);
                let focus = view.read(cx).focus_handle();
                LauncherView {
                    view: view.into(),
                    focus: Some(focus),
                }
            },
        }
    }
}

impl ShellApplet for NotificationsAppletDef {
    fn module(&self) -> BarModule {
        BarModule::Notifications
    }

    fn render_bar(&self, ctx: &BarContext<'_>, _cx: &App) -> Option<AnyElement> {
        let chip = Chip::new("bar-notifications").icon(if ctx.snapshot.do_not_disturb {
            "bell-off.svg"
        } else if ctx.snapshot.notification_count > 0 {
            "bell-ring.svg"
        } else {
            "bell.svg"
        });
        let chip = if ctx.snapshot.notification_count > 0 {
            chip.label(ctx.snapshot.notification_count.to_string())
        } else {
            chip
        };
        Some(ctx.applet_chip(AppletKind::Notifications, chip))
    }

    fn render_launcher_pill(&self, ctx: &LauncherPillContext<'_>, _cx: &App) -> Option<AnyElement> {
        let icon_path = if ctx.snapshot.do_not_disturb {
            "bell-off.svg"
        } else if ctx.snapshot.notification_count > 0 {
            "bell-ring.svg"
        } else {
            "bell.svg"
        };
        Some(
            ctx.floating_pill("launcher-pill-notifications", BarModule::Notifications)
                .child(
                    svg()
                        .path(icon_path)
                        .flex_shrink_0()
                        .size(IconSize::Small.rems())
                        .text_color(ctx.icon_color()),
                )
                .when(ctx.snapshot.notification_count > 0, |pill| {
                    pill.child(ctx.snapshot.notification_count.to_string())
                })
                .into_any_element(),
        )
    }

    fn gui(&self) -> AppletGui {
        AppletGui::View {
            build_bar: |_window, cx| {
                let view = cx.new(notifications::NotificationsApplet::new);
                Content {
                    focus: Some(view.read(cx).focus_handle()),
                    view: view.into(),
                }
            },
            build_launcher: |_window, cx| {
                let view = cx.new(notifications::NotificationsApplet::new);
                let focus = view.read(cx).focus_handle();
                LauncherView {
                    view: view.into(),
                    focus: Some(focus),
                }
            },
        }
    }
}

impl ShellApplet for ClipboardAppletDef {
    fn module(&self) -> BarModule {
        BarModule::Clipboard
    }

    fn render_bar(&self, ctx: &BarContext<'_>, _cx: &App) -> Option<AnyElement> {
        Some(ctx.applet_chip(
            AppletKind::Clipboard,
            Chip::new("bar-clipboard").icon("clipboard-list.svg"),
        ))
    }

    fn render_launcher_pill(&self, ctx: &LauncherPillContext<'_>, _cx: &App) -> Option<AnyElement> {
        Some(
            ctx.floating_pill("launcher-pill-clipboard", BarModule::Clipboard)
                .px(Spacing::Medium.rems())
                .child(
                    svg()
                        .path("clipboard-list.svg")
                        .flex_shrink_0()
                        .size(IconSize::Small.rems())
                        .text_color(ctx.icon_color()),
                )
                .into_any_element(),
        )
    }

    fn gui(&self) -> AppletGui {
        AppletGui::View {
            build_bar: |_window, cx| {
                let view = cx.new(clipboard::ClipboardApplet::new);
                Content {
                    focus: Some(view.read(cx).focus_handle()),
                    view: view.into(),
                }
            },
            build_launcher: |_window, cx| {
                let view = cx.new(clipboard::ClipboardApplet::new);
                let focus = view.read(cx).focus_handle();
                LauncherView {
                    view: view.into(),
                    focus: Some(focus),
                }
            },
        }
    }
}

impl ShellApplet for RecorderAppletDef {
    fn module(&self) -> BarModule {
        BarModule::Recorder
    }

    fn render_bar(&self, ctx: &BarContext<'_>, _cx: &App) -> Option<AnyElement> {
        let chip = Chip::new("bar-record");
        let chip = match ctx.snapshot.record {
            RecordStatus::Stopped => chip.icon("video.svg"),
            status => chip
                .icon(if status == RecordStatus::Paused {
                    "pause.svg"
                } else {
                    "video.svg"
                })
                .icon_color(ctx.theme.error())
                .label(format!(
                    "{}:{:02}",
                    ctx.snapshot.record_seconds / 60,
                    ctx.snapshot.record_seconds % 60
                )),
        };
        Some(ctx.applet_chip(AppletKind::Record, chip))
    }

    fn render_launcher_pill(&self, ctx: &LauncherPillContext<'_>, _cx: &App) -> Option<AnyElement> {
        let active_rec = ctx.snapshot.record != RecordStatus::Stopped;
        let icon_path = if ctx.snapshot.record == RecordStatus::Paused {
            "pause.svg"
        } else {
            "video.svg"
        };
        let icon_color = if active_rec {
            ctx.theme.error()
        } else {
            ctx.icon_color()
        };
        Some(
            ctx.floating_pill("launcher-pill-recorder", BarModule::Recorder)
                .px(Spacing::Medium.rems())
                .child(
                    svg()
                        .path(icon_path)
                        .flex_shrink_0()
                        .size(IconSize::Small.rems())
                        .text_color(icon_color),
                )
                .when(active_rec, |pill| {
                    pill.child(format!(
                        "{}:{:02}",
                        ctx.snapshot.record_seconds / 60,
                        ctx.snapshot.record_seconds % 60
                    ))
                })
                .into_any_element(),
        )
    }

    fn gui(&self) -> AppletGui {
        AppletGui::View {
            build_bar: |_window, cx| {
                let view = cx.new(record::RecordApplet::new);
                Content {
                    focus: Some(view.read(cx).focus_handle()),
                    view: view.into(),
                }
            },
            build_launcher: |_window, cx| {
                let view = cx.new(record::RecordApplet::new);
                let focus = view.read(cx).focus_handle();
                LauncherView {
                    view: view.into(),
                    focus: Some(focus),
                }
            },
        }
    }
}

impl ShellApplet for ShelfAppletDef {
    fn module(&self) -> BarModule {
        BarModule::Shelf
    }

    fn render_bar(&self, ctx: &BarContext<'_>, _cx: &App) -> Option<AnyElement> {
        let chip = Chip::new("bar-shelf").icon("folder.svg");
        let chip = if ctx.snapshot.shelf_count > 0 {
            chip.label(ctx.snapshot.shelf_count.to_string())
        } else {
            chip
        };
        Some(
            chip.selected(ctx.current == Some(Surface::Applet(AppletKind::Shelf)))
                .render(ctx.theme)
                .on_mouse_down(
                    MouseButton::Left,
                    ctx.toggle(Surface::Applet(AppletKind::Shelf)),
                )
                .on_drop(|paths: &ExternalPaths, _, cx| {
                    cx.global::<AppState>().shelf.add_paths(paths.paths());
                    ShellState::refresh_now(cx);
                })
                .into_any_element(),
        )
    }

    fn render_launcher_pill(&self, ctx: &LauncherPillContext<'_>, _cx: &App) -> Option<AnyElement> {
        Some(
            ctx.floating_pill("launcher-pill-shelf", BarModule::Shelf)
                .px(Spacing::Medium.rems())
                .child(
                    svg()
                        .path("folder.svg")
                        .flex_shrink_0()
                        .size(IconSize::Small.rems())
                        .text_color(ctx.icon_color()),
                )
                .when(ctx.snapshot.shelf_count > 0, |pill| {
                    pill.child(ctx.snapshot.shelf_count.to_string())
                })
                .on_drop(|paths: &ExternalPaths, _, cx| {
                    cx.global::<AppState>().shelf.add_paths(paths.paths());
                    ShellState::refresh_now(cx);
                })
                .into_any_element(),
        )
    }

    fn gui(&self) -> AppletGui {
        AppletGui::View {
            build_bar: |_window, cx| {
                let view = cx.new(shelf::ShelfApplet::new);
                Content {
                    focus: Some(view.read(cx).focus_handle()),
                    view: view.into(),
                }
            },
            build_launcher: |_window, cx| {
                let view = cx.new(shelf::ShelfApplet::new);
                let focus = view.read(cx).focus_handle();
                LauncherView {
                    view: view.into(),
                    focus: Some(focus),
                }
            },
        }
    }
}

impl ShellApplet for KeyboardLayoutApplet {
    fn module(&self) -> BarModule {
        BarModule::KeyboardLayout
    }

    fn render_bar(&self, ctx: &BarContext<'_>, _cx: &App) -> Option<AnyElement> {
        let layout = ctx.snapshot.keyboard_layout.clone()?;
        Some(
            Chip::new("bar-keyboard-layout")
                .label(layout)
                .render(ctx.theme)
                .font_weight(FontWeight::MEDIUM)
                .on_click(|_, _, cx| {
                    cx.global::<AppState>().compositor.switch_keyboard_layout();
                })
                .into_any_element(),
        )
    }

    fn render_launcher_pill(&self, ctx: &LauncherPillContext<'_>, _cx: &App) -> Option<AnyElement> {
        let layout = ctx.snapshot.keyboard_layout.clone()?;
        Some(
            ctx.floating_pill("launcher-pill-keyboard-layout", BarModule::KeyboardLayout)
                .bg(ctx.theme.surface_container_high())
                .px(Spacing::Medium.rems())
                .child(layout)
                .into_any_element(),
        )
    }

    fn gui(&self) -> AppletGui {
        AppletGui::Inline
    }

    fn activate_inline(&self, cx: &mut App) {
        cx.global::<AppState>().compositor.switch_keyboard_layout();
    }
}

impl ShellApplet for SystemAppletDef {
    fn module(&self) -> BarModule {
        BarModule::System
    }

    fn render_bar(&self, ctx: &BarContext<'_>, _cx: &App) -> Option<AnyElement> {
        Some(ctx.applet_chip(AppletKind::System, Chip::new("bar-system").icon("cpu.svg")))
    }

    fn render_launcher_pill(&self, ctx: &LauncherPillContext<'_>, _cx: &App) -> Option<AnyElement> {
        Some(
            ctx.floating_pill("launcher-pill-system", BarModule::System)
                .px(Spacing::Medium.rems())
                .child(
                    svg()
                        .path("cpu.svg")
                        .flex_shrink_0()
                        .size(IconSize::Small.rems())
                        .text_color(ctx.icon_color()),
                )
                .into_any_element(),
        )
    }

    fn gui(&self) -> AppletGui {
        AppletGui::View {
            build_bar: |_window, cx| Content {
                view: cx.new(system::SystemApplet::new).into(),
                focus: None,
            },
            build_launcher: |_window, cx| {
                let view = cx.new(system::SystemApplet::new);
                let focus = view.read(cx).focus_handle();
                LauncherView {
                    view: view.into(),
                    focus: Some(focus),
                }
            },
        }
    }
}

impl ShellApplet for AudioAppletDef {
    fn module(&self) -> BarModule {
        BarModule::Audio
    }

    fn render_bar(&self, ctx: &BarContext<'_>, _cx: &App) -> Option<AnyElement> {
        let audio = &ctx.snapshot.audio;
        Some(
            ctx.applet_chip(
                AppletKind::Audio,
                Chip::new("bar-audio")
                    .icon(volume_icon(audio.volume, audio.is_muted))
                    .when(audio.is_muted, |chip| chip.icon_color(ctx.theme.error())),
            ),
        )
    }

    fn render_launcher_pill(&self, ctx: &LauncherPillContext<'_>, _cx: &App) -> Option<AnyElement> {
        let audio = &ctx.snapshot.audio;
        let color = if audio.is_muted {
            ctx.theme.error()
        } else {
            ctx.icon_color()
        };
        Some(
            ctx.floating_pill("launcher-pill-audio", BarModule::Audio)
                .child(
                    svg()
                        .path(volume_icon(audio.volume, audio.is_muted))
                        .flex_shrink_0()
                        .size(IconSize::Small.rems())
                        .text_color(color),
                )
                .child(format!("{}%", audio.volume.min(100)))
                .into_any_element(),
        )
    }

    fn gui(&self) -> AppletGui {
        AppletGui::View {
            build_bar: |_window, cx| Content {
                view: cx.new(audio::AudioApplet::new).into(),
                focus: None,
            },
            build_launcher: |_window, cx| {
                let view = cx.new(audio::AudioApplet::new);
                let focus = view.read(cx).focus_handle();
                LauncherView {
                    view: view.into(),
                    focus: Some(focus),
                }
            },
        }
    }
}

impl ShellApplet for DisplaysAppletDef {
    fn module(&self) -> BarModule {
        BarModule::Displays
    }

    fn render_bar(&self, ctx: &BarContext<'_>, _cx: &App) -> Option<AnyElement> {
        if ctx.snapshot.displays.is_empty() && ctx.snapshot.keyboard_backlights.is_empty() {
            return None;
        }
        Some(ctx.applet_chip(
            AppletKind::Displays,
            Chip::new("bar-displays").icon("sun.svg"),
        ))
    }

    fn render_launcher_pill(&self, ctx: &LauncherPillContext<'_>, _cx: &App) -> Option<AnyElement> {
        if ctx.snapshot.displays.is_empty() && ctx.snapshot.keyboard_backlights.is_empty() {
            return None;
        }
        Some(
            ctx.floating_pill("launcher-pill-displays", BarModule::Displays)
                .px(Spacing::Medium.rems())
                .child(
                    svg()
                        .path("sun.svg")
                        .flex_shrink_0()
                        .size(IconSize::Small.rems())
                        .text_color(ctx.icon_color()),
                )
                .into_any_element(),
        )
    }

    fn gui(&self) -> AppletGui {
        AppletGui::View {
            build_bar: |_window, cx| Content {
                view: cx.new(displays::DisplaysApplet::new).into(),
                focus: None,
            },
            build_launcher: |_window, cx| {
                let view = cx.new(displays::DisplaysApplet::new);
                let focus = view.read(cx).focus_handle();
                LauncherView {
                    view: view.into(),
                    focus: Some(focus),
                }
            },
        }
    }
}

impl ShellApplet for ControlCenterAppletDef {
    fn module(&self) -> BarModule {
        BarModule::ControlCenter
    }

    fn render_bar(&self, ctx: &BarContext<'_>, _cx: &App) -> Option<AnyElement> {
        let theme = ctx.theme;
        let selected = ctx.current == Some(Surface::Applet(AppletKind::ControlCenter));
        let base = if selected {
            theme.primary_container()
        } else {
            theme.surface_container_high()
        };
        let foreground = if selected {
            theme.on_primary_container()
        } else {
            theme.text()
        };
        let mut chip = Chip::new("bar-control-center")
            .selected(selected)
            .render(theme)
            .bg(base)
            .text_color(foreground)
            .gap(Spacing::Small.rems())
            .children(control_center_icons(ctx.snapshot, theme).into_iter().map(
                |(icon, color)| {
                    svg()
                        .path(icon)
                        .flex_shrink_0()
                        .size(IconSize::Small.rems())
                        .text_color(if selected {
                            theme.on_primary_container()
                        } else {
                            color
                        })
                },
            ));
        if let Some(battery) = ctx.snapshot.battery {
            let color = battery_color(&battery, theme, selected);
            chip = chip
                .child(
                    svg()
                        .path(battery_icon(&battery))
                        .flex_shrink_0()
                        .size(IconSize::Small.rems())
                        .text_color(color),
                )
                .child(format!("{}%", battery.percentage));
        }
        Some(
            chip.on_mouse_down(
                MouseButton::Left,
                ctx.toggle(Surface::Applet(AppletKind::ControlCenter)),
            )
            .into_any_element(),
        )
    }

    fn render_launcher_pill(&self, ctx: &LauncherPillContext<'_>, _cx: &App) -> Option<AnyElement> {
        let theme = ctx.theme;
        let mut pill = ctx
            .floating_pill("launcher-pill-control-center", BarModule::ControlCenter)
            .when(!ctx.active, |pill| pill.bg(theme.surface_container_high()))
            .gap(Spacing::Small.rems())
            .children(control_center_icons(ctx.snapshot, theme).into_iter().map(
                |(icon, color)| {
                    svg()
                        .path(icon)
                        .flex_shrink_0()
                        .size(IconSize::Small.rems())
                        .text_color(if ctx.active {
                            theme.on_primary()
                        } else {
                            color
                        })
                },
            ));
        if let Some(battery) = ctx.snapshot.battery {
            let color = if ctx.active {
                theme.on_primary()
            } else {
                battery_color(&battery, theme, false)
            };
            pill = pill
                .child(
                    svg()
                        .path(battery_icon(&battery))
                        .flex_shrink_0()
                        .size(IconSize::Small.rems())
                        .text_color(color),
                )
                .child(format!("{}%", battery.percentage));
        }
        Some(pill.into_any_element())
    }

    fn gui(&self) -> AppletGui {
        AppletGui::View {
            build_bar: |window, cx| {
                let view = cx.new(|cx| control_center::ControlCenter::new(window, cx));
                Content {
                    focus: Some(view.read(cx).focus_handle()),
                    view: view.into(),
                }
            },
            build_launcher: |window, cx| {
                let view = cx.new(|cx| control_center::ControlCenter::new(window, cx));
                let focus = view.read(cx).focus_handle();
                LauncherView {
                    view: view.into(),
                    focus: Some(focus),
                }
            },
        }
    }
}

fn run_sh(command: impl Into<String>) -> impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static {
    let command = command.into();
    move |_, _, cx| {
        cx.stop_propagation();
        let command = command.clone();
        std::thread::spawn(move || {
            let _ = std::process::Command::new("sh")
                .arg("-c")
                .arg(command)
                .status();
        });
    }
}

impl ShellApplet for WindowControlsAppletDef {
    fn module(&self) -> BarModule {
        BarModule::WindowControls
    }

    fn render_bar(&self, ctx: &BarContext<'_>, cx: &App) -> Option<AnyElement> {
        if cx.global::<AppState>().config.get().bar.mode == BarMode::Launcher {
            return None;
        }
        if !ctx.show_window_controls && !ctx.sticky_window_controls {
            return None;
        }
        let id = ctx.snapshot.active_window_id?;
        let minimize = format!(
            "niri msg action move-window-to-workspace --window-id {id} 9 && niri msg action focus-workspace-previous"
        );
        let maximize = format!("niri msg action maximize-window-to-edges --id {id}");
        let close = format!("niri msg action close-window --id {id}");
        Some(
            div()
                .flex()
                .items_center()
                .gap(Spacing::XXSmall.rems())
                .child(
                    Chip::new("bar-window-minimize")
                        .icon("minus-circle.svg")
                        .render(ctx.theme)
                        .on_mouse_down(MouseButton::Left, run_sh(minimize)),
                )
                .child(
                    Chip::new("bar-window-maximize")
                        .icon("square.svg")
                        .render(ctx.theme)
                        .on_mouse_down(MouseButton::Left, run_sh(maximize)),
                )
                .child(
                    Chip::new("bar-window-close")
                        .icon("x.svg")
                        .render(ctx.theme)
                        .on_mouse_down(MouseButton::Left, run_sh(close)),
                )
                .into_any_element(),
        )
    }

    fn render_launcher_pill(
        &self,
        _ctx: &LauncherPillContext<'_>,
        _cx: &App,
    ) -> Option<AnyElement> {
        None
    }

    fn gui(&self) -> AppletGui {
        AppletGui::Inline
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_bar_module_has_matching_applet_registration() {
        for module in BarModule::ALL {
            assert_eq!(applet(module).module(), module);
        }
    }

    #[test]
    fn inline_and_gui_applets_are_strictly_distinguished() {
        assert!(matches!(
            applet(BarModule::Workspaces).gui(),
            AppletGui::Inline
        ));
        assert!(matches!(
            applet(BarModule::KeyboardLayout).gui(),
            AppletGui::Inline
        ));
        assert!(matches!(
            applet(BarModule::Launcher).gui(),
            AppletGui::View { .. }
        ));
        assert!(matches!(
            applet(BarModule::ControlCenter).gui(),
            AppletGui::View { .. }
        ));
        assert!(matches!(
            applet(BarModule::Tray).gui(),
            AppletGui::View { .. }
        ));
    }
}
