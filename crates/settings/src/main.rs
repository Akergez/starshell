use std::fs;
use std::path::PathBuf;

use fiber::{
    ActivePalette, AppFrame, Destination, Destinations, FieldEvent, InputMode, Lucide, Navigator,
    NavigatorState, Purpose, Route, Screen, SectionHeader, Segments, Setting, Swatches, TextField,
    TextFieldState, Toggle,
};
use gpui_adaptive_colors::{Color, Options};
use gpui_kit::component::{Theme, ThemeMode, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, AppContext, Bounds, Context, Entity, Hsla, Render, SharedString, Subscription,
    Window, WindowBounds, WindowOptions, px, size,
};
use services::{AppConfig, BarEdge, ConfigService};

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
    Bar,
    Apps,
    Media,
    LockScreen,
    Record,
}

impl Route for SettingsRoute {}

impl SettingsRoute {
    fn key(&self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::Bar => "bar",
            Self::Apps => "apps",
            Self::Media => "media",
            Self::LockScreen => "lockscreen",
            Self::Record => "record",
        }
    }

    fn from_key(key: &str) -> Self {
        match key {
            "bar" => Self::Bar,
            "apps" => Self::Apps,
            "media" => Self::Media,
            "lockscreen" => Self::LockScreen,
            "record" => Self::Record,
            _ => Self::Appearance,
        }
    }
}

struct SettingsApp {
    config: ConfigService,
    navigator: Entity<NavigatorState<SettingsRoute>>,
    accent_key: SharedString,
    terminal_field: Entity<TextFieldState>,
    browser_field: Entity<TextFieldState>,
    editor_field: Entity<TextFieldState>,
    file_manager_field: Entity<TextFieldState>,
    players_field: Entity<TextFieldState>,
    _subscriptions: Vec<Subscription>,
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

        Self {
            config,
            navigator,
            accent_key: SharedString::from("sky"),
            terminal_field,
            browser_field,
            editor_field,
            file_manager_field,
            players_field,
            _subscriptions: subscriptions,
        }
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
                            .on_change(move |on, _, cx| {
                                this.update(cx, |app, cx| {
                                    app.update_config(cx, |cfg| cfg.ui.reduce_motion = on);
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

        let content = v_flex()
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
                Setting::new("Auto-hide bar")
                    .detail("Slide the bar away until the pointer touches the screen edge")
                    .control(
                        Toggle::new("bar-autohide", "", cfg.bar.autohide)
                            .immediate(true)
                            .on_change(move |on, _, cx| {
                                this.update(cx, |app, cx| {
                                    app.update_config(cx, |cfg| cfg.bar.autohide = on);
                                });
                            }),
                    ),
            );

        Screen::new("bar", "Bar")
            .subtitle("Panel geometry, edge anchor, and visibility")
            .root(true)
            .content(content)
            .into_any_element()
    }

    fn render_apps(&self) -> AnyElement {
        let content = v_flex()
            .gap_4()
            .p_4()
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
            SettingsRoute::Bar => self.render_bar(&cfg, cx),
            SettingsRoute::Apps => self.render_apps(),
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
            .destination(Destination::new("bar", "Bar", Lucide::PanelTop))
            .destination(Destination::new("apps", "Applications", Lucide::AppWindow))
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
