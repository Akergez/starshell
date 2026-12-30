use crate::NotificationTarget;
use crate::compositor::{Compositor, CompositorBackend, KeyboardLayouts, OutputInfo, WorkspaceInfo};
use arc_swap::ArcSwap;
use niri_ipc::{Request, Response, socket::Socket};
use std::collections::HashMap;
use std::panic::catch_unwind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::{Notify, broadcast};

#[derive(Default)]
pub struct Niri;

impl Niri {
    pub fn new() -> Self {
        Self
    }

    pub fn parse_workspace(workspaces: &[niri_ipc::Workspace]) -> Option<WorkspaceInfo> {
        let ws = workspaces
            .iter()
            .find(|w| w.is_focused)
            .or_else(|| workspaces.iter().find(|w| w.is_active))
            .or_else(|| workspaces.first())?;

        let name = match &ws.name {
            Some(n) => n.clone(),
            None => ws.idx.to_string(),
        };

        let (is_special, special_name) = match ws.name.as_deref() {
            Some(n) if n.starts_with("special:") => (
                true,
                Some(n.strip_prefix("special:").unwrap_or(n).to_string()),
            ),
            _ => (false, None),
        };

        Some(WorkspaceInfo {
            id: ws.id as i64,
            num: ws.idx as i32,
            name,
            is_special,
            special_name,
        })
    }

    pub fn parse_focused_output(workspaces: &[niri_ipc::Workspace]) -> Option<String> {
        workspaces
            .iter()
            .find(|w| w.is_focused)
            .or_else(|| workspaces.iter().find(|w| w.is_active))
            .and_then(|w| w.output.clone())
    }
}

impl Compositor for Niri {
    fn logout(&self) -> futures::future::BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async {
            tokio::task::spawn_blocking(|| logout_with_socket(Socket::connect()?)).await?
        })
    }

    fn get_refresh_rate(&self) -> f64 {
        let res = catch_unwind(|| {
            if let Ok(mut socket) = Socket::connect()
                && let Ok(Ok(Response::Outputs(outputs))) = socket.send(Request::Outputs)
            {
                for (_name, output) in outputs {
                    if let Some(mode_idx) = output.current_mode
                        && let Some(mode) = output.modes.get(mode_idx)
                    {
                        let rate = (mode.refresh_rate as f64) / 1000.0;
                        if rate > 0.0 {
                            return rate;
                        }
                    }
                }
            }
            60.0
        });
        res.unwrap_or(60.0)
    }

    fn get_outputs(&self) -> Vec<OutputInfo> {
        let res = catch_unwind(|| {
            let Ok(mut socket) = Socket::connect() else {
                return vec![];
            };
            let Ok(Ok(Response::Outputs(outputs))) = socket.send(Request::Outputs) else {
                return vec![];
            };
            let mut list: Vec<OutputInfo> = outputs
                .into_iter()
                .map(|(name, output)| {
                    let resolution = output
                        .current_mode
                        .and_then(|idx| output.modes.get(idx))
                        .map(|mode| format!("{}×{}", mode.width, mode.height));
                    OutputInfo {
                        name,
                        make: output.make.trim().to_string(),
                        model: output.model.trim().to_string(),
                        resolution,
                    }
                })
                .collect();
            list.sort_by(|a, b| {
                let a_internal = a.name.starts_with("eDP-") || a.name.starts_with("LVDS-");
                let b_internal = b.name.starts_with("eDP-") || b.name.starts_with("LVDS-");
                b_internal.cmp(&a_internal).then_with(|| a.name.cmp(&b.name))
            });
            list
        });
        res.unwrap_or_default()
    }

    fn get_workspace(&self) -> Option<WorkspaceInfo> {
        let res = catch_unwind(|| {
            let Ok(mut socket) = Socket::connect() else {
                return None;
            };
            let Ok(Ok(Response::Workspaces(workspaces))) = socket.send(Request::Workspaces) else {
                return None;
            };
            Self::parse_workspace(&workspaces)
        });
        res.ok().flatten()
    }

    fn get_workspaces(&self) -> Vec<WorkspaceInfo> {
        let res = catch_unwind(|| {
            let Ok(mut socket) = Socket::connect() else {
                return vec![];
            };
            let Ok(Ok(Response::Workspaces(workspaces))) = socket.send(Request::Workspaces) else {
                return vec![];
            };
            let mut list: Vec<WorkspaceInfo> = workspaces
                .iter()
                .map(|ws| {
                    let name = match &ws.name {
                        Some(n) => n.clone(),
                        None => ws.idx.to_string(),
                    };
                    let (is_special, special_name) = match ws.name.as_deref() {
                        Some(n) if n.starts_with("special:") => (
                            true,
                            Some(n.strip_prefix("special:").unwrap_or(n).to_string()),
                        ),
                        _ => (false, None),
                    };
                    WorkspaceInfo {
                        id: ws.id as i64,
                        num: ws.idx as i32,
                        name,
                        is_special,
                        special_name,
                    }
                })
                .collect();
            list.sort_by_key(|w| w.num);
            list
        });
        res.unwrap_or_default()
    }

    fn focused_output(&self) -> Option<String> {
        let res = catch_unwind(|| {
            let Ok(mut socket) = Socket::connect() else {
                return None;
            };
            if let Ok(Ok(Response::FocusedOutput(Some(output)))) =
                socket.send(Request::FocusedOutput)
                && !output.name.is_empty()
            {
                return Some(output.name);
            }
            if let Ok(Ok(Response::Workspaces(workspaces))) = socket.send(Request::Workspaces) {
                return Self::parse_focused_output(&workspaces);
            }
            None
        });
        res.ok().flatten()
    }

    fn outputs(&self) -> Vec<String> {
        let res = catch_unwind(|| {
            let Ok(mut socket) = Socket::connect() else {
                return vec![];
            };
            let Ok(Ok(Response::Outputs(outputs))) = socket.send(Request::Outputs) else {
                return vec![];
            };
            let mut names: Vec<String> = outputs.into_keys().collect();
            names.sort();
            names
        });
        res.unwrap_or_default()
    }

    fn focus_output(&self, output: &str) {
        let output = output.to_owned();
        let _ = catch_unwind(move || {
            let Ok(mut socket) = Socket::connect() else {
                return;
            };
            let _ = socket.send(Request::Action(niri_ipc::Action::FocusMonitor { output }));
        });
    }

    fn switch_workspace(&self, id: i64) {
        let _ = catch_unwind(|| {
            let Ok(mut socket) = Socket::connect() else {
                return;
            };
            let _ = socket.send(Request::Action(niri_ipc::Action::FocusWorkspace {
                reference: niri_ipc::WorkspaceReferenceArg::Id(id as u64),
            }));
        });
    }

    fn focus_notification_target(&self, target: &NotificationTarget) -> bool {
        catch_unwind(|| {
            let Ok(mut socket) = Socket::connect() else {
                return false;
            };
            focus_notification_target_with_socket(&mut socket, target)
        })
        .unwrap_or(false)
    }

    fn request_layer_focus(&self) {}

    fn switch_keyboard_layout(&self) {
        let _ = catch_unwind(|| {
            let Ok(mut socket) = Socket::connect() else {
                return;
            };
            let _ = socket.send(Request::Action(niri_ipc::Action::SwitchLayout {
                layout: niri_ipc::LayoutSwitchTarget::Next,
            }));
        });
    }
}

fn normalize_identifier(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

fn strip_desktop_suffix(value: &str) -> String {
    let lower = normalize_identifier(value);
    lower
        .strip_suffix(".desktop")
        .unwrap_or(&lower)
        .to_string()
}

fn last_segment(value: &str) -> &str {
    value.rsplit('.').next().unwrap_or(value)
}

fn icon_as_app_id(app_icon: &str) -> Option<String> {
    let trimmed = app_icon.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.starts_with("file://")
        || trimmed.contains('/')
    {
        return None;
    }
    Some(normalize_identifier(trimmed))
}

fn score_window_match(window: &niri_ipc::Window, target: &NotificationTarget) -> u8 {
    if let Some(pid) = target.sender_pid
        && window.pid == Some(pid as i32)
    {
        return 100;
    }

    let app_id = window
        .app_id
        .as_deref()
        .map(normalize_identifier)
        .unwrap_or_default();
    let title = window
        .title
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let desktop_entry = target
        .desktop_entry
        .as_deref()
        .map(strip_desktop_suffix)
        .filter(|s| !s.is_empty());
    let app_name = {
        let normalized = normalize_identifier(&target.app_name);
        (!normalized.is_empty()).then_some(normalized)
    };
    let app_icon = icon_as_app_id(&target.app_icon);

    if !app_id.is_empty() {
        if let Some(entry) = desktop_entry.as_deref()
            && app_id == entry
        {
            return 90;
        }
        if let Some(name) = app_name.as_deref()
            && app_id == name
        {
            return 80;
        }
        if let Some(icon) = app_icon.as_deref()
            && app_id == icon
        {
            return 78;
        }
        let app_id_tail = last_segment(&app_id);
        if let Some(entry) = desktop_entry.as_deref() {
            let entry_tail = last_segment(entry);
            if !entry_tail.is_empty() && (app_id_tail == entry_tail || app_id == entry_tail) {
                return 70;
            }
        }
        if let Some(name) = app_name.as_deref()
            && name.len() >= 3
            && (app_id.contains(name) || app_id_tail.contains(name))
        {
            return 60;
        }
        if let Some(entry) = desktop_entry.as_deref() {
            let entry_tail = last_segment(entry);
            if entry_tail.len() >= 3 && app_id.contains(entry_tail) {
                return 55;
            }
        }
    }

    if !title.is_empty()
        && let Some(name) = app_name.as_deref()
        && name.len() >= 3
        && title.contains(name)
    {
        return 40;
    }

    0
}

pub(crate) fn find_matching_window_id(
    windows: &[niri_ipc::Window],
    target: &NotificationTarget,
) -> Option<u64> {
    windows
        .iter()
        .filter_map(|window| {
            let score = score_window_match(window, target);
            if score == 0 {
                return None;
            }
            let ts = window
                .focus_timestamp
                .map(|t| (t.secs, t.nanos))
                .unwrap_or((0, 0));
            Some(((score, window.is_urgent, ts), window.id))
        })
        .max_by_key(|(rank, _)| *rank)
        .map(|(_, id)| id)
}

fn focus_notification_target_with_socket(socket: &mut Socket, target: &NotificationTarget) -> bool {
    let Ok(Ok(Response::Windows(windows))) = socket.send(Request::Windows) else {
        return false;
    };
    let Some(window_id) = find_matching_window_id(&windows, target) else {
        return false;
    };
    matches!(
        socket.send(Request::Action(niri_ipc::Action::FocusWindow {
            id: window_id,
        })),
        Ok(Ok(Response::Handled))
    )
}

fn logout_with_socket(mut socket: Socket) -> anyhow::Result<()> {
    match socket.send(Request::Action(niri_ipc::Action::Quit {
        skip_confirmation: true,
    }))? {
        Ok(Response::Handled) => Ok(()),
        Ok(response) => anyhow::bail!("Unexpected Niri logout response: {response:?}"),
        Err(error) => anyhow::bail!("Niri rejected logout: {error}"),
    }
}

pub(crate) fn session_socket_path() -> Option<PathBuf> {
    std::env::var_os(niri_ipc::socket::SOCKET_PATH_ENV)
        .filter(|_| CompositorBackend::from_env() == CompositorBackend::Niri)
        .map(PathBuf::from)
}

pub(crate) async fn power_off_monitors(socket_path: &Path) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(1), async {
        let mut socket = UnixStream::connect(socket_path).await?;
        let mut request =
            serde_json::to_vec(&Request::Action(niri_ipc::Action::PowerOffMonitors {}))?;
        request.push(b'\n');
        socket.write_all(&request).await?;

        let mut reply = String::new();
        BufReader::new(socket).read_line(&mut reply).await?;
        match serde_json::from_str::<niri_ipc::Reply>(&reply)? {
            Ok(Response::Handled) => Ok(()),
            Ok(response) => anyhow::bail!("Unexpected Niri monitor power response: {response:?}"),
            Err(error) => anyhow::bail!("Niri rejected monitor power off: {error}"),
        }
    })
    .await?
}

pub async fn run_events_listener(
    current_workspace: Arc<ArcSwap<WorkspaceInfo>>,
    focused_output: Arc<ArcSwap<Option<String>>>,
    tx: broadcast::Sender<WorkspaceInfo>,
    keyboard: Arc<ArcSwap<KeyboardLayouts>>,
    keyboard_changed: Arc<Notify>,
) {
    tokio::task::spawn_blocking(move || {
        loop {
            let res = catch_unwind(std::panic::AssertUnwindSafe(|| {
                let Ok(mut socket) = Socket::connect() else {
                    return;
                };

                let Ok(Ok(Response::Handled)) = socket.send(Request::EventStream) else {
                    return;
                };

                let mut workspace_outputs: HashMap<u64, String> = HashMap::new();
                let mut read_event = socket.read_events();
                while let Ok(event) = read_event() {
                    let should_update = match event {
                        niri_ipc::Event::WorkspaceActivated { id, focused } => {
                            if focused {
                                let output = workspace_outputs
                                    .get(&id)
                                    .cloned()
                                    .or_else(|| Niri::new().focused_output());
                                if output.is_some() && **focused_output.load() != output {
                                    focused_output.store(Arc::new(output));
                                }
                            }
                            focused
                        }
                        niri_ipc::Event::WorkspacesChanged { workspaces } => {
                            workspace_outputs.clear();
                            for ws in &workspaces {
                                if let Some(output) = &ws.output {
                                    workspace_outputs.insert(ws.id, output.clone());
                                }
                            }
                            let output = Niri::parse_focused_output(&workspaces);
                            if output.is_some() && **focused_output.load() != output {
                                focused_output.store(Arc::new(output));
                            }
                            true
                        }
                        niri_ipc::Event::KeyboardLayoutsChanged { keyboard_layouts } => {
                            keyboard.store(Arc::new(KeyboardLayouts::new(
                                keyboard_layouts.names,
                                usize::from(keyboard_layouts.current_idx),
                            )));
                            keyboard_changed.notify_one();
                            false
                        }
                        niri_ipc::Event::KeyboardLayoutSwitched { idx } => {
                            keyboard.store(Arc::new(keyboard.load().switched(usize::from(idx))));
                            keyboard_changed.notify_one();
                            false
                        }
                        _ => false,
                    };

                    if should_update && let Some(ws) = Niri::new().get_workspace() {
                        let prev = current_workspace.load();
                        if **prev != ws {
                            current_workspace.store(Arc::new(ws.clone()));
                            let _ = tx.send(ws);
                        }
                    }
                }
            }));

            let _ = res;
            std::thread::sleep(Duration::from_secs(2));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn monitor_power_off_ipc_sends_the_action_and_propagates_rejection() {
        let path = std::env::temp_dir().join(format!(
            "starshell-niri-monitor-power-{}.sock",
            std::process::id()
        ));
        let listener = tokio::net::UnixListener::bind(&path).expect("mock socket");
        let server = tokio::time::timeout(Duration::from_secs(2), async {
            let (stream, _) = listener.accept().await.expect("connection");
            let mut stream = BufReader::new(stream);
            let mut request = String::new();
            stream.read_line(&mut request).await.expect("request");
            assert!(matches!(
                serde_json::from_str::<Request>(&request).expect("typed request"),
                Request::Action(niri_ipc::Action::PowerOffMonitors {})
            ));
            stream
                .get_mut()
                .write_all(b"{\"Err\":\"power off denied\"}\n")
                .await
                .expect("response");
        });
        let (served, result) = tokio::join!(server, power_off_monitors(&path));
        std::fs::remove_file(path).expect("fixture cleanup");
        served.expect("mock server should receive the command");
        let error = result.expect_err("rejection should reach the idle service");
        assert_eq!(
            error.to_string(),
            "Niri rejected monitor power off: power off denied"
        );
    }

    #[tokio::test]
    async fn logout_ipc_sends_quit_and_validates_the_reply() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        for (name, reply, success) in [
            ("handled", Ok(Response::Handled), true),
            ("rejected", Err("logout denied".to_owned()), false),
            ("unexpected", Ok(Response::Workspaces(Vec::new())), false),
        ] {
            let path = std::env::temp_dir().join(format!(
                "starshell-niri-logout-{}-{name}.sock",
                std::process::id()
            ));
            let listener = tokio::net::UnixListener::bind(&path).expect("mock socket");
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.expect("connection");
                let mut stream = BufReader::new(stream);
                let mut request = String::new();
                stream.read_line(&mut request).await.expect("request");
                let request: Request = serde_json::from_str(&request).expect("typed request");
                assert!(matches!(
                    request,
                    Request::Action(niri_ipc::Action::Quit {
                        skip_confirmation: true
                    })
                ));
                let mut reply = serde_json::to_vec(&reply).expect("reply");
                reply.push(b'\n');
                stream.get_mut().write_all(&reply).await.expect("response");
            });
            let client_path = path.clone();
            let result = tokio::task::spawn_blocking(move || {
                logout_with_socket(Socket::connect_to(client_path)?)
            })
            .await
            .expect("client task");
            assert_eq!(result.is_ok(), success, "{name}: {result:?}");
            server.await.expect("mock server");
            std::fs::remove_file(path).expect("fixture cleanup");
        }
    }

    #[test]
    fn test_parse_niri_workspace() {
        let workspaces = vec![
            niri_ipc::Workspace {
                id: 1,
                idx: 1,
                name: None,
                output: None,
                is_urgent: false,
                is_active: false,
                is_focused: false,
                active_window_id: None,
            },
            niri_ipc::Workspace {
                id: 2,
                idx: 2,
                name: Some("code".to_string()),
                output: None,
                is_urgent: false,
                is_active: true,
                is_focused: true,
                active_window_id: None,
            },
        ];

        let ws = Niri::parse_workspace(&workspaces);
        assert_eq!(
            ws,
            Some(WorkspaceInfo {
                id: 2,
                num: 2,
                name: "code".to_string(),
                is_special: false,
                special_name: None,
            })
        );
    }

    fn mock_window(
        id: u64,
        app_id: Option<&str>,
        title: Option<&str>,
        pid: Option<i32>,
        is_urgent: bool,
        focus_secs: u64,
    ) -> niri_ipc::Window {
        niri_ipc::Window {
            id,
            title: title.map(str::to_string),
            app_id: app_id.map(str::to_string),
            pid,
            workspace_id: Some(id),
            is_focused: false,
            is_floating: false,
            is_urgent,
            layout: niri_ipc::WindowLayout {
                pos_in_scrolling_layout: None,
                tile_size: (0.0, 0.0),
                window_size: (0, 0),
                tile_pos_in_workspace_view: None,
                window_offset_in_tile: (0.0, 0.0),
            },
            focus_timestamp: (focus_secs > 0).then_some(niri_ipc::Timestamp {
                secs: focus_secs,
                nanos: 0,
            }),
        }
    }

    #[test]
    fn find_matching_window_prefers_pid_then_desktop_entry_then_app_name() {
        let windows = vec![
            mock_window(
                1,
                Some("kitty"),
                Some("Telegram chat log"),
                Some(100),
                false,
                5,
            ),
            mock_window(
                2,
                Some("org.telegram.desktop"),
                Some("Telegram"),
                Some(200),
                false,
                2,
            ),
            mock_window(3, Some("firefox"), Some("Docs"), Some(300), false, 10),
        ];

        let by_pid = NotificationTarget {
            sender_pid: Some(300),
            desktop_entry: Some("org.telegram.desktop".to_string()),
            app_name: "Telegram".to_string(),
            app_icon: String::new(),
        };
        assert_eq!(find_matching_window_id(&windows, &by_pid), Some(3));

        let by_entry = NotificationTarget {
            sender_pid: Some(999),
            desktop_entry: Some("org.telegram.desktop.desktop".to_string()),
            app_name: "notify".to_string(),
            app_icon: String::new(),
        };
        assert_eq!(find_matching_window_id(&windows, &by_entry), Some(2));

        let by_name = NotificationTarget {
            sender_pid: None,
            desktop_entry: None,
            app_name: "Telegram".to_string(),
            app_icon: String::new(),
        };
        assert_eq!(find_matching_window_id(&windows, &by_name), Some(2));

        let unknown = NotificationTarget {
            sender_pid: None,
            desktop_entry: None,
            app_name: "UnknownApp".to_string(),
            app_icon: String::new(),
        };
        assert_eq!(find_matching_window_id(&windows, &unknown), None);
    }

    #[test]
    fn find_matching_window_breaks_ties_by_urgency_then_recent_focus() {
        let windows = vec![
            mock_window(10, Some("firefox"), Some("Tab A"), Some(100), false, 20),
            mock_window(11, Some("firefox"), Some("Tab B"), Some(100), false, 50),
            mock_window(12, Some("firefox"), Some("Tab C"), Some(100), true, 1),
        ];
        let target = NotificationTarget {
            sender_pid: Some(100),
            desktop_entry: None,
            app_name: "Firefox".to_string(),
            app_icon: String::new(),
        };
        assert_eq!(find_matching_window_id(&windows, &target), Some(12));

        let no_urgent = vec![
            mock_window(10, Some("firefox"), Some("Tab A"), Some(100), false, 20),
            mock_window(11, Some("firefox"), Some("Tab B"), Some(100), false, 50),
        ];
        assert_eq!(find_matching_window_id(&no_urgent, &target), Some(11));
    }

    #[test]
    fn test_parse_niri_focused_output() {
        let workspaces = vec![
            niri_ipc::Workspace {
                id: 1,
                idx: 1,
                name: None,
                output: Some("DP-1".to_string()),
                is_urgent: false,
                is_active: true,
                is_focused: false,
                active_window_id: None,
            },
            niri_ipc::Workspace {
                id: 2,
                idx: 1,
                name: None,
                output: Some("HDMI-A-1".to_string()),
                is_urgent: false,
                is_active: true,
                is_focused: true,
                active_window_id: None,
            },
        ];

        assert_eq!(
            Niri::parse_focused_output(&workspaces),
            Some("HDMI-A-1".to_string())
        );
    }
}
