use std::time::Duration;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::time::timeout;

use crate::idle::{IdleHandle, IdleStatus};

pub(super) const SUBSCRIBE: &str = "idle-subscribe";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Deserialize, Serialize)]
struct SetManual {
    enabled: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IdleUpdate {
    Status(IdleStatus),
    Applied(IdleStatus),
    Failed,
}

pub struct IdleConnection {
    updates: Lines<BufReader<OwnedReadHalf>>,
    requests: OwnedWriteHalf,
}

impl IdleConnection {
    pub async fn connect() -> anyhow::Result<Self> {
        let stream = timeout(
            REQUEST_TIMEOUT,
            UnixStream::connect(super::socket_path("starshell-lock")),
        )
        .await??;
        let (reader, mut requests) = stream.into_split();
        let subscribe = format!("{SUBSCRIBE}\n");
        timeout(WRITE_TIMEOUT, requests.write_all(subscribe.as_bytes())).await??;
        Ok(Self {
            updates: BufReader::new(reader).lines(),
            requests,
        })
    }

    pub async fn next_update(&mut self) -> anyhow::Result<IdleUpdate> {
        let line = self
            .updates
            .next_line()
            .await?
            .context("Idle status connection closed")?;
        Ok(serde_json::from_str(&line)?)
    }

    pub async fn set_manual_inhibited(&mut self, enabled: bool) -> anyhow::Result<()> {
        write_message(&mut self.requests, &SetManual { enabled }).await
    }
}

async fn write_message(
    stream: &mut OwnedWriteHalf,
    message: &impl Serialize,
) -> anyhow::Result<()> {
    let mut payload = serde_json::to_vec(message)?;
    payload.push(b'\n');
    timeout(WRITE_TIMEOUT, stream.write_all(&payload)).await??;
    Ok(())
}

pub(super) async fn serve(
    mut requests: Lines<BufReader<OwnedReadHalf>>,
    mut writer: OwnedWriteHalf,
    idle: &IdleHandle,
) -> anyhow::Result<()> {
    let mut subscription = idle.observe_status();
    let updates = &mut subscription.updates;
    let initial = updates.borrow_and_update().clone();
    write_message(&mut writer, &IdleUpdate::Status(initial)).await?;
    loop {
        let response = tokio::select! {
            result = requests.next_line() => {
                let Some(line) = result? else {
                    return Ok(());
                };
                match serde_json::from_str::<SetManual>(&line) {
                    Ok(request) => {
                        match timeout(REQUEST_TIMEOUT, idle.set_manual_inhibited(request.enabled)).await {
                            Ok(Ok(())) => IdleUpdate::Applied(updates.borrow_and_update().clone()),
                            _ => IdleUpdate::Failed,
                        }
                    }
                    Err(_) => IdleUpdate::Failed,
                }
            }
            changed = updates.changed() => {
                changed?;
                IdleUpdate::Status(updates.borrow_and_update().clone())
            }
        };
        write_message(&mut writer, &response).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn idle_ipc_streams_changes_and_acknowledges_idempotent_requests() {
        let (idle, mut control) = IdleHandle::new();
        let (client, server) = UnixStream::pair().expect("socket pair");
        let (server_requests, server_updates) = server.into_split();
        let (client_updates, client_requests) = client.into_split();
        let server_idle = idle.clone();
        let server = tokio::spawn(async move {
            serve(
                BufReader::new(server_requests).lines(),
                server_updates,
                &server_idle,
            )
            .await
        });
        let mut client = IdleConnection {
            updates: BufReader::new(client_updates).lines(),
            requests: client_requests,
        };

        let initial = match client.next_update().await {
            Ok(initial) => initial,
            Err(error) => panic!("initial status: {error:#}; server: {:?}", server.await),
        };
        assert!(matches!(
            initial,
            IdleUpdate::Status(IdleStatus {
                manual_inhibited: false,
                ..
            })
        ));
        let (applied, ()) = tokio::join!(idle.set_manual_inhibited(true), control.apply_next());
        applied.expect("manual inhibit");
        assert!(matches!(
            client.next_update().await.expect("live status"),
            IdleUpdate::Status(IdleStatus {
                manual_inhibited: true,
                ..
            })
        ));
        client
            .set_manual_inhibited(true)
            .await
            .expect("repeat enable");
        assert!(
            timeout(Duration::from_millis(20), client.next_update())
                .await
                .is_err(),
            "response must wait for the tracker"
        );
        control.apply_next().await;
        assert!(matches!(
            client.next_update().await.expect("acknowledged state"),
            IdleUpdate::Applied(IdleStatus {
                manual_inhibited: true,
                ..
            })
        ));
        drop(client);
        server
            .await
            .expect("subscription task")
            .expect("closed cleanly");
    }

    #[test]
    fn idle_subscription_preserves_legacy_lock_commands() {
        assert_eq!(super::super::decode_command(SUBSCRIBE), None);
        for (line, command) in [
            ("lock", super::super::IpcCommand::Lock),
            ("reload-config", super::super::IpcCommand::ReloadConfig),
        ] {
            assert_eq!(super::super::decode_command(line), Some(command));
        }
    }
}
