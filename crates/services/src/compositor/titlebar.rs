use crate::config::{AppConfig, BarLayout, BarMode, BarModule, ConfigService};
use niri_ipc::{Action, Event, Request, Response, socket::Socket};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

const TOL: f64 = 8.0;

const SKIP_APPS: &[&str] = &[
    "google-chrome",
    "chromium",
    "chromium-browser",
    "firefox",
    "firefox-esr",
    "microsoft-edge",
    "brave-browser",
    "opera",
    "code",
    "antigravity-app",
];

static STARTED: OnceLock<()> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WindowState {
    Fullscreen,
    Maximized,
    Other,
}

fn state_file_path() -> PathBuf {
    if let Ok(dir) = std::env::var("XDG_RUNTIME_DIR")
        && !dir.is_empty()
    {
        return PathBuf::from(dir).join("niri-titlebar.forced.json");
    }
    PathBuf::from("/tmp/niri-titlebar.forced.json")
}

fn bar_uses_window_controls(cfg: &AppConfig) -> bool {
    if !cfg.bar.hide_maximized_titlebars || cfg.bar.mode == BarMode::Launcher {
        return false;
    }
    let has_module = |list: &[String]| {
        BarLayout::resolve(list).contains(&BarModule::WindowControls)
    };
    has_module(&cfg.bar.layout.left)
        || has_module(&cfg.bar.layout.middle)
        || has_module(&cfg.bar.layout.right)
}

fn output_has_bar(cfg: &AppConfig, _output_name: Option<&str>) -> bool {
    bar_uses_window_controls(cfg)
}

fn classify(size: Option<(f64, f64)>, logical: Option<(f64, f64)>, panel_h: f64) -> WindowState {
    let (Some((w, h)), Some((ow, oh))) = (size, logical) else {
        return WindowState::Other;
    };
    if (w - ow).abs() <= TOL && (h - oh).abs() <= TOL {
        return WindowState::Fullscreen;
    }
    if (w - ow).abs() <= TOL && (h - (oh - panel_h)).abs() <= TOL {
        return WindowState::Maximized;
    }
    WindowState::Other
}

fn send_action(action: Action) -> bool {
    let Ok(mut socket) = Socket::connect() else {
        return false;
    };
    matches!(socket.send(Request::Action(action)), Ok(Ok(_)))
}

fn fetch_outputs() -> HashMap<String, (f64, f64)> {
    let Ok(mut socket) = Socket::connect() else {
        return HashMap::new();
    };
    let Ok(Ok(Response::Outputs(outputs))) = socket.send(Request::Outputs) else {
        return HashMap::new();
    };
    outputs
        .into_iter()
        .filter_map(|(name, out)| {
            let logical = out.logical?;
            Some((name, (f64::from(logical.width), f64::from(logical.height))))
        })
        .collect()
}

fn fetch_workspace_outputs() -> HashMap<u64, Option<String>> {
    let Ok(mut socket) = Socket::connect() else {
        return HashMap::new();
    };
    let Ok(Ok(Response::Workspaces(workspaces))) = socket.send(Request::Workspaces) else {
        return HashMap::new();
    };
    workspaces
        .into_iter()
        .map(|ws| (ws.id, ws.output))
        .collect()
}

fn fetch_windows() -> (
    HashMap<u64, (f64, f64)>,
    HashMap<u64, String>,
    HashMap<u64, Option<u64>>,
) {
    let mut sizes = HashMap::new();
    let mut apps = HashMap::new();
    let mut workspaces = HashMap::new();
    let Ok(mut socket) = Socket::connect() else {
        return (sizes, apps, workspaces);
    };
    let Ok(Ok(Response::Windows(windows))) = socket.send(Request::Windows) else {
        return (sizes, apps, workspaces);
    };
    for w in windows {
        apps.insert(w.id, w.app_id.unwrap_or_default());
        workspaces.insert(w.id, w.workspace_id);
        let (ww, wh) = w.layout.window_size;
        sizes.insert(w.id, (f64::from(ww), f64::from(wh)));
    }
    (sizes, apps, workspaces)
}

struct Enforcer {
    config: ConfigService,
    outputs: HashMap<String, (f64, f64)>,
    ws_outputs: HashMap<u64, Option<String>>,
    last_sizes: HashMap<u64, (f64, f64)>,
    app_ids: HashMap<u64, String>,
    win_ws: HashMap<u64, Option<u64>>,
    forced: HashSet<u64>,
    ignore: Arc<Mutex<HashSet<u64>>>,
    state_path: PathBuf,
}

impl Enforcer {
    fn new(config: ConfigService) -> Self {
        let state_path = state_file_path();
        let forced = fs::read_to_string(&state_path)
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<u64>>(&s).ok())
            .map(|v| v.into_iter().collect())
            .unwrap_or_default();
        let (last_sizes, app_ids, win_ws) = fetch_windows();
        Self {
            config,
            outputs: fetch_outputs(),
            ws_outputs: fetch_workspace_outputs(),
            last_sizes,
            app_ids,
            win_ws,
            forced,
            ignore: Arc::new(Mutex::new(HashSet::new())),
            state_path,
        }
    }

    fn save(&self) {
        let mut ids: Vec<u64> = self.forced.iter().copied().collect();
        ids.sort_unstable();
        if let Ok(json) = serde_json::to_string(&ids) {
            let _ = fs::write(&self.state_path, json);
        }
    }

    fn window_output(&mut self, wid: u64) -> Option<String> {
        let ws_id = self.win_ws.get(&wid).copied().flatten()?;
        if let Some(out) = self.ws_outputs.get(&ws_id).and_then(|o| o.clone()) {
            return Some(out);
        }
        self.ws_outputs = fetch_workspace_outputs();
        self.ws_outputs.get(&ws_id).and_then(|o| o.clone())
    }

    fn output_logical(&mut self, out_name: Option<&str>) -> Option<(f64, f64)> {
        let name = out_name?;
        if let Some(&logical) = self.outputs.get(name) {
            return Some(logical);
        }
        self.outputs = fetch_outputs();
        self.outputs.get(name).copied()
    }

    fn current_size(wid: u64) -> Option<(f64, f64)> {
        std::thread::sleep(Duration::from_millis(120));
        let (sizes, _, _) = fetch_windows();
        sizes.get(&wid).copied()
    }

    fn switch_on(&mut self, wid: u64, logical: (f64, f64), panel_h: f64) {
        if let Ok(mut guard) = self.ignore.lock() {
            guard.insert(wid);
        }
        self.forced.insert(wid);
        self.save();

        if classify(self.last_sizes.get(&wid).copied(), Some(logical), panel_h)
            == WindowState::Fullscreen
        {
            send_action(Action::FullscreenWindow { id: Some(wid) });
        } else {
            send_action(Action::FullscreenWindow { id: Some(wid) });
            send_action(Action::FullscreenWindow { id: Some(wid) });
        }

        if classify(Self::current_size(wid), Some(logical), panel_h) == WindowState::Maximized {
            send_action(Action::MaximizeWindowToEdges { id: Some(wid) });
        }
        send_action(Action::ToggleWindowedFullscreen { id: Some(wid) });
        if classify(Self::current_size(wid), Some(logical), panel_h) != WindowState::Maximized {
            send_action(Action::MaximizeWindowToEdges { id: Some(wid) });
        }

        let ignore = Arc::clone(&self.ignore);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(1));
            if let Ok(mut guard) = ignore.lock() {
                guard.remove(&wid);
            }
        });
        crate::log_info!("TITLEBAR", "SWITCH on wid={wid}");
    }

    fn switch_off(&mut self, wid: u64) {
        if send_action(Action::ToggleWindowedFullscreen { id: Some(wid) }) {
            self.forced.remove(&wid);
            self.save();
            crate::log_info!("TITLEBAR", "SWITCH off wid={wid}");
        }
    }

    fn handle_window(&mut self, wid: u64, size: Option<(f64, f64)>) {
        if self
            .app_ids
            .get(&wid)
            .is_some_and(|app| SKIP_APPS.contains(&app.as_str()))
        {
            if self.forced.contains(&wid) {
                self.switch_off(wid);
            }
            return;
        }

        let cfg = self.config.get();
        let out_name = self.window_output(wid);
        if !output_has_bar(&cfg, out_name.as_deref()) {
            if self.forced.contains(&wid) {
                self.switch_off(wid);
            }
            return;
        }

        let Some(size) = size else {
            return;
        };
        let Some(logical) = self.output_logical(out_name.as_deref()) else {
            return;
        };
        let panel_h = f64::from(cfg.bar.clamped_height());
        let state = classify(Some(size), Some(logical), panel_h);
        let is_forced = self.forced.contains(&wid);
        match (state, is_forced) {
            (WindowState::Maximized, false) => self.switch_on(wid, logical, panel_h),
            (WindowState::Other, true) => self.switch_off(wid),
            (WindowState::Fullscreen, true) => {
                self.forced.remove(&wid);
                self.save();
            }
            (WindowState::Fullscreen, false) => self.switch_on(wid, logical, panel_h),
            _ => {}
        }
    }

    fn reconcile_all(&mut self) {
        let windows: Vec<(u64, (f64, f64))> =
            self.last_sizes.iter().map(|(&id, &s)| (id, s)).collect();
        for (wid, size) in windows {
            self.handle_window(wid, Some(size));
        }
        self.save();
    }
}

pub fn start_niri_titlebar_enforcer(config: ConfigService) {
    if STARTED.set(()).is_err() {
        return;
    }

    let (reconcile_tx, reconcile_rx) = std::sync::mpsc::channel::<()>();
    let mut cfg_rx = config.subscribe();
    crate::spawn_tokio(async move {
        while cfg_rx.recv().await.is_ok() {
            let _ = reconcile_tx.send(());
        }
    });

    std::thread::spawn(move || {
        let mut enforcer = Enforcer::new(config);
        enforcer.reconcile_all();

        loop {
            while reconcile_rx.try_recv().is_ok() {
                let (sizes, apps, workspaces) = fetch_windows();
                enforcer.last_sizes = sizes;
                enforcer.app_ids = apps;
                enforcer.win_ws = workspaces;
                enforcer.reconcile_all();
            }

            let Ok(mut socket) = Socket::connect() else {
                std::thread::sleep(Duration::from_secs(2));
                continue;
            };
            if !matches!(socket.send(Request::EventStream), Ok(Ok(Response::Handled))) {
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }

            let mut read_event = socket.read_events();
            while let Ok(event) = read_event() {
                while reconcile_rx.try_recv().is_ok() {
                    let (sizes, apps, workspaces) = fetch_windows();
                    enforcer.last_sizes = sizes;
                    enforcer.app_ids = apps;
                    enforcer.win_ws = workspaces;
                    enforcer.reconcile_all();
                }

                match event {
                    Event::WorkspacesChanged { workspaces } => {
                        enforcer.ws_outputs = workspaces
                            .into_iter()
                            .map(|ws| (ws.id, ws.output))
                            .collect();
                    }
                    Event::WindowOpenedOrChanged { window } => {
                        let wid = window.id;
                        enforcer
                            .app_ids
                            .insert(wid, window.app_id.unwrap_or_default());
                        let old_ws = enforcer.win_ws.get(&wid).copied().flatten();
                        let new_ws = window.workspace_id;
                        enforcer.win_ws.insert(wid, new_ws);
                        if new_ws != old_ws && enforcer.forced.contains(&wid) {
                            let ignored = enforcer
                                .ignore
                                .lock()
                                .map(|g| g.contains(&wid))
                                .unwrap_or(false);
                            if !ignored {
                                enforcer.handle_window(wid, None);
                            }
                        }
                    }
                    Event::WindowClosed { id } => {
                        enforcer.forced.remove(&id);
                        enforcer.app_ids.remove(&id);
                        enforcer.win_ws.remove(&id);
                        enforcer.last_sizes.remove(&id);
                        enforcer.save();
                    }
                    Event::WindowLayoutsChanged { changes } => {
                        for (wid, layout) in changes {
                            let ignored = enforcer
                                .ignore
                                .lock()
                                .map(|g| g.contains(&wid))
                                .unwrap_or(false);
                            if ignored {
                                continue;
                            }
                            let size = (
                                f64::from(layout.window_size.0),
                                f64::from(layout.window_size.1),
                            );
                            enforcer.last_sizes.insert(wid, size);
                            enforcer.handle_window(wid, Some(size));
                        }
                    }
                    _ => {}
                }
            }
            std::thread::sleep(Duration::from_secs(1));
        }
    });
}
