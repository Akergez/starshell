mod wayland;

use crate::compositor::niri;
use crate::config::{ConfigService, LockScreenConfig};
use crate::ipc::{IpcCommand, push_ipc_command};
use crate::mpris::{MediaTrack, MprisService};
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc, oneshot, watch};

#[derive(Clone, Debug)]
pub enum IdleEvent {
    IdleTimeoutTriggered,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdleStatus {
    pub manual_inhibited: bool,
    pub fallback_sources: Vec<String>,
    pub compositor: CompositorIdle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompositorIdle {
    #[default]
    Pending,
    Clear,
    Inhibited,
    Unavailable,
}

pub(crate) struct IdleStatusSubscription {
    pub(crate) updates: watch::Receiver<IdleStatus>,
    observers: watch::Sender<usize>,
}

impl Drop for IdleStatusSubscription {
    fn drop(&mut self) {
        self.observers.send_modify(|count| *count -= 1);
    }
}

struct ManualRequest {
    enabled: bool,
    applied: oneshot::Sender<()>,
}

pub(crate) struct IdleControl {
    requests: mpsc::Receiver<ManualRequest>,
    status: watch::Sender<IdleStatus>,
    observers: watch::Receiver<usize>,
}

async fn next_manual_request(requests: &mut mpsc::Receiver<ManualRequest>) -> ManualRequest {
    while let Some(request) = requests.recv().await {
        if !request.applied.is_closed() {
            return request;
        }
    }
    std::future::pending().await
}

impl IdleControl {
    #[cfg(test)]
    pub(crate) async fn apply_next(&mut self) {
        let request = next_manual_request(&mut self.requests).await;
        self.acknowledge(request);
    }

    fn manual_inhibited(&self) -> bool {
        self.status.borrow().manual_inhibited
    }

    fn acknowledge(&self, request: ManualRequest) {
        self.status.send_if_modified(|status| {
            let changed = status.manual_inhibited != request.enabled;
            status.manual_inhibited = request.enabled;
            changed
        });
        let _ = request.applied.send(());
    }

    fn update_fallback_sources(&self, players: &[MediaTrack]) -> bool {
        let mut sources: Vec<_> = players
            .iter()
            .filter(|player| {
                player.is_playing
                    && !player.bus_name.to_lowercase().contains("spotify")
                    && !player.player_name.to_lowercase().contains("spotify")
            })
            .map(|player| {
                if player.player_name.trim().is_empty() {
                    player
                        .bus_name
                        .trim_start_matches("org.mpris.MediaPlayer2.")
                        .to_owned()
                } else {
                    player.player_name.clone()
                }
            })
            .collect();
        sources.sort_unstable();
        sources.dedup();
        let playing = !sources.is_empty();
        self.status.send_if_modified(|status| {
            if status.fallback_sources == sources {
                return false;
            }
            status.fallback_sources = sources;
            true
        });
        playing
    }

    fn set_compositor_status(&self, compositor: CompositorIdle) {
        self.status.send_if_modified(|status| {
            if status.compositor == compositor {
                return false;
            }
            status.compositor = compositor;
            true
        });
    }
}

fn action_timeouts(config: &LockScreenConfig, manual_inhibited: bool) -> (u64, u64) {
    if manual_inhibited {
        (0, 0)
    } else {
        (config.lock_timeout, config.monitor_off_timeout)
    }
}

#[derive(Clone)]
pub(crate) struct IdleHandle {
    manual_requests: mpsc::Sender<ManualRequest>,
    status: watch::Sender<IdleStatus>,
    observers: watch::Sender<usize>,
}

impl IdleHandle {
    pub(crate) fn new() -> (Self, IdleControl) {
        let (manual_requests, requests) = mpsc::channel(16);
        let (status, _) = watch::channel(IdleStatus::default());
        let (observers, observer_count) = watch::channel(0);
        (
            Self {
                manual_requests,
                status: status.clone(),
                observers,
            },
            IdleControl {
                requests,
                status,
                observers: observer_count,
            },
        )
    }

    pub(crate) fn observe_status(&self) -> IdleStatusSubscription {
        let updates = self.status.subscribe();
        self.observers.send_modify(|count| *count += 1);
        IdleStatusSubscription {
            updates,
            observers: self.observers.clone(),
        }
    }

    pub(crate) async fn set_manual_inhibited(&self, enabled: bool) -> anyhow::Result<()> {
        let (applied, acknowledgement) = oneshot::channel();
        self.manual_requests
            .send(ManualRequest { enabled, applied })
            .await
            .map_err(|_| anyhow::anyhow!("Idle tracker stopped"))?;
        acknowledgement.await?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct IdleService {
    tx: broadcast::Sender<IdleEvent>,
    config: ConfigService,
    mpris: MprisService,
    pub(crate) handle: IdleHandle,
}

impl IdleService {
    pub fn new(config: ConfigService, mpris: MprisService) -> Self {
        let _guard = crate::tokio_handle().enter();
        let (tx, _) = broadcast::channel(16);
        let (handle, control) = IdleHandle::new();
        let service = Self {
            tx,
            config,
            mpris,
            handle,
        };

        let svc_dbus = service.clone();
        crate::spawn_tokio(async move {
            svc_dbus.start_dbus_lock_listener().await;
        });

        let svc_input = service.clone();
        crate::spawn_tokio(async move {
            svc_input.track_idleness(control).await;
        });

        service
    }

    pub fn subscribe(&self) -> broadcast::Receiver<IdleEvent> {
        self.tx.subscribe()
    }

    fn lock_for_idleness(&self) {
        crate::log_info!("IDLE", "Idle timeout reached, locking the session");
        push_ipc_command(IpcCommand::Lock);
        let _ = self.tx.send(IdleEvent::IdleTimeoutTriggered);
    }

    async fn track_idleness(&self, mut control: IdleControl) {
        let socket_path = niri::session_socket_path();
        loop {
            match wayland::watch(
                self.config.clone(),
                || self.lock_for_idleness(),
                socket_path.as_deref(),
                &mut control,
            )
            .await
            {
                Ok(()) => {}
                Err(wayland::IdleError::Unsupported) => {
                    control.set_compositor_status(CompositorIdle::Unavailable);
                    crate::log_warn!(
                        "IDLE",
                        "The compositor lacks ext-idle-notify; falling back to input heuristics"
                    );
                    self.start_physical_input_tracker(&mut control).await;
                    return;
                }
                Err(wayland::IdleError::Failed(error)) => {
                    control.set_compositor_status(CompositorIdle::Unavailable);
                    crate::log_warn!("IDLE", "Idle notifications stopped: {error}");
                }
            }
            let reconnect = tokio::time::sleep(Duration::from_secs(5));
            tokio::pin!(reconnect);
            loop {
                tokio::select! {
                    () = &mut reconnect => break,
                    request = next_manual_request(&mut control.requests) => control.acknowledge(request),
                }
            }
        }
    }

    async fn start_physical_input_tracker(&self, control: &mut IdleControl) {
        let (tx_activity, mut rx_activity) = tokio::sync::mpsc::unbounded_channel::<()>();

        crate::spawn_tokio(start_hyprland_socket2_listener(tx_activity));

        let mut last_activity = Instant::now();
        let mut last_cursor_pos = String::new();

        let hyprland = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some();
        let interval = Duration::from_secs(5);
        let mut poll = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        control.update_fallback_sources(&self.mpris.get_all_players());
        loop {
            tokio::select! {
                biased;
                request = next_manual_request(&mut control.requests) => {
                    if request.enabled != control.manual_inhibited() {
                        last_activity = Instant::now();
                    }
                    control.acknowledge(request);
                    continue;
                }
                _ = poll.tick() => {}
            }

            let is_video_playing = control.update_fallback_sources(&self.mpris.get_all_players());
            let (timeout_secs, _) =
                action_timeouts(&self.config.get().lockscreen, control.manual_inhibited());
            if timeout_secs == 0 {
                while rx_activity.try_recv().is_ok() {}
                last_activity = Instant::now();
                continue;
            }
            let mut has_activity = false;

            while rx_activity.try_recv().is_ok() {
                has_activity = true;
            }

            if hyprland
                && let Ok(Ok(output)) = tokio::time::timeout(
                    Duration::from_secs(1),
                    tokio::process::Command::new("hyprctl")
                        .arg("cursorpos")
                        .kill_on_drop(true)
                        .output(),
                )
                .await
                && output.status.success()
            {
                let pos_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if !pos_str.is_empty() {
                    if last_cursor_pos.is_empty() {
                        last_cursor_pos = pos_str;
                    } else if last_cursor_pos != pos_str {
                        last_cursor_pos = pos_str;
                        has_activity = true;
                    }
                }
            }

            if has_activity || is_video_playing {
                last_activity = Instant::now();
            } else if timeout_secs > 0 && last_activity.elapsed().as_secs() >= timeout_secs {
                self.lock_for_idleness();
                last_activity = Instant::now();
            }
        }
    }

    async fn start_dbus_lock_listener(&self) {
        let Some(conn) = crate::dbus_util::get_shared_system_conn().await else {
            return;
        };

        let tx_sleep = self.tx.clone();
        let conn_sleep = conn.clone();
        crate::spawn_tokio(async move {
            lock_before_sleep(conn_sleep, tx_sleep).await;
        });

        let tx_lock = self.tx.clone();
        crate::spawn_tokio(async move {
            let Some(session) = current_session_path(&conn).await else {
                crate::log_warn!("IDLE", "No logind session found; lock requests are ignored");
                return;
            };
            let Ok(proxy) = zbus::Proxy::new(
                &conn,
                LOGIND,
                session.as_str(),
                "org.freedesktop.login1.Session",
            )
            .await
            else {
                return;
            };
            if proxy
                .get_property::<bool>("LockedHint")
                .await
                .unwrap_or(false)
            {
                crate::log_warn!("IDLE", "The session is still locked, locking it again");
                push_ipc_command(IpcCommand::Lock);
            }
            if let Ok(mut stream) = proxy.receive_signal("Lock").await {
                use futures::StreamExt;
                while stream.next().await.is_some() {
                    push_ipc_command(IpcCommand::Lock);
                    let _ = tx_lock.send(IdleEvent::IdleTimeoutTriggered);
                }
            }
        });
    }
}

const LOGIND: &str = "org.freedesktop.login1";
const LOCK_CONFIRMATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

static LOCK_GENERATION: OnceLock<watch::Sender<u64>> = OnceLock::new();

fn lock_generation() -> &'static watch::Sender<u64> {
    LOCK_GENERATION.get_or_init(|| watch::channel(0).0)
}

static RESUME_SUBSCRIBERS: OnceLock<broadcast::Sender<()>> = OnceLock::new();

/// Notifies subscribers when logind reports that the machine came back from
/// suspend. fprintd cancels an in-flight capture when the sensor disappears at
/// sleep, so the lock screen has to start a fresh fingerprint PAM process on
/// resume — the old one has already failed by then.
pub fn subscribe_resume() -> broadcast::Receiver<()> {
    let tx = RESUME_SUBSCRIBERS.get_or_init(|| {
        let (tx, _) = broadcast::channel(4);
        let signal_tx = tx.clone();
        crate::spawn_tokio(async move {
            let Some(conn) = crate::dbus_util::get_shared_system_conn().await else {
                return;
            };
            let Some(manager) = logind_manager(&conn).await else {
                return;
            };
            let Ok(mut stream) = manager.receive_signal("PrepareForSleep").await else {
                return;
            };
            use futures::StreamExt;
            while let Some(message) = stream.next().await {
                let Ok(going_to_sleep) = message.body().deserialize::<bool>() else {
                    continue;
                };
                if !going_to_sleep {
                    let _ = signal_tx.send(());
                }
            }
        });
        tx
    });
    tx.subscribe()
}

/// Called by the lock screen once its surfaces are up, so a pending suspend can proceed.
pub fn report_session_locked() {
    lock_generation().send_modify(|generation| *generation += 1);
}

async fn logind_manager(conn: &zbus::Connection) -> Option<zbus::Proxy<'static>> {
    zbus::Proxy::new(
        conn,
        LOGIND,
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await
    .ok()
}

// A delay inhibitor keeps logind from suspending until the screen is locked.
async fn inhibit_sleep(manager: &zbus::Proxy<'_>) -> Option<zbus::zvariant::OwnedFd> {
    match manager
        .call(
            "Inhibit",
            &(
                "sleep",
                "Starshell",
                "Lock the screen before sleep",
                "delay",
            ),
        )
        .await
    {
        Ok(fd) => Some(fd),
        Err(error) => {
            crate::log_warn!("IDLE", "Failed to take the sleep inhibitor: {error}");
            None
        }
    }
}

async fn lock_before_sleep(conn: zbus::Connection, tx: broadcast::Sender<IdleEvent>) {
    use futures::StreamExt;

    let Some(manager) = logind_manager(&conn).await else {
        return;
    };
    let Ok(mut stream) = manager.receive_signal("PrepareForSleep").await else {
        return;
    };
    let mut inhibitor = inhibit_sleep(&manager).await;

    while let Some(message) = stream.next().await {
        let Ok(going_to_sleep) = message.body().deserialize::<bool>() else {
            continue;
        };
        if !going_to_sleep {
            if inhibitor.is_none() {
                inhibitor = inhibit_sleep(&manager).await;
            }
            continue;
        }

        let mut locked = lock_generation().subscribe();
        locked.borrow_and_update();
        push_ipc_command(IpcCommand::Lock);
        let _ = tx.send(IdleEvent::IdleTimeoutTriggered);
        if tokio::time::timeout(LOCK_CONFIRMATION_TIMEOUT, locked.changed())
            .await
            .is_err()
        {
            crate::log_warn!("IDLE", "The screen was not locked in time before sleep");
        }
        inhibitor = None;
    }
}

async fn current_session_path(conn: &zbus::Connection) -> Option<zbus::zvariant::OwnedObjectPath> {
    let manager = logind_manager(conn).await?;
    if let Ok(id) = std::env::var("XDG_SESSION_ID")
        && let Ok(path) = manager.call("GetSession", &(id.as_str(),)).await
    {
        return Some(path);
    }
    manager
        .call("GetSessionByPID", &(std::process::id(),))
        .await
        .ok()
}

async fn start_hyprland_socket2_listener(tx_activity: tokio::sync::mpsc::UnboundedSender<()>) {
    let signature = match std::env::var("HYPRLAND_INSTANCE_SIGNATURE") {
        Ok(s) if !s.is_empty() => s,
        _ => return,
    };

    let socket_path = if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        format!("{runtime_dir}/hypr/{signature}/.socket2.sock")
    } else {
        format!("/tmp/hypr/{signature}/.socket2.sock")
    };

    if let Ok(stream) = tokio::net::UnixStream::connect(&socket_path).await {
        use tokio::io::AsyncBufReadExt;
        let mut reader = tokio::io::BufReader::new(stream).lines();
        while let Ok(Some(_line)) = reader.next_line().await {
            let _ = tx_activity.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_inhibit_disarms_and_restores_both_configured_timeouts() {
        let config = LockScreenConfig {
            lock_timeout: 65,
            monitor_off_timeout: 60,
            ..LockScreenConfig::default()
        };
        assert_eq!(action_timeouts(&config, true), (0, 0));
        assert_eq!(action_timeouts(&config, false), (65, 60));
    }

    #[tokio::test]
    async fn manual_state_changes_only_when_the_tracker_acknowledges() {
        let (sender, requests) = mpsc::channel(1);
        let (status, mut observer) = watch::channel(IdleStatus::default());
        let mut control = IdleControl {
            requests,
            status,
            observers: watch::channel(0).1,
        };
        let (applied, mut acknowledgement) = oneshot::channel();
        sender
            .send(ManualRequest {
                enabled: true,
                applied,
            })
            .await
            .expect("tracker alive");

        let request = next_manual_request(&mut control.requests).await;
        assert!(!control.manual_inhibited());
        assert!(acknowledgement.try_recv().is_err());
        control.acknowledge(request);

        acknowledgement.await.expect("manual inhibit applied");
        observer.changed().await.expect("status published");
        assert!(observer.borrow().manual_inhibited);
    }

    #[test]
    fn only_playback_that_holds_the_fallback_timer_appears_in_status() {
        let (_, requests) = mpsc::channel(1);
        let (status, observer) = watch::channel(IdleStatus::default());
        let control = IdleControl {
            requests,
            status,
            observers: watch::channel(0).1,
        };
        let mut players = [
            MediaTrack {
                player_name: "Video Player".into(),
                is_playing: true,
                ..MediaTrack::default()
            },
            MediaTrack {
                bus_name: "org.mpris.MediaPlayer2.spotify".into(),
                is_playing: true,
                ..MediaTrack::default()
            },
        ];
        assert!(observer.borrow().fallback_sources.is_empty());
        assert!(control.update_fallback_sources(&players));
        assert_eq!(observer.borrow().fallback_sources, ["Video Player"]);
        players[0].is_playing = false;
        assert!(!control.update_fallback_sources(&players));
        assert!(observer.borrow().fallback_sources.is_empty());
    }
}
