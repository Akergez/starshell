use std::collections::HashMap;
use std::time::Duration;
use zbus::interface;
use zbus::zvariant::Value;

use super::store::NotificationStore;

pub struct NotificationServer {
    pub(crate) store: NotificationStore,
}

fn extract_desktop_entry(hints: &HashMap<String, Value<'_>>) -> Option<String> {
    let value = hints.get("desktop-entry")?;
    let text = match value {
        Value::Str(s) => s.as_str(),
        _ => return None,
    };
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn extract_sender_pid(hints: &HashMap<String, Value<'_>>) -> Option<u32> {
    let value = hints.get("sender-pid")?;
    match value {
        Value::U32(pid) if *pid > 0 => Some(*pid),
        Value::I32(pid) if *pid > 0 => Some(*pid as u32),
        Value::U64(pid) if *pid > 0 && *pid <= u32::MAX as u64 => Some(*pid as u32),
        Value::I64(pid) if *pid > 0 && *pid <= u32::MAX as i64 => Some(*pid as u32),
        _ => None,
    }
}

async fn resolve_sender_pid(
    connection: Option<&zbus::Connection>,
    sender: Option<&zbus::names::OwnedUniqueName>,
) -> Option<u32> {
    let (connection, sender) = (connection?.clone(), sender?.as_str().to_owned());
    let reply = crate::spawn_tokio(async move {
        tokio::time::timeout(
            Duration::from_millis(100),
            connection.call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "GetConnectionUnixProcessID",
                &(sender,),
            ),
        )
        .await
    })
    .await
    .ok()?
    .ok()?
    .ok()?;
    reply.body().deserialize::<u32>().ok().filter(|pid| *pid > 0)
}

#[interface(name = "org.freedesktop.Notifications")]
impl NotificationServer {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn notify(
        &self,
        app_name: String,
        _replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, Value<'_>>,
        expire_timeout: i32,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) -> u32 {
        let sender = header.sender().map(|sender| sender.to_owned().into());
        let desktop_entry = extract_desktop_entry(&hints);
        let sender_pid = match extract_sender_pid(&hints) {
            Some(pid) => Some(pid),
            None => resolve_sender_pid(self.store.connection.get(), sender.as_ref()).await,
        };
        self.store.add_notification_with_metadata(
            (app_name, app_icon, summary, body),
            expire_timeout,
            actions,
            sender,
            desktop_entry,
            sender_pid,
        )
    }

    pub(crate) async fn close_notification(&self, id: u32) {
        self.store.remove_notification(id);
    }

    #[zbus(signal)]
    pub(crate) async fn notification_replied(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        id: u32,
        text: String,
    ) -> zbus::Result<()>;

    pub(crate) async fn get_capabilities(&self) -> Vec<String> {
        vec![
            "body".to_string(),
            "body-markup".to_string(),
            "actions".to_string(),
            "inline-reply".to_string(),
            "icon-static".to_string(),
        ]
    }

    pub(crate) async fn get_server_information(&self) -> (String, String, String, String) {
        (
            "Starshell Notifications".to_string(),
            "Starshell".to_string(),
            "0.1.0".to_string(),
            "1.2".to_string(),
        )
    }
}

pub async fn start_notification_server() -> anyhow::Result<()> {
    let store = NotificationStore::global().clone();
    let server = NotificationServer {
        store: store.clone(),
    };

    let connection = zbus::connection::Builder::session()?
        .name("org.freedesktop.Notifications")?
        .serve_at("/org/freedesktop/Notifications", server)?
        .build()
        .await?;
    store
        .connection
        .set(connection)
        .map_err(|_| anyhow::anyhow!("Notification server connection is already initialized"))?;

    let mut interval = tokio::time::interval(Duration::from_secs(3600));
    loop {
        interval.tick().await;
    }
}
