pub mod hyprland;
pub mod keyboard;
pub mod mangowm;
pub mod niri;
pub mod titlebar;

use arc_swap::ArcSwap;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Notify, broadcast};

pub use keyboard::KeyboardLayouts;
pub use titlebar::start_niri_titlebar_enforcer;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FocusedWindowTarget {
    pub id: Option<u64>,
    pub app_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub id: i64,
    pub num: i32,
    pub name: String,
    pub is_special: bool,
    pub special_name: Option<String>,
}

impl Default for WorkspaceInfo {
    fn default() -> Self {
        Self {
            id: 1,
            num: 1,
            name: "1".to_string(),
            is_special: false,
            special_name: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputInfo {
    pub name: String,
    pub make: String,
    pub model: String,
    pub resolution: Option<String>,
}

impl OutputInfo {
    pub fn description(&self) -> String {
        let model = self.model.trim();
        let make = self.make.trim();
        let label = if !model.is_empty() && !model.eq_ignore_ascii_case("unknown") {
            model.to_string()
        } else if !make.is_empty() && !make.eq_ignore_ascii_case("unknown") {
            make.to_string()
        } else {
            String::new()
        };
        match (label.is_empty(), &self.resolution) {
            (false, Some(res)) => format!("{label} · {res}"),
            (false, None) => label,
            (true, Some(res)) => res.clone(),
            (true, None) => "Connected display".to_string(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FocusedWindowState {
    pub id: Option<u64>,
    pub output: Option<String>,
    pub maximized: bool,
    pub fullscreen: bool,
}

pub trait Compositor: Send + Sync {
    fn get_refresh_rate(&self) -> f64;
    fn get_workspace(&self) -> Option<WorkspaceInfo>;
    fn get_workspaces(&self) -> Vec<WorkspaceInfo> {
        vec![]
    }
    fn focused_output(&self) -> Option<String> {
        None
    }
    fn outputs(&self) -> Vec<String> {
        vec![]
    }
    fn focus_output(&self, _output: &str) {}
    fn get_outputs(&self) -> Vec<OutputInfo> {
        vec![]
    }
    fn switch_workspace(&self, _id: i64) {}
    fn focus_notification_target(&self, _target: &crate::NotificationTarget) -> bool {
        false
    }
    fn request_layer_focus(&self) {}
    fn switch_keyboard_layout(&self) {}
    fn logout(&self) -> futures::future::BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(crate::SystemService::logout())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CompositorBackend {
    Hyprland,
    Niri,
    Mango,
}

impl CompositorBackend {
    fn from_env() -> Self {
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        Self::detect(
            &desktop,
            std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some(),
            std::env::var_os(niri_ipc::socket::SOCKET_PATH_ENV).is_some(),
            std::env::var_os(mango_ipc::SOCKET_PATH_ENV).is_some(),
        )
    }

    fn detect(desktop: &str, hyprland: bool, niri: bool, mango: bool) -> Self {
        for component in desktop.split(':') {
            match component.trim().to_ascii_lowercase().as_str() {
                "hyprland" => return Self::Hyprland,
                "niri" => return Self::Niri,
                "mango" | "mangowm" => return Self::Mango,
                _ => {}
            }
        }
        if niri {
            Self::Niri
        } else if hyprland {
            Self::Hyprland
        } else if mango {
            Self::Mango
        } else {
            Self::Niri
        }
    }
}

#[derive(Clone)]
pub struct CompositorService {
    refresh_rate: Arc<ArcSwap<f64>>,
    current_workspace: Arc<ArcSwap<WorkspaceInfo>>,
    workspaces: Arc<ArcSwap<Vec<WorkspaceInfo>>>,
    focused_output: Arc<ArcSwap<Option<String>>>,
    outputs: Arc<ArcSwap<Vec<String>>>,
    workspace_tx: broadcast::Sender<WorkspaceInfo>,
    keyboard_layouts: Arc<ArcSwap<KeyboardLayouts>>,
    keyboard_changed: Arc<Notify>,
    compositor: Arc<dyn Compositor>,
    backend: CompositorBackend,
    mango: Option<mangowm::Mango>,
}

impl CompositorService {
    pub async fn logout(&self) -> anyhow::Result<()> {
        self.compositor.logout().await
    }

    pub fn new() -> Self {
        let refresh_rate = Arc::new(ArcSwap::from_pointee(60.0));
        let backend = CompositorBackend::from_env();
        let mango = (backend == CompositorBackend::Mango).then(mangowm::Mango::new);
        let compositor: Arc<dyn Compositor> = if let Some(backend) = &mango {
            Arc::new(backend.clone())
        } else if backend == CompositorBackend::Hyprland {
            Arc::new(hyprland::Hyprland::new())
        } else {
            Arc::new(niri::Niri::new())
        };
        let initial_ws = compositor.get_workspace().unwrap_or_default();
        let current_workspace = Arc::new(ArcSwap::from_pointee(initial_ws));
        let workspaces = Arc::new(ArcSwap::from_pointee(compositor.get_workspaces()));
        let focused_output = Arc::new(ArcSwap::from_pointee(compositor.focused_output()));
        let outputs = Arc::new(ArcSwap::from_pointee(compositor.outputs()));
        let (workspace_tx, _) = broadcast::channel(32);

        let service = Self {
            refresh_rate,
            current_workspace,
            workspaces,
            focused_output,
            outputs,
            workspace_tx,
            keyboard_layouts: Arc::new(ArcSwap::from_pointee(KeyboardLayouts::default())),
            keyboard_changed: Arc::new(Notify::new()),
            compositor,
            backend,
            mango,
        };

        let service_clone = service.clone();
        if let Some(backend) = service.mango.clone() {
            crate::spawn_tokio(mangowm::run_output_listener(backend));
        }
        crate::spawn_tokio(async move {
            service_clone.run_polling_loop().await;
        });

        let service_workspace = service.clone();
        crate::spawn_tokio(async move {
            service_workspace.run_workspace_events_loop().await;
        });

        let service_list = service.clone();
        crate::spawn_tokio(async move {
            service_list.run_workspace_list_loop().await;
        });

        service
    }

    pub async fn focused_application(&self) -> Option<String> {
        if let Some(mango) = &self.mango {
            return mango.focused_application().await;
        }
        let mut command = match self.backend {
            CompositorBackend::Hyprland => {
                let mut command = tokio::process::Command::new("hyprctl");
                command.args(["-j", "activewindow"]);
                command
            }
            CompositorBackend::Niri => {
                let mut command = tokio::process::Command::new("niri");
                command.args(["msg", "-j", "focused-window"]);
                command
            }
            _ => return None,
        };
        command.kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(1), command.output())
            .await
            .ok()?
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let value: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
        value
            .get("class")
            .or_else(|| value.get("app_id"))?
            .as_str()
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    }

    /// Focused window state along with the output it lives on, evaluated
    /// against that output's own logical geometry instead of the widest screen.
    pub fn focused_window_state(&self) -> FocusedWindowState {
        if self.backend != CompositorBackend::Niri {
            return FocusedWindowState::default();
        }
        let res = std::panic::catch_unwind(|| {
            let Ok(mut socket) = niri_ipc::socket::Socket::connect() else {
                return FocusedWindowState::default();
            };
            let Ok(Ok(niri_ipc::Response::FocusedWindow(Some(window)))) =
                socket.send(niri_ipc::Request::FocusedWindow)
            else {
                return FocusedWindowState::default();
            };
            let output_name = window.workspace_id.and_then(|ws_id| {
                let Ok(Ok(niri_ipc::Response::Workspaces(workspaces))) =
                    socket.send(niri_ipc::Request::Workspaces)
                else {
                    return None;
                };
                workspaces
                    .into_iter()
                    .find(|ws| ws.id == ws_id)
                    .and_then(|ws| ws.output)
            });
            let (out_w, out_h) = output_name
                .as_deref()
                .and_then(|name| {
                    let Ok(Ok(niri_ipc::Response::Outputs(outputs))) =
                        socket.send(niri_ipc::Request::Outputs)
                    else {
                        return None;
                    };
                    let logical = outputs.get(name)?.logical?;
                    Some((logical.width as f64, logical.height as f64))
                })
                .unwrap_or((0.0, 0.0));
            let tile_width = window.layout.tile_size.0;
            let win_w = window.layout.window_size.0 as f64;
            let win_h = window.layout.window_size.1 as f64;
            // A maximized-to-edges window can be narrower than the whole output
            // when another window is visible next to it; 75% still separates it
            // from an ordinary tiled window.
            let maximized = out_w > 0.0 && tile_width >= out_w * 0.75;
            let fullscreen = out_w > 0.0
                && out_h > 0.0
                && (win_w - out_w).abs() <= 5.0
                && (win_h - out_h).abs() <= 5.0;
            FocusedWindowState {
                id: Some(window.id),
                output: output_name,
                maximized,
                fullscreen,
            }
        });
        res.unwrap_or_default()
    }

    pub fn get_refresh_rate(&self) -> f64 {
        **self.refresh_rate.load()
    }

    pub fn get_frame_duration(&self) -> Duration {
        let mut rate = self.get_refresh_rate();
        if rate > 1000.0 {
            rate /= 1000.0;
        }
        let rate = rate.clamp(30.0, 360.0);
        let micros = (1_000_000.0 / rate).round() as u64;
        Duration::from_micros(micros).max(Duration::from_millis(2))
    }

    pub fn get_frame_duration_ms(&self) -> u64 {
        let mut rate = self.get_refresh_rate();
        if rate > 1000.0 {
            rate /= 1000.0;
        }
        let rate = rate.clamp(30.0, 360.0);
        (1000.0 / rate).round().max(1.0) as u64
    }

    pub fn get_workspace(&self) -> WorkspaceInfo {
        (**self.current_workspace.load()).clone()
    }

    pub fn get_outputs(&self) -> Vec<OutputInfo> {
        self.compositor.get_outputs()
    }

    pub fn on_change_workspace(&self) -> broadcast::Receiver<WorkspaceInfo> {
        self.workspace_tx.subscribe()
    }

    pub fn request_layer_focus(&self) {
        self.compositor.request_layer_focus();
    }

    pub fn get_workspaces(&self) -> Vec<WorkspaceInfo> {
        (**self.workspaces.load()).clone()
    }

    pub fn focused_output(&self) -> Option<String> {
        (**self.focused_output.load()).clone()
    }

    pub fn outputs(&self) -> Vec<String> {
        (**self.outputs.load()).clone()
    }

    pub fn focus_output(&self, output: &str) {
        self.compositor.focus_output(output);
        self.focused_output.store(Arc::new(Some(output.to_owned())));
    }

    pub fn is_niri(&self) -> bool {
        self.backend == CompositorBackend::Niri
    }

    pub fn focused_window_target(&self) -> Option<FocusedWindowTarget> {
        if self.backend != CompositorBackend::Niri {
            return None;
        }
        std::panic::catch_unwind(|| {
            let mut socket = niri_ipc::socket::Socket::connect().ok()?;
            let Ok(Ok(niri_ipc::Response::FocusedWindow(Some(window)))) =
                socket.send(niri_ipc::Request::FocusedWindow)
            else {
                return None;
            };
            Some(FocusedWindowTarget {
                id: Some(window.id),
                app_id: window.app_id,
            })
        })
        .ok()
        .flatten()
    }

    pub fn focus_window(&self, id: u64) -> bool {
        if self.backend != CompositorBackend::Niri {
            return false;
        }
        std::panic::catch_unwind(|| {
            let Ok(mut socket) = niri_ipc::socket::Socket::connect() else {
                return false;
            };
            matches!(
                socket.send(niri_ipc::Request::Action(
                    niri_ipc::Action::FocusWindow { id }
                )),
                Ok(Ok(niri_ipc::Response::Handled))
            )
        })
        .unwrap_or(false)
    }

    async fn refresh_workspace_list(&self) {
        let compositor = self.compositor.clone();
        if let Ok(list) = crate::spawn_blocking(move || compositor.get_workspaces()).await
            && **self.workspaces.load() != list
        {
            self.workspaces.store(Arc::new(list));
            let _ = self.workspace_tx.send(self.get_workspace());
        }
    }

    async fn run_workspace_list_loop(&self) {
        let mut changes = self.on_change_workspace();
        loop {
            self.refresh_workspace_list().await;
            tokio::select! {
                change = changes.recv() => {
                    if matches!(change, Err(broadcast::error::RecvError::Closed)) {
                        changes = self.on_change_workspace();
                    }
                }
                _ = tokio::time::sleep(Duration::from_secs(5)) => {}
            }
        }
    }

    pub fn switch_workspace(&self, id: i64) {
        self.compositor.switch_workspace(id);
    }

    pub fn focus_notification_target(&self, target: &crate::NotificationTarget) -> bool {
        self.compositor.focus_notification_target(target)
    }

    pub fn get_keyboard_layouts(&self) -> Arc<KeyboardLayouts> {
        self.keyboard_layouts.load_full()
    }

    pub fn keyboard_changed(&self) -> Arc<Notify> {
        self.keyboard_changed.clone()
    }

    pub fn switch_keyboard_layout(&self) {
        let compositor = self.compositor.clone();
        crate::spawn_tokio(async move {
            let _ = crate::spawn_blocking(move || compositor.switch_keyboard_layout()).await;
        });
    }

    async fn run_workspace_events_loop(&self) {
        if let Some(backend) = &self.mango {
            mangowm::run_events_listener(
                backend.clone(),
                self.current_workspace.clone(),
                self.focused_output.clone(),
                self.outputs.clone(),
                self.workspace_tx.clone(),
            )
            .await;
            return;
        }
        let compositor = self.compositor.clone();
        let initial = crate::spawn_blocking(move || compositor.get_workspace())
            .await
            .ok()
            .flatten();

        if let Some(ws) = initial {
            let prev = self.current_workspace.load();
            if **prev != ws {
                self.current_workspace.store(Arc::new(ws.clone()));
                let _ = self.workspace_tx.send(ws);
            }
        }

        if self.backend == CompositorBackend::Hyprland {
            hyprland::run_events_listener(
                self.current_workspace.clone(),
                self.focused_output.clone(),
                self.workspace_tx.clone(),
            )
            .await;
        } else if self.backend == CompositorBackend::Niri {
            niri::run_events_listener(
                self.current_workspace.clone(),
                self.focused_output.clone(),
                self.workspace_tx.clone(),
                self.keyboard_layouts.clone(),
                self.keyboard_changed.clone(),
            )
            .await;
        }
    }

    async fn run_polling_loop(&self) {
        let use_hyprland = self.backend == CompositorBackend::Hyprland;
        let use_niri = self.backend == CompositorBackend::Niri;

        loop {
            if let Some(backend) = &self.mango {
                backend.refresh().await;
            }
            let mango = self.mango.clone();
            let mut rate = crate::spawn_blocking(move || {
                std::panic::catch_unwind(|| {
                    if let Some(backend) = mango {
                        backend.get_refresh_rate()
                    } else if use_hyprland {
                        hyprland::Hyprland::new().get_refresh_rate()
                    } else if use_niri {
                        niri::Niri::new().get_refresh_rate()
                    } else {
                        60.0
                    }
                })
                .unwrap_or(60.0)
            })
            .await
            .unwrap_or(60.0);

            if rate > 1000.0 {
                rate /= 1000.0;
            }
            let rate = rate.clamp(30.0, 360.0);

            let prev = **self.refresh_rate.load();
            if (prev - rate).abs() > 0.1 {
                crate::log_info!(
                    "COMPOSITOR",
                    "Detected active monitor refresh rate: {rate:.2} Hz (frame duration: {:.2} ms)",
                    1000.0 / rate
                );
            }
            self.refresh_rate.store(Arc::new(rate));

            let compositor = self.compositor.clone();
            if let Ok((active, focused_output, outputs)) = crate::spawn_blocking(move || {
                (
                    compositor.get_workspace(),
                    compositor.focused_output(),
                    compositor.outputs(),
                )
            })
            .await
            {
                if let Some(active) = active {
                    let prev_ws = self.current_workspace.load();
                    if **prev_ws != active {
                        self.current_workspace.store(Arc::new(active.clone()));
                        let _ = self.workspace_tx.send(active);
                    }
                }
                if **self.focused_output.load() != focused_output {
                    self.focused_output.store(Arc::new(focused_output));
                }
                if !outputs.is_empty() && **self.outputs.load() != outputs {
                    self.outputs.store(Arc::new(outputs));
                }
            }

            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }
}

impl Default for CompositorService {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_selection_prefers_current_desktop_over_inherited_sockets() {
        for (desktop, expected) in [
            ("niri", CompositorBackend::Niri),
            ("Niri", CompositorBackend::Niri),
            ("Wayland:niri", CompositorBackend::Niri),
            ("Hyprland", CompositorBackend::Hyprland),
            ("mango", CompositorBackend::Mango),
        ] {
            assert_eq!(
                CompositorBackend::detect(desktop, true, true, true),
                expected,
                "{desktop}",
            );
        }
    }

    #[test]
    fn backend_selection_falls_back_to_session_sockets() {
        assert_eq!(
            CompositorBackend::detect("", false, true, true),
            CompositorBackend::Niri,
        );
        assert_eq!(
            CompositorBackend::detect("", true, false, false),
            CompositorBackend::Hyprland,
        );
        assert_eq!(
            CompositorBackend::detect("", false, false, true),
            CompositorBackend::Mango,
        );
        assert_eq!(
            CompositorBackend::detect("", false, false, false),
            CompositorBackend::Niri,
        );
    }

    #[tokio::test]
    async fn test_compositor_service_workspace_methods() {
        let service = CompositorService::new();
        let mut rx = service.on_change_workspace();

        let initial_ws = service.get_workspace();
        assert!(initial_ws.num >= 1);

        let test_ws = WorkspaceInfo {
            id: 42,
            num: 42,
            name: "42".to_string(),
            is_special: false,
            special_name: None,
        };

        let _ = service.workspace_tx.send(test_ws.clone());
        let received = rx.recv().await;
        assert_eq!(received.ok(), Some(test_ws));
    }

    #[tokio::test]
    async fn test_compositor_service_refresh_rate() {
        let service = CompositorService::new();
        let rate = service.get_refresh_rate();
        assert!(rate >= 30.0);

        let dur = service.get_frame_duration();
        assert!(dur.as_micros() >= 2000);

        let ms = service.get_frame_duration_ms();
        assert!(ms >= 1);

        // Test defensive normalization with mHz (144000 mHz = 144 Hz)
        service.refresh_rate.store(Arc::new(144000.0));
        let dur_144 = service.get_frame_duration();
        assert!(
            dur_144.as_micros() >= 6000 && dur_144.as_micros() <= 8000,
            "144000 mHz should produce ~6944 us, got: {:?}",
            dur_144
        );
        let ms_144 = service.get_frame_duration_ms();
        assert_eq!(ms_144, 7);

        // Test safety floor with extreme values
        service.refresh_rate.store(Arc::new(1_000_000.0));
        let dur_floor = service.get_frame_duration();
        assert!(dur_floor.as_micros() >= 2000);
    }
}
