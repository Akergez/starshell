use std::future::poll_fn;
use std::io::ErrorKind;
use std::os::fd::AsFd;
use std::path::Path;
use std::pin::pin;
use std::task::Poll;
use std::time::Duration;

use futures::{FutureExt, future::Fuse};
use tokio::io::unix::AsyncFd;
use tokio::time::Instant;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    protocol::{wl_registry, wl_seat},
};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{Event as IdleEvent, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};

use crate::{compositor::niri, config::ConfigService};

use super::{CompositorIdle, IdleControl, ManualRequest, action_timeouts, next_manual_request};

const PROBE_IDLE_MILLIS: u32 = 250;
const PROBE_SETTLE: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub(super) enum IdleError {
    Unsupported,
    Failed(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for IdleError {
    fn from(error: E) -> Self {
        Self::Failed(error.into())
    }
}

#[derive(Default)]
struct IdleState {
    seat: Option<wl_seat::WlSeat>,
    notifier: Option<ExtIdleNotifierV1>,
    lock: IdleTimer,
    monitor_off: IdleTimer,
    probes: IdleProbes,
}

#[derive(Clone, Copy)]
enum IdleAction {
    Lock,
    MonitorOff,
    OrdinaryProbe,
    InputProbe,
}

#[derive(Default)]
struct IdleProbes {
    ordinary: Option<ExtIdleNotificationV1>,
    input: Option<ExtIdleNotificationV1>,
    ordinary_idle: bool,
    input_idle: bool,
    settled_clear: Option<bool>,
    settle_at: Option<Instant>,
}

impl IdleProbes {
    fn update(
        &mut self,
        observed: bool,
        notifier: &ExtIdleNotifierV1,
        seat: &wl_seat::WlSeat,
        queue: &QueueHandle<IdleState>,
    ) {
        if observed && self.ordinary.is_none() {
            self.ordinary = Some(notifier.get_idle_notification(
                PROBE_IDLE_MILLIS,
                seat,
                queue,
                IdleAction::OrdinaryProbe,
            ));
            self.input = Some(notifier.get_input_idle_notification(
                PROBE_IDLE_MILLIS,
                seat,
                queue,
                IdleAction::InputProbe,
            ));
        } else if !observed
            && let (Some(ordinary), Some(input)) = (self.ordinary.take(), self.input.take())
        {
            ordinary.destroy();
            input.destroy();
            *self = Self::default();
        }
    }

    fn record(&mut self, input: bool, idle: bool) {
        if input {
            self.input_idle = idle;
        } else {
            self.ordinary_idle = idle;
        }
        self.settle_at = Some(Instant::now() + PROBE_SETTLE);
    }

    fn status(&mut self, supported: bool, now: Instant) -> CompositorIdle {
        if !supported {
            return CompositorIdle::Unavailable;
        }
        if self.input_idle && self.settle_at.is_none_or(|deadline| now >= deadline) {
            self.settled_clear = Some(self.ordinary_idle);
        }
        match self.settled_clear {
            Some(true) => CompositorIdle::Clear,
            Some(false) => CompositorIdle::Inhibited,
            None => CompositorIdle::Pending,
        }
    }
}

#[derive(Default)]
struct IdleTimer {
    timeout: u64,
    notification: Option<ExtIdleNotificationV1>,
    event: Option<IdleEvent>,
}

impl IdleTimer {
    fn update(
        &mut self,
        timeout: u64,
        notifier: &ExtIdleNotifierV1,
        seat: &wl_seat::WlSeat,
        queue: &QueueHandle<IdleState>,
        action: IdleAction,
    ) -> bool {
        if self.timeout == timeout {
            return false;
        }
        if let Some(previous) = self.notification.take() {
            previous.destroy();
        }
        self.event = None;
        self.timeout = timeout;
        if timeout > 0 {
            let milliseconds = u32::try_from(timeout.saturating_mul(1000)).unwrap_or(u32::MAX);
            self.notification =
                Some(notifier.get_idle_notification(milliseconds, seat, queue, action));
        }
        true
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for IdleState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            return;
        };
        match interface.as_str() {
            "wl_seat" if state.seat.is_none() => {
                state.seat = Some(registry.bind(name, 1, queue, ()));
            }
            "ext_idle_notifier_v1" => {
                state.notifier = Some(registry.bind(name, version.min(2), queue, ()));
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for IdleState {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtIdleNotifierV1, ()> for IdleState {
    fn event(
        _: &mut Self,
        _: &ExtIdleNotifierV1,
        _: <ExtIdleNotifierV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtIdleNotificationV1, IdleAction> for IdleState {
    fn event(
        state: &mut Self,
        notification: &ExtIdleNotificationV1,
        event: IdleEvent,
        action: &IdleAction,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let timer = match action {
            IdleAction::Lock => &mut state.lock,
            IdleAction::MonitorOff => &mut state.monitor_off,
            IdleAction::InputProbe | IdleAction::OrdinaryProbe => {
                let input = matches!(action, IdleAction::InputProbe);
                let probe = if input {
                    &state.probes.input
                } else {
                    &state.probes.ordinary
                };
                if probe.as_ref() == Some(notification) {
                    match event {
                        IdleEvent::Idled => state.probes.record(input, true),
                        IdleEvent::Resumed => state.probes.record(input, false),
                        _ => {}
                    }
                }
                return;
            }
        };
        if timer.notification.as_ref() == Some(notification) {
            timer.event = Some(event);
        }
    }
}

async fn flush(
    connection: &Connection,
    socket: &AsyncFd<std::os::fd::BorrowedFd<'_>>,
) -> Result<(), IdleError> {
    loop {
        match connection.flush() {
            Ok(()) => return Ok(()),
            Err(wayland_client::backend::WaylandError::Io(error))
                if error.kind() == ErrorKind::WouldBlock =>
            {
                socket.writable().await?.clear_ready();
            }
            Err(error) => return Err(error.into()),
        }
    }
}

async fn read(
    events: &mut EventQueue<IdleState>,
    socket: &AsyncFd<std::os::fd::BorrowedFd<'_>>,
) -> Result<(), IdleError> {
    poll_fn(|cx| {
        let Some(guard) = events.prepare_read() else {
            return Poll::Ready(Ok(()));
        };
        match socket.poll_read_ready(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(error)) => Poll::Ready(Err(error.into())),
            Poll::Ready(Ok(mut readiness)) => match guard.read() {
                Ok(0) => {
                    readiness.clear_ready();
                    Poll::Ready(Ok(()))
                }
                Ok(_) => Poll::Ready(Ok(())),
                Err(wayland_client::backend::WaylandError::Io(error))
                    if error.kind() == ErrorKind::WouldBlock =>
                {
                    readiness.clear_ready();
                    Poll::Ready(Ok(()))
                }
                Err(error) => Poll::Ready(Err(error.into())),
            },
        }
    })
    .await
}

pub(super) async fn watch(
    config: ConfigService,
    on_lock: impl Fn(),
    niri_socket: Option<&Path>,
    control: &mut IdleControl,
) -> Result<(), IdleError> {
    let connection = Connection::connect_to_env()?;
    let mut events = connection.new_event_queue();
    let queue = events.handle();
    let _registry = connection.display().get_registry(&queue, ());
    let mut state = IdleState::default();
    events.roundtrip(&mut state)?;
    let (Some(notifier), Some(seat)) = (state.notifier.clone(), state.seat.clone()) else {
        return Err(IdleError::Unsupported);
    };
    let socket = AsyncFd::new(connection.as_fd())?;
    let mut changes = config.subscribe();
    let supported = notifier.version() >= 2;
    control.set_compositor_status(state.probes.status(supported, Instant::now()));
    let mut monitor_power_off = pin!(Fuse::terminated());
    let mut pending: Option<ManualRequest> = None;
    loop {
        let observed = *control.observers.borrow_and_update() != 0;
        state
            .probes
            .update(observed && supported, &notifier, &seat, &queue);
        let config = config.get();
        let manual_inhibited = pending
            .as_ref()
            .map_or_else(|| control.manual_inhibited(), |request| request.enabled);
        let (lock_timeout, monitor_off_timeout) =
            action_timeouts(&config.lockscreen, manual_inhibited);
        state
            .lock
            .update(lock_timeout, &notifier, &seat, &queue, IdleAction::Lock);
        if niri_socket.is_some()
            && state.monitor_off.update(
                monitor_off_timeout,
                &notifier,
                &seat,
                &queue,
                IdleAction::MonitorOff,
            )
        {
            monitor_power_off.set(Fuse::terminated());
        }
        events.dispatch_pending(&mut state)?;
        let now = Instant::now();
        control.set_compositor_status(state.probes.status(supported, now));
        let settle_at = state.probes.settle_at.filter(|deadline| now < *deadline);
        if matches!(state.lock.event.take(), Some(IdleEvent::Idled)) {
            on_lock();
        }
        match (state.monitor_off.event.take(), niri_socket) {
            (Some(IdleEvent::Idled), Some(socket_path)) => {
                monitor_power_off.set(power_off_monitors(socket_path).fuse());
            }
            (Some(IdleEvent::Resumed), _) => monitor_power_off.set(Fuse::terminated()),
            _ => {}
        }
        flush(&connection, &socket).await?;
        if let Some(request) = pending.take() {
            control.acknowledge(request);
        }
        tokio::select! {
            biased;
            request = next_manual_request(&mut control.requests) => pending = Some(request),
            result = read(&mut events, &socket) => result?,
            change = changes.recv() => {
                if matches!(change, Err(tokio::sync::broadcast::error::RecvError::Closed)) {
                    return Err(IdleError::Failed(anyhow::anyhow!("config updates stopped")));
                }
            }
            _ = control.observers.changed() => {}
            () = async {
                match settle_at {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            } => {}
            () = &mut monitor_power_off => {}
        }
    }
}

async fn power_off_monitors(socket_path: &Path) {
    match niri::power_off_monitors(socket_path).await {
        Ok(()) => crate::log_info!("IDLE", "Powered off monitors after idle timeout"),
        Err(error) => crate::log_warn!("IDLE", "Failed to power off monitors: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compositor_probe_waits_for_an_out_of_order_pair_before_showing_clear() {
        let mut probes = IdleProbes::default();
        probes.record(true, true);
        assert_eq!(probes.status(true, Instant::now()), CompositorIdle::Pending);
        probes.record(false, true);
        assert_eq!(
            probes.status(true, Instant::now() + PROBE_SETTLE),
            CompositorIdle::Clear
        );
    }

    #[test]
    fn compositor_probe_keeps_settled_inhibition_during_input() {
        let mut probes = IdleProbes::default();
        probes.record(true, true);
        let settled = Instant::now() + PROBE_SETTLE;
        assert_eq!(probes.status(true, settled), CompositorIdle::Inhibited);
        probes.record(true, false);
        assert_eq!(probes.status(true, settled), CompositorIdle::Inhibited);
    }

    #[test]
    fn compositor_probe_keeps_settled_clear_status_during_input() {
        let mut probes = IdleProbes::default();
        probes.record(true, true);
        probes.record(false, true);
        let settled = Instant::now() + PROBE_SETTLE;
        assert_eq!(probes.status(true, settled), CompositorIdle::Clear);
        probes.record(true, false);
        probes.record(false, false);
        assert_eq!(probes.status(true, settled), CompositorIdle::Clear);
    }

    #[test]
    fn reconnect_starts_without_an_observation_and_v1_is_unavailable() {
        let mut probes = IdleProbes::default();
        assert_eq!(probes.status(true, Instant::now()), CompositorIdle::Pending);
        assert_eq!(
            probes.status(false, Instant::now()),
            CompositorIdle::Unavailable
        );
    }
}
