use std::fs;
use std::path::PathBuf;

use fiber::{
    ActivePalette, AppFrame, Destination, Destinations, FieldEvent, InputMode, Lucide, Navigator,
    NavigatorState, Purpose, Route, Screen, SectionHeader, Segments, Setting, Swatches, TextField,
    TextFieldState, Toggle,
};
use gpui_adaptive_colors::{Color, Options};
use gpui_kit::component::{Theme, ThemeMode, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, AppContext, Bounds, Context, ElementId, Entity, Hsla, ObjectFit, Render,
    SharedString, Subscription, Task, Window, WindowBounds, WindowOptions, div, img, px, size,
};
use services::{
    AppConfig, BarEdge, BarMode, ClipboardPosition, CompositorService, ConfigService, IpcCommand,
    OutputInfo,
    wallpaper::WallpaperService,
};

const ACCENT_PRESETS: [(&str, &str, u32); 6] = [
    ("sky", "Sky", 0x70B8FF),
    ("iris", "Iris", 0x9E8CFC),
    ("mint", "Mint", 0x5AD6A0),
    ("amber", "Amber", 0xF5B567),
    ("rose", "Rose", 0xF27999),
    ("teal", "Teal", 0x4CC9C0),
];

#[derive(Clone, Debug, PartialEq, Eq)]
enum SettingsRoute {
    Appearance,
    Wallpapers,
    Bar,
    Apps,
    Clipboard,
    Media,
    LockScreen,
    Record,
}

impl Route for SettingsRoute {}

impl SettingsRoute {
    fn key(&self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::Wallpapers => "wallpapers",
            Self::Bar => "bar",
            Self::Apps => "apps",
            Self::Clipboard => "clipboard",
            Self::Media => "media",
            Self::LockScreen => "lockscreen",
            Self::Record => "record",
        }
    }

    fn from_key(key: &str) -> Self {
        match key {
            "wallpapers" => Self::Wallpapers,
            "bar" => Self::Bar,
            "apps" => Self::Apps,
            "clipboard" => Self::Clipboard,
            "media" => Self::Media,
            "lockscreen" => Self::LockScreen,
            "record" => Self::Record,
            _ => Self::Appearance,
        }
    }
}

struct SettingsApp {
    config: ConfigService,
    wallpaper_service: WallpaperService,
    outputs: Vec<OutputInfo>,
    wallpapers: Vec<PathBuf>,
    current_wallpaper: Option<PathBuf>,
    wallpapers_loading: bool,
    navigator: Entity<NavigatorState<SettingsRoute>>,
    accent_key: SharedString,
    terminal_field: Entity<TextFieldState>,
    browser_field: Entity<TextFieldState>,
    editor_field: Entity<TextFieldState>,
    file_manager_field: Entity<TextFieldState>,
    players_field: Entity<TextFieldState>,
    _subscriptions: Vec<Subscription>,
    _wallpaper_load: Task<()>,
    _outputs_poll: Task<()>,
}

impl SettingsApp {
    fn new(config: ConfigService, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial = config.get();
        let navigator = cx.new(|_| NavigatorState::new(SettingsRoute::Appearance));
        let terminal_field = cx.new(|cx| {
            let mut field = TextFieldState::new(Purpose::Plain, window, cx);
            field.set_value(initial.defaults.terminal.clone(), window, cx);
            field
        });
        let browser_field = cx.new(|cx| {
            let mut field = TextFieldState::new(Purpose::Plain, window, cx);
            field.set_value(initial.defaults.browser.clone(), window, cx);
            field
        });
        let editor_field = cx.new(|cx| {
            let mut field = TextFieldState::new(Purpose::Plain, window, cx);
            field.set_value(initial.defaults.editor.clone(), window, cx);
            field
        });
        let file_manager_field = cx.new(|cx| {
            let mut field = TextFieldState::new(Purpose::Plain, window, cx);
            field.set_value(initial.defaults.file_manager.clone(), window, cx);
            field
        });
        let players_field = cx.new(|cx| {
            let mut field = TextFieldState::new(Purpose::Plain, window, cx);
            field.set_value(initial.mpris.players.join(", "), window, cx);
            field
        });

        let mut subscriptions = vec![cx.observe(&navigator, |_, _, cx| cx.notify())];

        subscriptions.push(
            cx.subscribe(&terminal_field, |this, field, event: &FieldEvent, cx| {
                if matches!(event, FieldEvent::Submit | FieldEvent::Blur) {
                    let value = field.read(cx).value(cx).to_string();
                    this.update_config(cx, |cfg| cfg.defaults.terminal = value);
                }
            }),
        );
        subscriptions.push(
            cx.subscribe(&browser_field, |this, field, event: &FieldEvent, cx| {
                if matches!(event, FieldEvent::Submit | FieldEvent::Blur) {
                    let value = field.read(cx).value(cx).to_string();
                    this.update_config(cx, |cfg| cfg.defaults.browser = value);
                }
            }),
        );
        subscriptions.push(
            cx.subscribe(&editor_field, |this, field, event: &FieldEvent, cx| {
                if matches!(event, FieldEvent::Submit | FieldEvent::Blur) {
                    let value = field.read(cx).value(cx).to_string();
                    this.update_config(cx, |cfg| cfg.defaults.editor = value);
                }
            }),
        );
        subscriptions.push(cx.subscribe(
            &file_manager_field,
            |this, field, event: &FieldEvent, cx| {
                if matches!(event, FieldEvent::Submit | FieldEvent::Blur) {
                    let value = field.read(cx).value(cx).to_string();
                    this.update_config(cx, |cfg| cfg.defaults.file_manager = value);
                }
            },
        ));
        subscriptions.push(
            cx.subscribe(&players_field, |this, field, event: &FieldEvent, cx| {
                if matches!(event, FieldEvent::Submit | FieldEvent::Blur) {
                    let raw = field.read(cx).value(cx).to_string();
                    let list: Vec<String> = raw
                        .split(',')
                        .map(|item| item.trim().to_string())
                        .filter(|item| !item.is_empty())
                        .collect();
                    this.update_config(cx, |cfg| cfg.mpris.players = list);
                }
            }),
        );

        let compositor = {
            let _guard = services::tokio_handle().enter();
            CompositorService::new()
        };
        let outputs = compositor.get_outputs();
        let wallpaper_service = {
            let _guard = services::tokio_handle().enter();
            WallpaperService::new(compositor.clone())
        };
        let current_wallpaper = wallpaper_service.get_current();
        let wallpaper_load = cx.spawn(async move |this, cx| {
            let Ok(list) = services::spawn_blocking(scan_wallpapers).await else {
                return;
            };
            let _ = this.update(cx, |app: &mut SettingsApp, cx| {
                app.wallpapers = list;
                app.wallpapers_loading = false;
                cx.notify();
            });
        });
        let outputs_poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(2))
                    .await;
                let poller = compositor.clone();
                let Ok(list) = services::spawn_blocking(move || poller.get_outputs()).await else {
                    continue;
                };
                let alive = this
                    .update(cx, |app: &mut SettingsApp, cx| {
                        if app.outputs != list {
                            app.outputs = list;
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });

        Self {
            config,
            wallpaper_service,
            outputs,
            wallpapers: Vec::new(),
            current_wallpaper,
            wallpapers_loading: true,
            navigator,
            accent_key: SharedString::from("sky"),
            terminal_field,
            browser_field,
            editor_field,
            file_manager_field,
            players_field,
            _subscriptions: subscriptions,
            _wallpaper_load: wallpaper_load,
            _outputs_poll: outputs_poll,
        }
    }

    fn set_wallpaper(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let service = self.wallpaper_service.clone();
        let target = path.clone();
        cx.spawn(async move |this, cx| {
            let applied = services::spawn_blocking(move || service.set_wallpaper(target))
                .await
                .unwrap_or(false);
            if applied {
                let _ = services::send_ipc_command("starshell", &IpcCommand::ReloadConfig);
                let _ = this.update(cx, |app: &mut SettingsApp, cx| {
                    app.current_wallpaper = Some(path);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn render_wallpapers(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = cx.palette();
        let mut content = v_flex()
            .gap_4()
            .p_4()
            .child(SectionHeader::new("Wallpapers"));

        if self.wallpapers_loading {
            content = content.child(
                div()
                    .text_color(palette.on_surface_variant)
                    .child("Loading wallpapers…"),
            );
        } else if self.wallpapers.is_empty() {
            content = content.child(
                div()
                    .text_color(palette.on_surface_variant)
                    .child("Place images in ~/Wallpapers or ~/Pictures/Wallpapers"),
            );
        } else {
            let mut rows = Vec::new();
            for (row_idx, chunk) in self.wallpapers.chunks(3).enumerate() {
                let mut row = h_flex().w_full().gap_3();
                for (col_idx, path) in chunk.iter().enumerate() {
                    let is_current = self.current_wallpaper.as_ref() == Some(path);
                    let target = path.clone();
                    let idx = row_idx * 3 + col_idx;
                    row = row.child(
                        div()
                            .id(ElementId::named_usize("settings-wallpaper", idx))
                            .flex_1()
                            .min_w_0()
                            .h(px(120.))
                            .rounded(px(16.))
                            .overflow_hidden()
                            .border_2()
                            .border_color(if is_current {
                                palette.primary
                            } else {
                                palette.outline_variant
                            })
                            .bg(palette.surface_high)
                            .cursor_pointer()
                            .on_click(cx.listener(move |app, _, _, cx| {
                                app.set_wallpaper(target.clone(), cx);
                            }))
                            .child(img(path.clone()).size_full().object_fit(ObjectFit::Cover)),
                    );
                }
                for _ in chunk.len()..3 {
                    row = row.child(div().flex_1().min_w_0());
                }
                rows.push(row);
            }
            content = content.children(rows);
        }

        Screen::new("wallpapers", "Wallpapers")
            .subtitle("Choose your desktop background")
            .root(true)
            .content(content)
            .into_any_element()
    }

    fn update_config(&self, cx: &mut Context<Self>, mutate: impl FnOnce(&mut AppConfig)) {
        if self.config.update(mutate).is_ok() {
            services::spawn_blocking(|| {
                let _ =
                    services::send_ipc_command("starshell", &services::IpcCommand::ReloadConfig);
                let _ = services::send_ipc_command(
                    "starshell-lock",
                    &services::IpcCommand::ReloadConfig,
                );
            });
        }
        cx.notify();
    }

    fn apply_theme_mode(dark: bool, window: &mut Window, cx: &mut App) {
        let mode = if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        Theme::change(mode, Some(window), cx);
    }

    fn render_appearance(&self, cfg: &AppConfig, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity();
        let dark_mode = cfg.ui.dark_mode;
        let dynamic_colors = cfg.ui.dynamic_colors;
        let reduce_motion = cfg.ui.reduce_motion;
        let clock_24 = cfg.ui.clock_24_hour;
        let panel_scale = cfg.ui.clamped_panel_scale();
        let scale_key = if panel_scale <= 0.85 {
            "0.8"
        } else if panel_scale <= 0.95 {
            "0.9"
        } else if panel_scale <= 1.05 {
            "1.0"
        } else {
            "1.1"
        };

        let mut swatches = Swatches::new("accent-swatches", Some(self.accent_key.clone()));
        for (key, name, rgb) in ACCENT_PRESETS {
            swatches = swatches.swatch(key, name, rgb_to_hsla(rgb));
        }
        let swatches = swatches.on_pick({
            let this = this.clone();
            move |picked, _, cx| {
                if let Some(key) = picked
                    && let Some(&(_, _, rgb)) =
                        ACCENT_PRESETS.iter().find(|(k, _, _)| *k == key.as_ref())
                {
                    let key = key.clone();
                    gpui_adaptive_colors::set_source(Color::from_u32(rgb), cx);
                    this.update(cx, |app, cx| {
                        app.accent_key = key;
                        cx.notify();
                    });
                }
            }
        });

        let content = v_flex()
            .gap_4()
            .p_4()
            .child(SectionHeader::new("Theme"))
            .child(
                Setting::new("Dark mode")
                    .detail("Switch between Material 3 dark and light surfaces")
                    .control(
                        Toggle::new("dark-mode", "", dark_mode)
                            .immediate(true)
                            .on_change({
                                let this = this.clone();
                                move |on, window, cx| {
                                    Self::apply_theme_mode(on, window, cx);
                                    this.update(cx, |app, cx| {
                                        app.update_config(cx, |cfg| cfg.ui.dark_mode = on);
                                    });
                                }
                            }),
                    ),
            )
            .child(
                Setting::new("Dynamic wallpaper colors")
                    .detail("Extract the shell accent palette from the active wallpaper")
                    .control(
                        Toggle::new("dynamic-colors", "", dynamic_colors)
                            .immediate(true)
                            .on_change({
                                let this = this.clone();
                                move |on, _, cx| {
                                    this.update(cx, |app, cx| {
                                        app.update_config(cx, |cfg| cfg.ui.dynamic_colors = on);
                                    });
                                }
                            }),
                    ),
            )
            .child(
                Setting::new("Preview accent seed")
                    .detail("Preview Material 3 Expressive tonal palettes in this window")
                    .below(swatches),
            )
            .child(SectionHeader::new("Behavior"))
            .child(
                Setting::new("24-hour clock")
                    .detail("Display time in 24-hour format on the bar and calendar")
                    .control(
                        Toggle::new("clock-24", "", clock_24)
                            .immediate(true)
                            .on_change({
                                let this = this.clone();
                                move |on, _, cx| {
                                    this.update(cx, |app, cx| {
                                        app.update_config(cx, |cfg| cfg.ui.clock_24_hour = on);
                                    });
                                }
                            }),
                    ),
            )
            .child(
                Setting::new("Reduce motion")
                    .detail("Disable expressive spring transitions across the shell")
                    .control(
                        Toggle::new("reduce-motion", "", reduce_motion)
                            .immediate(true)
                            .on_change({
                                let this = this.clone();
                                move |on, _, cx| {
                                    this.update(cx, |app, cx| {
                                        app.update_config(cx, |cfg| cfg.ui.reduce_motion = on);
                                    });
                                }
                            }),
                    ),
            )
            .child(
                Setting::new("Overlay scale")
                    .detail("Scale popups, notifications, launcher, quick settings, and dialogs")
                    .control(
                        Segments::new("panel-scale", scale_key)
                            .fill(false)
                            .segment("0.8", "80%")
                            .segment("0.9", "90%")
                            .segment("1.0", "100%")
                            .segment("1.1", "110%")
                            .on_change(move |key, _, cx| {
                                let scale = match key.as_ref() {
                                    "0.8" => 0.8,
                                    "0.9" => 0.9,
                                    "1.1" => 1.1,
                                    _ => 1.0,
                                };
                                this.update(cx, |app, cx| {
                                    app.update_config(cx, |cfg| cfg.ui.panel_scale = scale);
                                });
                            }),
                    ),
            );

        Screen::new("appearance", "Appearance")
            .subtitle("Material 3 Expressive palette, clock, and motion")
            .root(true)
            .content(content)
            .into_any_element()
    }

    fn render_bar(&self, cfg: &AppConfig, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity();
        let edge_key = match cfg.bar.edge {
            BarEdge::Top => "top",
            BarEdge::Bottom => "bottom",
        };
        let height_key = if cfg.bar.height <= 30.0 {
            "28"
        } else if cfg.bar.height <= 36.0 {
            "34"
        } else {
            "40"
        };

        let mut content = v_flex()
            .gap_4()
            .p_4()
            .child(SectionHeader::new("Placement"))
            .child(
                Setting::new("Panel edge")
                    .detail("Anchor the bar to the top or bottom edge of each monitor")
                    .control(
                        Segments::new("bar-edge", edge_key)
                            .fill(false)
                            .segment("top", "Top")
                            .segment("bottom", "Bottom")
                            .on_change({
                                let this = this.clone();
                                move |key, _, cx| {
                                    let edge = if key.as_ref() == "bottom" {
                                        BarEdge::Bottom
                                    } else {
                                        BarEdge::Top
                                    };
                                    this.update(cx, |app, cx| {
                                        app.update_config(cx, |cfg| cfg.bar.edge = edge);
                                    });
                                }
                            }),
                    ),
            )
            .child(
                Setting::new("Panel height")
                    .detail("Design units scaled with the shell font size")
                    .control(
                        Segments::new("bar-height", height_key)
                            .fill(false)
                            .segment("28", "Compact")
                            .segment("34", "Expressive")
                            .segment("40", "Tall")
                            .on_change({
                                let this = this.clone();
                                move |key, _, cx| {
                                    let height = match key.as_ref() {
                                        "28" => 28.0,
                                        "40" => 40.0,
                                        _ => 34.0,
                                    };
                                    this.update(cx, |app, cx| {
                                        app.update_config(cx, |cfg| cfg.bar.height = height);
                                    });
                                }
                            }),
                    ),
            )
            .child(
                Setting::new("Shell mode")
                    .detail("Choose between the standalone panel bar or applets inside the unified launcher")
                    .control(
                        Segments::new(
                            "bar-mode",
                            match cfg.bar.mode {
                                BarMode::Bar => "bar",
                                BarMode::Launcher => "launcher",
                            },
                        )
                        .fill(false)
                        .segment("bar", "Panel bar")
                        .segment("launcher", "Unified launcher")
                        .on_change({
                            let this = this.clone();
                            move |key, _, cx| {
                                let mode = if key.as_ref() == "launcher" {
                                    BarMode::Launcher
                                } else {
                                    BarMode::Bar
                                };
                                this.update(cx, |app, cx| {
                                    app.update_config(cx, |cfg| cfg.bar.mode = mode);
                                });
                            }
                        }),
                    ),
            )
            .child(
                Setting::new("Auto-hide bar")
                    .detail("Slide the bar away until the pointer touches the screen edge")
                    .control(
                        Toggle::new("bar-autohide", "", cfg.bar.autohide)
                            .immediate(true)
                            .on_change({
                                let this = this.clone();
                                move |on, _, cx| {
                                    this.update(cx, |app, cx| {
                                        app.update_config(cx, |cfg| cfg.bar.autohide = on);
                                    });
                                }
                            }),
                    ),
            )
            .child(
                Setting::new("Hide maximized titlebars")
                    .detail("Hide CSD titlebars on maximized windows when window controls are on the bar (niri)")
                    .control(
                        Toggle::new(
                            "bar-hide-maximized-titlebars",
                            "",
                            cfg.bar.hide_maximized_titlebars,
                        )
                        .immediate(true)
                        .on_change({
                            let this = this.clone();
                            move |on, _, cx| {
                                this.update(cx, |app, cx| {
                                    app.update_config(cx, |cfg| {
                                        cfg.bar.hide_maximized_titlebars = on;
                                    });
                                });
                            }
                        }),
                    ),
            )
            .child(SectionHeader::new("Monitors"))
            .child(
                Setting::new("Show bar on")
                    .detail("Display the panel on every connected screen or only selected monitors")
                    .control(
                        Segments::new(
                            "bar-outputs-mode",
                            if cfg.bar.has_output_filter() {
                                "selected"
                            } else {
                                "all"
                            },
                        )
                        .fill(false)
                        .segment("all", "All")
                        .segment("selected", "Selected")
                        .on_change({
                            let this = this.clone();
                            move |key, _, cx| {
                                let selected_mode = key.as_ref() == "selected";
                                this.update(cx, |app, cx| {
                                    let connected: Vec<String> =
                                        app.outputs.iter().map(|out| out.name.clone()).collect();
                                    app.update_config(cx, |cfg| {
                                        if selected_mode {
                                            if !cfg.bar.has_output_filter() && !connected.is_empty()
                                            {
                                                cfg.bar.outputs = connected;
                                            }
                                        } else {
                                            cfg.bar.outputs.clear();
                                        }
                                    });
                                });
                            }
                        }),
                    ),
            );

        if cfg.bar.has_output_filter() {
            let mut rows: Vec<(String, String)> = self
                .outputs
                .iter()
                .map(|out| (out.name.clone(), out.description()))
                .collect();
            for raw in &cfg.bar.outputs {
                let name = raw.trim();
                if !name.is_empty() && !rows.iter().any(|(existing, _)| existing == name) {
                    rows.push((name.to_string(), "Disconnected".to_string()));
                }
            }
            for (name, detail) in rows {
                let enabled = cfg.bar.outputs.iter().any(|item| item.trim() == name);
                let toggle_id = SharedString::from(format!("bar-output-{name}"));
                let output_name = name.clone();
                content = content.child(
                    Setting::new(name)
                        .detail(detail)
                        .control(
                            Toggle::new(toggle_id, "", enabled)
                                .immediate(true)
                                .on_change({
                                    let this = this.clone();
                                    move |on, _, cx| {
                                        let target = output_name.clone();
                                        this.update(cx, |app, cx| {
                                            app.update_config(cx, |cfg| {
                                                let mut next: Vec<String> = cfg
                                                    .bar
                                                    .outputs
                                                    .iter()
                                                    .map(|item| item.trim().to_string())
                                                    .filter(|item| !item.is_empty() && item != &target)
                                                    .collect();
                                                if on {
                                                    next.push(target);
                                                    cfg.bar.outputs = next;
                                                } else if !next.is_empty() {
                                                    cfg.bar.outputs = next;
                                                }
                                            });
                                        });
                                    }
                                }),
                        ),
                );
            }
        }

        Screen::new("bar", "Bar")
            .subtitle("Panel geometry, edge anchor, and visibility")
            .root(true)
            .content(content)
            .into_any_element()
    }

    fn render_apps(&self, cfg: &AppConfig, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity();
        let content = v_flex()
            .gap_4()
            .p_4()
            .child(SectionHeader::new("Launcher"))
            .child(
                Setting::new("Open windows first")
                    .detail("Show already running application windows before app launch entries")
                    .control(
                        Toggle::new("launcher-windows-first", "", cfg.launcher.open_windows_first)
                            .immediate(true)
                            .on_change(move |on, _, cx| {
                                this.update(cx, |app, cx| {
                                    app.update_config(cx, |cfg| {
                                        cfg.launcher.open_windows_first = on;
                                    });
                                });
                            }),
                    ),
            )
            .child(SectionHeader::new("Default Applications"))
            .child(
                Setting::new("Terminal")
                    .detail("Command launched for terminal shortcuts")
                    .below(TextField::new(&self.terminal_field).label("Terminal command")),
            )
            .child(
                Setting::new("Browser")
                    .detail("Command launched for web links and browser shortcuts")
                    .below(TextField::new(&self.browser_field).label("Browser command")),
            )
            .child(
                Setting::new("Editor")
                    .detail("Default text editor command")
                    .below(TextField::new(&self.editor_field).label("Editor command")),
            )
            .child(
                Setting::new("File manager")
                    .detail("Default file manager command")
                    .below(TextField::new(&self.file_manager_field).label("File manager command")),
            );

        Screen::new("apps", "Applications")
            .subtitle("Preferred commands launched by shell shortcuts")
            .root(true)
            .content(content)
            .into_any_element()
    }

    fn render_clipboard(&self, cfg: &AppConfig, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity();
        let position_key = match cfg.clipboard.position {
            ClipboardPosition::Top => "top",
            ClipboardPosition::Center => "center",
        };
        let content = v_flex()
            .gap_4()
            .p_4()
            .child(SectionHeader::new("Behavior"))
            .child(
                Setting::new("Auto-paste on select")
                    .detail("Paste the selected item directly at the cursor (like Windows Win+V); disable to only copy it to the clipboard")
                    .control(
                        Toggle::new("clipboard-auto-paste", "", cfg.clipboard.auto_paste)
                            .immediate(true)
                            .on_change({
                                let this = this.clone();
                                move |on, _, cx| {
                                    this.update(cx, |app, cx| {
                                        app.update_config(cx, |cfg| {
                                            cfg.clipboard.auto_paste = on;
                                        });
                                    });
                                }
                            }),
                    ),
            )
            .child(SectionHeader::new("Placement"))
            .child(
                Setting::new("Popup position")
                    .detail("Open clipboard history near the top edge or centered on screen")
                    .control(
                        Segments::new("clipboard-position", position_key)
                            .fill(false)
                            .segment("top", "Top")
                            .segment("center", "Center")
                            .on_change(move |key, _, cx| {
                                let position = if key.as_ref() == "center" {
                                    ClipboardPosition::Center
                                } else {
                                    ClipboardPosition::Top
                                };
                                this.update(cx, |app, cx| {
                                    app.update_config(cx, |cfg| {
                                        cfg.clipboard.position = position;
                                    });
                                });
                            }),
                    ),
            );

        Screen::new("clipboard", "Clipboard")
            .subtitle("Paste behavior and clipboard popup placement")
            .root(true)
            .content(content)
            .into_any_element()
    }

    fn render_media(&self, cfg: &AppConfig, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity();
        let content = v_flex()
            .gap_4()
            .p_4()
            .child(SectionHeader::new("MPRIS & Lyrics"))
            .child(
                Setting::new("Show synced lyrics")
                    .detail("Display live lyrics in the lock screen and media views")
                    .control(
                        Toggle::new("mpris-lyrics", "", cfg.mpris.show_lyrics)
                            .immediate(true)
                            .on_change(move |on, _, cx| {
                                this.update(cx, |app, cx| {
                                    app.update_config(cx, |cfg| cfg.mpris.show_lyrics = on);
                                });
                            }),
                    ),
            )
            .child(
                Setting::new("Preferred players")
                    .detail("Comma-separated MPRIS player names prioritized first")
                    .below(TextField::new(&self.players_field).label("Players")),
            );

        Screen::new("media", "Media")
            .subtitle("Player priority and synchronized lyrics")
            .root(true)
            .content(content)
            .into_any_element()
    }

    fn render_lockscreen(&self, cfg: &AppConfig, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity();
        let lock_key = timeout_bucket(cfg.lockscreen.lock_timeout);
        let monitor_key = timeout_bucket(cfg.lockscreen.monitor_off_timeout);

        let content = v_flex()
            .gap_4()
            .p_4()
            .child(SectionHeader::new("Display"))
            .child(
                Setting::new("Show clock")
                    .detail("Display time and date on the lock screen")
                    .control(
                        Toggle::new("lock-clock", "", cfg.lockscreen.show_clock)
                            .immediate(true)
                            .on_change({
                                let this = this.clone();
                                move |on, _, cx| {
                                    this.update(cx, |app, cx| {
                                        app.update_config(cx, |cfg| cfg.lockscreen.show_clock = on);
                                    });
                                }
                            }),
                    ),
            )
            .child(
                Setting::new("Show media player")
                    .detail("Display active track controls on the lock screen")
                    .control(
                        Toggle::new("lock-media", "", cfg.lockscreen.show_media_player)
                            .immediate(true)
                            .on_change({
                                let this = this.clone();
                                move |on, _, cx| {
                                    this.update(cx, |app, cx| {
                                        app.update_config(cx, |cfg| {
                                            cfg.lockscreen.show_media_player = on;
                                        });
                                    });
                                }
                            }),
                    ),
            )
            .child(SectionHeader::new("Idle Timeouts"))
            .child(
                Setting::new("Lock timeout")
                    .detail("Seconds of inactivity before locking the session")
                    .control(
                        Segments::new("lock-timeout", lock_key)
                            .fill(false)
                            .segment("60", "1m")
                            .segment("300", "5m")
                            .segment("600", "10m")
                            .on_change({
                                let this = this.clone();
                                move |key, _, cx| {
                                    if let Ok(seconds) = key.as_ref().parse::<u64>() {
                                        this.update(cx, |app, cx| {
                                            app.update_config(cx, |cfg| {
                                                cfg.lockscreen.lock_timeout = seconds;
                                            });
                                        });
                                    }
                                }
                            }),
                    ),
            )
            .child(
                Setting::new("Monitor off timeout")
                    .detail("Seconds after locking before turning displays off")
                    .control(
                        Segments::new("monitor-timeout", monitor_key)
                            .fill(false)
                            .segment("60", "1m")
                            .segment("300", "5m")
                            .segment("600", "10m")
                            .on_change(move |key, _, cx| {
                                if let Ok(seconds) = key.as_ref().parse::<u64>() {
                                    this.update(cx, |app, cx| {
                                        app.update_config(cx, |cfg| {
                                            cfg.lockscreen.monitor_off_timeout = seconds;
                                        });
                                    });
                                }
                            }),
                    ),
            );

        Screen::new("lockscreen", "Lock Screen")
            .subtitle("Session lock presentation and idle timers")
            .root(true)
            .content(content)
            .into_any_element()
    }

    fn render_record(&self, cfg: &AppConfig, cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity();
        let fps_key = match cfg.record.fps {
            0..=45 => "30",
            46..=90 => "60",
            _ => "120",
        };

        let content = v_flex()
            .gap_4()
            .p_4()
            .child(SectionHeader::new("Capture"))
            .child(
                Setting::new("Frame rate")
                    .detail("Target frames per second for screen recordings")
                    .control(
                        Segments::new("record-fps", fps_key)
                            .fill(false)
                            .segment("30", "30 FPS")
                            .segment("60", "60 FPS")
                            .segment("120", "120 FPS")
                            .on_change({
                                let this = this.clone();
                                move |key, _, cx| {
                                    if let Ok(fps) = key.as_ref().parse::<u32>() {
                                        this.update(cx, |app, cx| {
                                            app.update_config(cx, |cfg| cfg.record.fps = fps);
                                        });
                                    }
                                }
                            }),
                    ),
            )
            .child(
                Setting::new("Quality")
                    .detail("Encoder quality preset")
                    .control(
                        Segments::new("record-quality", cfg.record.quality.clone())
                            .fill(false)
                            .segment("medium", "Medium")
                            .segment("high", "High")
                            .segment("very_high", "Very High")
                            .on_change({
                                let this = this.clone();
                                move |key, _, cx| {
                                    let quality = key.to_string();
                                    this.update(cx, |app, cx| {
                                        app.update_config(cx, |cfg| cfg.record.quality = quality);
                                    });
                                }
                            }),
                    ),
            )
            .child(
                Setting::new("Container")
                    .detail("Output video file format")
                    .control(
                        Segments::new("record-container", cfg.record.container.clone())
                            .fill(false)
                            .segment("mp4", "MP4")
                            .segment("mkv", "MKV")
                            .segment("webm", "WebM")
                            .on_change({
                                let this = this.clone();
                                move |key, _, cx| {
                                    let container = key.to_string();
                                    this.update(cx, |app, cx| {
                                        app.update_config(cx, |cfg| {
                                            cfg.record.container = container;
                                        });
                                    });
                                }
                            }),
                    ),
            )
            .child(
                Setting::new("Include cursor")
                    .detail("Capture the pointer cursor in screen recordings")
                    .control(
                        Toggle::new("record-cursor", "", cfg.record.include_cursor)
                            .immediate(true)
                            .on_change(move |on, _, cx| {
                                this.update(cx, |app, cx| {
                                    app.update_config(cx, |cfg| cfg.record.include_cursor = on);
                                });
                            }),
                    ),
            );

        Screen::new("record", "Recording")
            .subtitle("Video encoder, frame rate, and cursor options")
            .root(true)
            .content(content)
            .into_any_element()
    }

    fn render_route(&self, route: &SettingsRoute, cx: &mut Context<Self>) -> AnyElement {
        let cfg = self.config.get();
        match route {
            SettingsRoute::Appearance => self.render_appearance(&cfg, cx),
            SettingsRoute::Wallpapers => self.render_wallpapers(cx),
            SettingsRoute::Bar => self.render_bar(&cfg, cx),
            SettingsRoute::Apps => self.render_apps(&cfg, cx),
            SettingsRoute::Clipboard => self.render_clipboard(&cfg, cx),
            SettingsRoute::Media => self.render_media(&cfg, cx),
            SettingsRoute::LockScreen => self.render_lockscreen(&cfg, cx),
            SettingsRoute::Record => self.render_record(&cfg, cx),
        }
    }
}

impl Render for SettingsApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _palette = cx.palette();
        let active = self.navigator.read(cx).top().key();
        let navigator = self.navigator.clone();
        let this = cx.entity();

        let destinations = Destinations::new("settings-nav", active)
            .destination(Destination::new(
                "appearance",
                "Appearance",
                Lucide::Palette,
            ))
            .destination(Destination::new(
                "wallpapers",
                "Wallpapers",
                Lucide::Image,
            ))
            .destination(Destination::new("bar", "Bar", Lucide::PanelTop))
            .destination(Destination::new("apps", "Applications", Lucide::AppWindow))
            .destination(Destination::new(
                "clipboard",
                "Clipboard",
                Lucide::ClipboardList,
            ))
            .destination(Destination::new("media", "Media", Lucide::Music))
            .destination(Destination::new("lockscreen", "Lock Screen", Lucide::Lock))
            .destination(Destination::new("record", "Recording", Lucide::Video))
            .on_select(move |key, _, cx| {
                let route = SettingsRoute::from_key(key.as_ref());
                navigator.update(cx, |nav, cx| nav.replace_root(route, cx));
            });

        let bar = destinations.bar(window, cx);
        let pages = Navigator::new("settings-pages", &self.navigator, move |route, _, _, cx| {
            this.update(cx, |app, cx| app.render_route(route, cx))
        })
        .bar(bar);

        AppFrame::new("Starshell Settings")
            .edge_to_edge(true)
            .child(destinations.content(pages))
    }
}

fn timeout_bucket(seconds: u64) -> &'static str {
    if seconds <= 120 {
        "60"
    } else if seconds <= 450 {
        "300"
    } else {
        "600"
    }
}

fn rgb_to_hsla(rgb: u32) -> Hsla {
    let r = ((rgb >> 16) & 0xFF) as f32 / 255.0;
    let g = ((rgb >> 8) & 0xFF) as f32 / 255.0;
    let b = (rgb & 0xFF) as f32 / 255.0;
    gpui_kit::Rgba { r, g, b, a: 1.0 }.into()
}

fn read_shell_accent_seed() -> u32 {
    let base = dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from(".config"))
        .join("starshell")
        .join("themes");
    for file in ["current.toml", "selected.toml"] {
        let Ok(content) = fs::read_to_string(base.join(file)) else {
            continue;
        };
        let Ok(table) = content.parse::<toml::Table>() else {
            continue;
        };
        if let Some(hex) = table
            .get("accent_color")
            .and_then(|value| value.get("hex"))
            .and_then(|value| value.as_str())
            .map(|value| value.trim_start_matches('#'))
            && let Ok(rgb) = u32::from_str_radix(hex, 16)
        {
            return rgb;
        }
    }
    0x70B8FF
}

fn main() -> std::io::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let _guard = runtime.enter();
    services::init_tokio_handle(runtime.handle().clone());

    let config = ConfigService::new();
    let dark_mode = config.get().ui.dark_mode;
    let seed = Color::from_u32(read_shell_accent_seed());

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            gpui_adaptive_colors::init(Options::new(seed).source(seed), cx);
            gpui_android_glue::init(cx);
            fiber::init(InputMode::Pointer, cx);

            let options = WindowOptions {
                app_id: Some("starshell-settings".to_string()),
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(980.), px(680.)),
                    cx,
                ))),
                ..AppFrame::window_options()
            };

            let config = config.clone();
            let _ = gpui_kit::open_window(options, cx, move |window, cx| {
                SettingsApp::apply_theme_mode(dark_mode, window, cx);
                cx.new(|cx| SettingsApp::new(config, window, cx))
            });
        });

    Ok(())
}

fn scan_wallpapers() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join("Wallpapers"));
    }
    if let Some(pictures) = dirs::picture_dir() {
        dirs.push(pictures.join("Wallpapers"));
    }
    if let Some(data) = dirs::data_dir() {
        dirs.push(data.join("wallpapers"));
    }
    let mut results = Vec::new();
    for dir in dirs {
        collect_wallpaper_images(&dir, 2, &mut results);
    }
    results.sort();
    results.dedup();
    results
}

fn collect_wallpaper_images(dir: &std::path::Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && depth > 0 {
            collect_wallpaper_images(&path, depth - 1, out);
        } else if path.is_file()
            && path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    matches!(
                        ext.to_ascii_lowercase().as_str(),
                        "png" | "jpg" | "jpeg" | "webp"
                    )
                })
        {
            out.push(path);
        }
    }
}
