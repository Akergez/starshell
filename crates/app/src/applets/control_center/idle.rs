use std::time::Duration;

use gpui::{
    AnyElement, Context, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, Task, div,
};
use services::{CompositorIdle, IdleConnection, IdleStatus, IdleUpdate};
use tokio::sync::mpsc;
use tokio::time::{Instant, sleep, sleep_until, timeout};
use ui::components::{ListRow, Switch, caption};
use ui::theme::Theme;
use ui::tokens::{Spacing, size, units};

use super::ControlCenter;

const REPLY_TIMEOUT: Duration = Duration::from_secs(3);

enum PanelUpdate {
    Idle(IdleUpdate),
    Disconnected,
}

#[derive(Default)]
pub(super) struct IdlePanel {
    status: Option<IdleStatus>,
    unavailable: bool,
    pending: bool,
    failed: bool,
    requests: Option<mpsc::Sender<bool>>,
    _observe: Option<Task<()>>,
}

impl IdlePanel {
    pub(super) fn open(&mut self, cx: &mut Context<ControlCenter>) {
        let (requests, receiver) = mpsc::channel(1);
        let (updates, mut incoming) = mpsc::channel(8);
        services::spawn_tokio(watch_idle(receiver, updates));
        self.requests = Some(requests);
        self._observe = Some(cx.spawn(async move |center, cx| {
            while let Some(update) = incoming.recv().await {
                if center
                    .update(cx, |center, cx| {
                        center.idle.receive(update);
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn receive(&mut self, update: PanelUpdate) {
        match update {
            PanelUpdate::Idle(IdleUpdate::Status(status)) => {
                self.status = Some(status);
                self.unavailable = false;
            }
            PanelUpdate::Idle(IdleUpdate::Applied(status)) => {
                self.status = Some(status);
                self.pending = false;
                self.failed = false;
            }
            PanelUpdate::Idle(IdleUpdate::Failed) => {
                self.pending = false;
                self.failed = true;
            }
            PanelUpdate::Disconnected => {
                self.status = None;
                self.unavailable = true;
                self.pending = false;
                self.failed = false;
            }
        }
    }

    pub(super) fn toggle(&mut self) {
        if self.pending {
            return;
        }
        if let (Some(status), Some(requests)) = (&self.status, &self.requests) {
            self.pending = requests.try_send(!status.manual_inhibited).is_ok();
            self.failed = !self.pending;
        }
    }

    pub(super) fn render(&self, theme: &Theme, cx: &Context<ControlCenter>) -> AnyElement {
        let enabled = self.status.as_ref().is_some_and(|s| s.manual_inhibited);
        let switch = Switch::new("idle-manual-switch")
            .checked(enabled)
            .disabled(self.status.is_none() || self.pending)
            .on_click(cx.listener(|center, _, _, cx| {
                center.idle.toggle();
                cx.notify();
            }));

        let mut rows = Vec::new();
        let mut messages = Vec::new();
        if let Some(status) = &self.status {
            if status.manual_inhibited {
                rows.push(ListRow::new("idle-source-manual", "Manual inhibit"));
            }
            rows.extend(status.fallback_sources.iter().map(|name| {
                ListRow::new(
                    gpui::ElementId::Name(format!("idle-source-mpris-{name}").into()),
                    name.clone(),
                )
            }));
            match status.compositor {
                CompositorIdle::Inhibited => rows.push(ListRow::new(
                    "idle-source-compositor",
                    "Compositor inhibitor",
                )),
                CompositorIdle::Pending => messages.push("Checking compositor…"),
                CompositorIdle::Unavailable => messages.push("Compositor status unavailable"),
                CompositorIdle::Clear if rows.is_empty() => messages.push("No active inhibitors"),
                CompositorIdle::Clear => {}
            }
        } else if self.unavailable {
            messages.push("Idle service unavailable");
        } else {
            messages.push("Connecting to idle service…");
        }
        if self.pending {
            messages.push("Applying…");
        }

        div()
            .flex()
            .flex_col()
            .gap(Spacing::Small.rems())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("Keep awake")
                    .child(switch),
            )
            .child(
                div()
                    .id("idle-inhibitor-list")
                    .flex()
                    .flex_col()
                    .max_h(units(size::NAVIGATION_LIST))
                    .overflow_y_scroll()
                    .children(rows),
            )
            .children(messages.into_iter().map(|message| caption(theme, message)))
            .children(
                self.failed.then(|| {
                    caption(theme, "Could not change idle inhibit").text_color(theme.error())
                }),
            )
            .into_any_element()
    }
}

async fn watch_idle(mut requests: mpsc::Receiver<bool>, updates: mpsc::Sender<PanelUpdate>) {
    loop {
        tokio::select! {
            () = updates.closed() => return,
            _ = run_connection(&mut requests, &updates) => {}
        }
        if updates.send(PanelUpdate::Disconnected).await.is_err() {
            return;
        }
        tokio::select! {
            () = updates.closed() => return,
            () = sleep(Duration::from_secs(1)) => {}
        }
    }
}

async fn run_connection(
    requests: &mut mpsc::Receiver<bool>,
    updates: &mpsc::Sender<PanelUpdate>,
) -> anyhow::Result<()> {
    let mut connection = IdleConnection::connect().await?;
    let initial = timeout(REPLY_TIMEOUT, connection.next_update()).await??;
    while requests.try_recv().is_ok() {}
    updates.send(PanelUpdate::Idle(initial)).await?;
    let mut deadline = None;
    loop {
        tokio::select! {
            update = connection.next_update() => {
                let update = update?;
                if matches!(update, IdleUpdate::Applied(_) | IdleUpdate::Failed) {
                    deadline = None;
                }
                updates.send(PanelUpdate::Idle(update)).await?;
            }
            request = requests.recv() => {
                let Some(enabled) = request else {
                    return Ok(());
                };
                connection.set_manual_inhibited(enabled).await?;
                deadline = Some(Instant::now() + REPLY_TIMEOUT);
            }
            () = async {
                match deadline {
                    Some(deadline) => sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            } => anyhow::bail!("Idle request timed out"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnect_uses_the_new_snapshot_and_failed_changes_keep_confirmed_state() {
        let mut panel = IdlePanel {
            status: Some(IdleStatus::default()),
            pending: true,
            ..IdlePanel::default()
        };
        panel.receive(PanelUpdate::Idle(IdleUpdate::Failed));
        assert!(panel.failed);
        assert!(!panel.pending);
        assert!(!panel.status.as_ref().expect("connected").manual_inhibited);

        panel.receive(PanelUpdate::Idle(IdleUpdate::Applied(IdleStatus {
            manual_inhibited: true,
            ..IdleStatus::default()
        })));
        assert!(panel.status.as_ref().expect("connected").manual_inhibited);
        panel.receive(PanelUpdate::Disconnected);
        assert!(panel.unavailable && panel.status.is_none());
        panel.receive(PanelUpdate::Idle(IdleUpdate::Status(IdleStatus::default())));
        assert!(!panel.unavailable);
        assert!(!panel.status.as_ref().expect("reconnected").manual_inhibited);
    }
}
