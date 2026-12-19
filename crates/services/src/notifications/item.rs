use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotificationTarget {
    pub sender_pid: Option<u32>,
    pub desktop_entry: Option<String>,
    pub app_name: String,
    pub app_icon: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotificationItem {
    pub id: u32,
    pub app_name: String,
    pub app_icon: String,
    pub desktop_entry: Option<String>,
    pub sender_pid: Option<u32>,
    pub summary: String,
    pub body: String,
    pub actions: Vec<(String, String)>,
    pub received_at: Instant,
    pub timeout: Duration,
}

impl NotificationItem {
    pub fn target(&self) -> NotificationTarget {
        NotificationTarget {
            sender_pid: self.sender_pid,
            desktop_entry: self.desktop_entry.clone(),
            app_name: self.app_name.clone(),
            app_icon: self.app_icon.clone(),
        }
    }

    pub fn has_default_action(&self) -> bool {
        self.actions.iter().any(|(key, _)| key == "default")
    }
}

#[derive(Default)]
pub(crate) struct LatestNotification {
    pub(crate) item: Option<NotificationItem>,
    pub(crate) hovered_at: Option<Instant>,
}
