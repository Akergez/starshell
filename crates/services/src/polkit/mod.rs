use anyhow::{Context, Result};
use std::collections::{HashMap, VecDeque};
use std::os::unix::fs::PermissionsExt;
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::process::Command;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{connection, interface};

const POLKIT_AGENT_HELPER_SOCKET: &str = "/run/polkit/agent-helper.socket";

fn is_setuid(path: &std::path::Path) -> bool {
    if let Ok(metadata) = std::fs::metadata(path) {
        let mode = metadata.permissions().mode();
        return (mode & 0o4000) != 0;
    }
    false
}

fn get_username_from_uid(uid: u32) -> Option<String> {
    unsafe {
        let pw = libc::getpwuid(uid as libc::uid_t);
        if !pw.is_null() && !(*pw).pw_name.is_null() {
            let c_str = std::ffi::CStr::from_ptr((*pw).pw_name);
            if let Ok(s) = c_str.to_str() {
                return Some(s.to_string());
            }
        }
    }
    None
}

fn get_current_session_id() -> Option<String> {
    if let Ok(id) = std::env::var("XDG_SESSION_ID") {
        let trimmed = id.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Ok(cookie) = std::env::var("XDG_SESSION_COOKIE") {
        let trimmed = cookie.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Ok(content) = std::fs::read_to_string("/proc/self/sessionid") {
        let trimmed = content.trim();
        if !trimmed.is_empty() && trimmed != "4294967295" {
            return Some(trimmed.to_string());
        }
    }
    None
}

#[derive(Debug, Clone)]
pub struct PolkitAuthRequest {
    pub action_id: String,
    pub message: String,
    pub icon_name: String,
    pub user_name: String,
    pub cookie: String,
    pub uid: u32,
    pub identity_kind: String,
    pub identity_details: HashMap<String, Value<'static>>,
}

pub type PolkitPendingAuth = (
    PolkitAuthRequest,
    tokio::sync::oneshot::Sender<Result<(), String>>,
);

static POLKIT_EVENTS: tokio::sync::Notify = tokio::sync::Notify::const_new();

static POLKIT_QUEUE: OnceLock<Arc<Mutex<VecDeque<PolkitPendingAuth>>>> = OnceLock::new();
static POLKIT_CANCELLED: OnceLock<Arc<Mutex<VecDeque<String>>>> = OnceLock::new();
static POLKIT_AGENT_CONN: OnceLock<Arc<Mutex<Option<zbus::Connection>>>> = OnceLock::new();

fn polkit_queue() -> &'static Arc<Mutex<VecDeque<PolkitPendingAuth>>> {
    POLKIT_QUEUE.get_or_init(|| Arc::new(Mutex::new(VecDeque::new())))
}

fn cancelled_cookies() -> &'static Arc<Mutex<VecDeque<String>>> {
    POLKIT_CANCELLED.get_or_init(|| Arc::new(Mutex::new(VecDeque::new())))
}

fn polkit_agent_conn() -> &'static Arc<Mutex<Option<zbus::Connection>>> {
    POLKIT_AGENT_CONN.get_or_init(|| Arc::new(Mutex::new(None)))
}

fn set_agent_connection(conn: Option<zbus::Connection>) {
    if let Ok(mut lock) = polkit_agent_conn().lock() {
        *lock = conn;
    }
}

pub fn push_polkit_request(
    req: PolkitAuthRequest,
    responder: tokio::sync::oneshot::Sender<Result<(), String>>,
) {
    if let Ok(mut queue) = polkit_queue().lock() {
        queue.push_back((req, responder));
        POLKIT_EVENTS.notify_one();
    }
}

pub fn pop_polkit_request() -> Option<PolkitPendingAuth> {
    if let Ok(mut queue) = polkit_queue().lock() {
        queue.pop_front()
    } else {
        None
    }
}

pub fn push_cancelled_cookie(cookie: &str) {
    if let Ok(mut queue) = cancelled_cookies().lock() {
        queue.push_back(cookie.to_string());
        POLKIT_EVENTS.notify_one();
    }
}

pub fn pop_cancelled_cookie() -> Option<String> {
    if let Ok(mut queue) = cancelled_cookies().lock() {
        queue.pop_front()
    } else {
        None
    }
}

pub fn cancel_polkit_request(cookie: &str) -> bool {
    if let Ok(mut queue) = polkit_queue().lock()
        && let Some(pos) = queue.iter().position(|(req, _)| req.cookie == cookie)
        && let Some((_, responder)) = queue.remove(pos)
    {
        let _ = responder.send(Err("Cancelled by Polkit Authority".to_string()));
        return true;
    }
    false
}

#[derive(Clone, Default)]
pub struct PolkitService;

impl PolkitService {
    pub fn new() -> Self {
        let _guard = crate::tokio_handle().enter();
        start_polkit_agent();
        Self
    }

    pub async fn wait_for_change(&self) {
        POLKIT_EVENTS.notified().await;
    }

    pub fn pop_request(&self) -> Option<PolkitPendingAuth> {
        pop_polkit_request()
    }

    pub fn pop_cancelled(&self) -> Option<String> {
        pop_cancelled_cookie()
    }

    pub async fn authenticate(&self, user_name: &str, cookie: &str, password: &str) -> bool {
        authenticate_user(user_name, cookie, password).await.is_ok()
    }
}

pub struct PolkitAgentServer;

#[interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl PolkitAgentServer {
    async fn begin_authentication(
        &self,
        action_id: String,
        message: String,
        icon_name: String,
        details: HashMap<String, String>,
        cookie: String,
        identities: Vec<(String, HashMap<String, Value<'_>>)>,
    ) -> zbus::fdo::Result<()> {
        let _ = details;

        let current_uid = unsafe { libc::getuid() as u32 };
        let mut identity_kind = "unix-user".to_string();
        let mut identity_details: HashMap<String, Value<'static>> = HashMap::new();
        identity_details.insert("uid".to_string(), Value::from(current_uid));

        let mut target_user = None;

        if let Some(first_ident) = identities.first() {
            identity_kind = first_ident.0.clone();
            identity_details.clear();
            for (k, v) in &first_ident.1 {
                if let Ok(owned) = OwnedValue::try_from(v.clone()) {
                    identity_details.insert(k.clone(), Value::from(owned));
                }
            }

            if let Some(name_val) = first_ident.1.get("name") {
                if let Value::Str(s) = name_val {
                    target_user = Some(s.as_str().to_string());
                }
            } else if let Some(uid_val) = first_ident.1.get("uid") {
                let uid = match uid_val {
                    Value::U32(u) => Some(*u),
                    Value::U64(u) => Some(*u as u32),
                    Value::I32(i) => Some(*i as u32),
                    _ => None,
                };
                if let Some(uid) = uid {
                    target_user = get_username_from_uid(uid);
                }
            }
        }

        let user_name = target_user.unwrap_or_else(|| {
            get_username_from_uid(current_uid)
                .or_else(|| std::env::var("USER").ok())
                .unwrap_or_else(|| "root".to_string())
        });

        let req = PolkitAuthRequest {
            action_id: action_id.clone(),
            message: message.clone(),
            icon_name,
            user_name,
            cookie: cookie.clone(),
            uid: current_uid,
            identity_kind,
            identity_details,
        };

        crate::log_info!(
            "POLKIT",
            "Polkit auth request received: action='{action_id}', msg='{message}', user='{}', cookie='{cookie}'",
            req.user_name
        );

        let (tx, rx) = tokio::sync::oneshot::channel();
        push_polkit_request(req, tx);

        let result = crate::spawn_tokio(async move {
            tokio::time::timeout(std::time::Duration::from_secs(120), rx).await
        })
        .await;

        match result {
            Ok(Ok(Ok(Ok(())))) => {
                crate::log_info!(
                    "POLKIT",
                    "User authentication successfully authorized by helper for cookie='{cookie}'"
                );
                Ok(())
            }
            _ => {
                cancel_polkit_request(&cookie);
                push_cancelled_cookie(&cookie);
                crate::log_warn!(
                    "POLKIT",
                    "Polkit authentication failed, cancelled by user, or timed out for cookie='{cookie}'!"
                );
                Err(zbus::fdo::Error::Failed(
                    "Authentication failed or cancelled".to_string(),
                ))
            }
        }
    }

    async fn cancel_authentication(&self, cookie: String) -> zbus::fdo::Result<()> {
        crate::log_info!(
            "POLKIT",
            "Polkit Authority requested CancelAuthentication for cookie='{cookie}'"
        );
        let was_in_queue = cancel_polkit_request(&cookie);
        if !was_in_queue {
            push_cancelled_cookie(&cookie);
        }
        Ok(())
    }
}

pub fn start_polkit_agent() {
    let _guard = crate::tokio_handle().enter();
    static STARTED: OnceLock<()> = OnceLock::new();
    if STARTED.set(()).is_err() {
        return;
    }

    crate::spawn_tokio(async move {
        loop {
            crate::log_info!(
                "POLKIT",
                "Registering Polkit AuthenticationAgent on System Bus..."
            );

            let server = PolkitAgentServer;

            if let Err(err) = register_agent(server).await {
                crate::log_warn!(
                    "POLKIT",
                    "Polkit Agent error: {err:?}. Re-registering in 4s..."
                );
            } else {
                crate::log_warn!(
                    "POLKIT",
                    "Polkit Agent loop exited unexpectedly. Re-registering in 4s..."
                );
            }

            set_agent_connection(None);

            tokio::time::sleep(std::time::Duration::from_secs(4)).await;
        }
    });
}

async fn register_agent(server: PolkitAgentServer) -> Result<()> {
    let system_conn = connection::Builder::system()?
        .serve_at("/org/freedesktop/PolicyKit1/AuthenticationAgent", server)?
        .build()
        .await?;

    set_agent_connection(Some(system_conn.clone()));

    let locale = std::env::var("LANG").unwrap_or_else(|_| "es_ES.UTF-8".to_string());
    let object_path = "/org/freedesktop/PolicyKit1/AuthenticationAgent";

    let mut session_registered = false;

    if let Some(session_id) = get_current_session_id() {
        let mut session_details: HashMap<String, Value> = HashMap::new();
        session_details.insert("session-id".to_string(), Value::from(session_id));

        let reg_result = system_conn
            .call_method(
                Some("org.freedesktop.PolicyKit1"),
                "/org/freedesktop/PolicyKit1/Authority",
                Some("org.freedesktop.PolicyKit1.Authority"),
                "RegisterAuthenticationAgent",
                &(
                    ("unix-session", session_details),
                    locale.as_str(),
                    object_path,
                ),
            )
            .await;

        match reg_result {
            Ok(_) => {
                session_registered = true;
            }
            Err(err) => {
                crate::log_warn!(
                    "POLKIT",
                    "unix-session registration failed ({err:?}), falling back to unix-process..."
                );
            }
        }
    }

    if !session_registered {
        let pid = std::process::id();
        let mut process_details: HashMap<String, Value> = HashMap::new();
        process_details.insert("pid".to_string(), Value::from(pid));
        process_details.insert("start-time".to_string(), Value::from(0u64));

        system_conn
            .call_method(
                Some("org.freedesktop.PolicyKit1"),
                "/org/freedesktop/PolicyKit1/Authority",
                Some("org.freedesktop.PolicyKit1.Authority"),
                "RegisterAuthenticationAgent",
                &(
                    ("unix-process", process_details),
                    locale.as_str(),
                    object_path,
                ),
            )
            .await
            .context("Failed to register Polkit agent with Authority via unix-process")?;
    }

    crate::log_info!(
        "POLKIT",
        "Successfully registered Polkit AuthenticationAgent on System Bus with PolicyKit1.Authority"
    );

    // Keep service active permanently until system connection is closed
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
    loop {
        interval.tick().await;
        if system_conn.is_closed() {
            break;
        }
    }

    Err(anyhow::anyhow!("System D-Bus connection closed"))
}

async fn authenticate_via_socket(
    user_name: &str,
    cookie: &str,
    password: &str,
) -> Result<(), String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let stream = tokio::net::UnixStream::connect(POLKIT_AGENT_HELPER_SOCKET)
        .await
        .map_err(|e| {
            format!("Failed to connect to Polkit socket ({POLKIT_AGENT_HELPER_SOCKET}): {e}")
        })?;

    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    // Polkit helper protocol:
    // 1. send user_name\n
    // 2. send cookie\n
    write_half
        .write_all(format!("{user_name}\n").as_bytes())
        .await
        .map_err(|e| format!("Failed to send user to Polkit socket: {e}"))?;

    write_half
        .write_all(format!("{cookie}\n").as_bytes())
        .await
        .map_err(|e| format!("Failed to send cookie to Polkit socket: {e}"))?;

    write_half
        .flush()
        .await
        .map_err(|e| format!("Failed to flush Polkit socket: {e}"))?;

    let mut last_error_msg: Option<String> = None;
    let mut line = String::new();

    loop {
        line.clear();
        let bytes_read = reader
            .read_line(&mut line)
            .await
            .map_err(|e| format!("Failed to read response from Polkit socket: {e}"))?;

        if bytes_read == 0 {
            return Err(last_error_msg.unwrap_or_else(|| {
                "Authentication service closed the connection without confirming access."
                    .to_string()
            }));
        }

        let trimmed = line.trim();
        crate::log_info!("POLKIT", "polkit-agent-helper response: '{trimmed}'");

        if trimmed.starts_with("PAM_PROMPT_ECHO_OFF") || trimmed.starts_with("PAM_PROMPT_ECHO_ON") {
            write_half
                .write_all(format!("{password}\n").as_bytes())
                .await
                .map_err(|e| format!("Failed to send password to Polkit socket: {e}"))?;
            write_half
                .flush()
                .await
                .map_err(|e| format!("Failed to flush password to Polkit socket: {e}"))?;
        } else if trimmed.starts_with("PAM_ERROR_MSG") {
            let msg = trimmed.trim_start_matches("PAM_ERROR_MSG").trim();
            if !msg.is_empty() {
                last_error_msg = Some(msg.to_string());
            }
        } else if trimmed.starts_with("PAM_TEXT_INFO") {
            let info = trimmed.trim_start_matches("PAM_TEXT_INFO").trim();
            crate::log_info!("POLKIT", "PAM info: {info}");
        } else if trimmed == "SUCCESS" {
            crate::log_info!(
                "POLKIT",
                "Polkit authentication SUCCESS via agent-helper.socket"
            );
            return Ok(());
        } else if trimmed == "FAILURE" {
            crate::log_warn!(
                "POLKIT",
                "Polkit authentication FAILURE via agent-helper.socket"
            );
            return Err(last_error_msg
                .unwrap_or_else(|| "Incorrect password. Please try again.".to_string()));
        } else {
            crate::log_info!("POLKIT", "Unhandled polkit helper line: '{trimmed}'");
        }
    }
}

async fn authenticate_via_helper(
    helper: &str,
    user_name: &str,
    cookie: &str,
    password: &str,
) -> Result<(), String> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let mut child = Command::new(helper)
        .arg(user_name)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to start {helper}: {e}"))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Failed to open Polkit helper stdin.".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Failed to open Polkit helper stdout.".to_string())?;
    let mut stderr = child.stderr.take();

    let conversation = async {
        // Polkit helper protocol for setuid polkit-agent-helper-1:
        // 1. send cookie\n
        // 2. read PAM lines; reply with password\n only on PAM_PROMPT_ECHO_*
        stdin
            .write_all(format!("{cookie}\n").as_bytes())
            .await
            .map_err(|e| format!("Failed to send cookie to Polkit helper: {e}"))?;
        stdin
            .flush()
            .await
            .map_err(|e| format!("Failed to flush cookie to Polkit helper: {e}"))?;

        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        let mut last_error_msg: Option<String> = None;

        loop {
            line.clear();
            let bytes_read = reader
                .read_line(&mut line)
                .await
                .map_err(|e| format!("Failed to read Polkit helper output: {e}"))?;

            if bytes_read == 0 {
                break;
            }

            let trimmed = line.trim();
            crate::log_info!("POLKIT", "polkit-agent-helper-1 response: '{trimmed}'");

            if trimmed.starts_with("PAM_PROMPT_ECHO_OFF")
                || trimmed.starts_with("PAM_PROMPT_ECHO_ON")
            {
                stdin
                    .write_all(format!("{password}\n").as_bytes())
                    .await
                    .map_err(|e| format!("Failed to send password to Polkit helper: {e}"))?;
                stdin
                    .flush()
                    .await
                    .map_err(|e| format!("Failed to flush password to Polkit helper: {e}"))?;
            } else if trimmed.starts_with("PAM_ERROR_MSG") {
                let msg = trimmed.trim_start_matches("PAM_ERROR_MSG").trim();
                if !msg.is_empty() {
                    last_error_msg = Some(msg.to_string());
                }
            } else if trimmed.starts_with("PAM_TEXT_INFO") {
                let info = trimmed.trim_start_matches("PAM_TEXT_INFO").trim();
                crate::log_info!("POLKIT", "PAM info: {info}");
            } else if trimmed == "SUCCESS" {
                crate::log_info!("POLKIT", "Polkit authentication SUCCESS via {helper}");
                let _ = child.wait().await;
                return Ok(());
            } else if trimmed == "FAILURE" {
                crate::log_warn!("POLKIT", "Polkit authentication FAILURE via {helper}");
                let _ = child.wait().await;
                return Err(last_error_msg
                    .unwrap_or_else(|| "Incorrect password. Please try again.".to_string()));
            } else {
                crate::log_info!("POLKIT", "Unhandled polkit helper line: '{trimmed}'");
            }
        }

        drop(stdin);
        let status = child
            .wait()
            .await
            .map_err(|e| format!("Failed waiting for Polkit helper: {e}"))?;
        let mut stderr_buf = Vec::new();
        if let Some(ref mut err_pipe) = stderr {
            let _ = err_pipe.read_to_end(&mut stderr_buf).await;
        }
        let stderr_text = String::from_utf8_lossy(&stderr_buf);
        crate::log_info!(
            "POLKIT",
            "polkit-agent-helper-1 EOF: success={}, code={:?}, stderr='{}'",
            status.success(),
            status.code(),
            stderr_text.trim()
        );
        if status.success() {
            Ok(())
        } else {
            Err(last_error_msg.unwrap_or_else(|| extract_stderr_message(&stderr_text)))
        }
    };

    match tokio::time::timeout(std::time::Duration::from_secs(60), conversation).await {
        Ok(res) => res,
        Err(_) => {
            let _ = child.start_kill();
            Err("Authentication timed out.".to_string())
        }
    }
}

#[allow(dead_code)]
async fn run_helper_process(
    path: &str,
    args: &[&str],
    stdin_data: &str,
    timeout_secs: u64,
) -> Result<std::process::Output, String> {
    let mut cmd = Command::new(path);
    for arg in args {
        cmd.arg(arg);
    }
    cmd.kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to start {path}: {e}"))?;

    let stdin_bytes = stdin_data.as_bytes().to_vec();
    let stdin_pipe = child.stdin.take();
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let stdin_fut = async move {
        if let Some(mut in_p) = stdin_pipe {
            use tokio::io::AsyncWriteExt;
            let _ = in_p.write_all(&stdin_bytes).await;
            let _ = in_p.flush().await;
        }
    };

    let stdout_fut = async move {
        let mut buf = Vec::new();
        if let Some(mut out) = stdout_pipe {
            use tokio::io::AsyncReadExt;
            let _ = out.read_to_end(&mut buf).await;
        }
        buf
    };

    let stderr_fut = async move {
        let mut buf = Vec::new();
        if let Some(mut err) = stderr_pipe {
            use tokio::io::AsyncReadExt;
            let _ = err.read_to_end(&mut buf).await;
        }
        buf
    };

    let status_fut = async { child.wait().await };

    let wait_all = async move {
        let (_, stdout_buf, stderr_buf, status_res) =
            tokio::join!(stdin_fut, stdout_fut, stderr_fut, status_fut);
        match status_res {
            Ok(status) => Ok(std::process::Output {
                status,
                stdout: stdout_buf,
                stderr: stderr_buf,
            }),
            Err(e) => Err(format!("Execution error: {e}")),
        }
    };

    match tokio::time::timeout(std::time::Duration::from_secs(timeout_secs), wait_all).await {
        Ok(res) => res,
        Err(_) => {
            let _ = child.start_kill();
            Err("The authentication helper timed out.".to_string())
        }
    }
}

pub async fn authenticate_user(
    user_name: &str,
    cookie: &str,
    password: &str,
) -> Result<(), String> {
    let user_name = user_name.trim();
    let cookie = cookie.trim();
    let password = password.trim_end_matches(&['\r', '\n'][..]);

    if password.is_empty() {
        return Err("Password cannot be empty.".to_string());
    }

    // 1. Try modern Polkit socket activation first (/run/polkit/agent-helper.socket)
    let socket_path = std::path::Path::new(POLKIT_AGENT_HELPER_SOCKET);
    if socket_path.exists() {
        crate::log_info!(
            "POLKIT",
            "Authenticating user '{user_name}' via {POLKIT_AGENT_HELPER_SOCKET}..."
        );
        match tokio::time::timeout(
            std::time::Duration::from_secs(60),
            authenticate_via_socket(user_name, cookie, password),
        )
        .await
        {
            Ok(res) => return res,
            Err(_) => {
                return Err(
                    "Authentication service timed out.".to_string()
                );
            }
        }
    }

    // 2. Fallback to setuid helper binary (legacy systems)
    let helper_paths = [
        "/usr/lib/polkit-1/polkit-agent-helper-1",
        "/usr/libexec/polkit-agent-helper-1",
        "/usr/lib/policykit-1/polkit-agent-helper-1",
        "/usr/libexec/polkit-1/polkit-agent-helper-1",
    ];

    let helper = helper_paths
        .iter()
        .find(|path| std::path::Path::new(path).exists())
        .copied();

    if let Some(helper) = helper {
        let helper_path = std::path::Path::new(helper);
        if is_setuid(helper_path) {
            crate::log_info!(
                "POLKIT",
                "Invoking legacy setuid helper {} for user '{}'...",
                helper,
                user_name
            );

            return authenticate_via_helper(helper, user_name, cookie, password).await;
        }
    }

    crate::log_error!(
        "POLKIT",
        "Neither {POLKIT_AGENT_HELPER_SOCKET} nor a setuid polkit-agent-helper-1 is available."
    );
    Err("Cannot authenticate: neither Polkit socket nor setuid polkit-agent-helper-1 is available.".to_string())
}

fn extract_stderr_message(stderr: &str) -> String {
    let clean: Vec<&str> = stderr
        .lines()
        .map(|l| l.trim())
        .filter(|l| {
            !l.is_empty()
                && !l.starts_with("[sudo]")
                && !l.contains("needs to be setuid")
                && !l.starts_with("polkit-agent-helper-1: pam_authenticate failed")
        })
        .collect();

    if clean.is_empty() {
        "Incorrect password. Please try again.".to_string()
    } else {
        clean.join(" ")
    }
}


#[derive(Debug, Clone)]
pub enum PolkitHelperEvent {
    Info(String),
    Prompt { echo: bool, text: String },
    Finished(Result<(), String>),
}

pub fn start_interactive_auth(
    user_name: String,
    cookie: String,
) -> (
    tokio::sync::mpsc::UnboundedSender<String>,
    tokio::sync::mpsc::UnboundedReceiver<PolkitHelperEvent>,
    tokio::task::JoinHandle<()>,
) {
    let (pwd_tx, pwd_rx) = tokio::sync::mpsc::unbounded_channel();
    let (evt_tx, evt_rx) = tokio::sync::mpsc::unbounded_channel();
    let handle = crate::spawn_tokio(async move {
        let res = run_interactive_auth(&user_name, &cookie, pwd_rx, &evt_tx).await;
        let _ = evt_tx.send(PolkitHelperEvent::Finished(res));
    });
    (pwd_tx, evt_rx, handle)
}

async fn run_interactive_auth(
    user_name: &str,
    cookie: &str,
    mut pwd_rx: tokio::sync::mpsc::UnboundedReceiver<String>,
    evt_tx: &tokio::sync::mpsc::UnboundedSender<PolkitHelperEvent>,
) -> Result<(), String> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let user_name = user_name.trim();
    let cookie = cookie.trim();

    let helper_paths = [
        "/usr/lib/polkit-1/polkit-agent-helper-1",
        "/usr/libexec/polkit-agent-helper-1",
        "/usr/lib/policykit-1/polkit-agent-helper-1",
        "/usr/libexec/polkit-agent-helper-1",
    ];

    let helper = helper_paths
        .iter()
        .find(|path| std::path::Path::new(path).exists())
        .copied();

    if let Some(helper) = helper {
        let helper_path = std::path::Path::new(helper);
        if is_setuid(helper_path) {
            crate::log_info!(
                "POLKIT",
                "Starting interactive helper {helper} for user '{user_name}'..."
            );
            let mut child = Command::new(helper)
                .arg(user_name)
                .kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| format!("Failed to start {helper}: {e}"))?;

            let mut stdin = child
                .stdin
                .take()
                .ok_or_else(|| "Failed to open Polkit helper stdin.".to_string())?;
            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| "Failed to open Polkit helper stdout.".to_string())?;
            let mut stderr = child.stderr.take();

            stdin
                .write_all(format!("{cookie}\n").as_bytes())
                .await
                .map_err(|e| format!("Failed to send cookie to Polkit helper: {e}"))?;
            stdin
                .flush()
                .await
                .map_err(|e| format!("Failed to flush cookie to Polkit helper: {e}"))?;

            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let mut last_error_msg: Option<String> = None;

            loop {
                line.clear();
                let bytes_read = reader
                    .read_line(&mut line)
                    .await
                    .map_err(|e| format!("Failed to read Polkit helper output: {e}"))?;

                if bytes_read == 0 {
                    break;
                }

                let trimmed = line.trim();
                crate::log_info!("POLKIT", "polkit-agent-helper-1 response: '{trimmed}'");

                if trimmed.starts_with("PAM_PROMPT_ECHO_OFF")
                    || trimmed.starts_with("PAM_PROMPT_ECHO_ON")
                {
                    let echo = trimmed.starts_with("PAM_PROMPT_ECHO_ON");
                    let prefix = if echo {
                        "PAM_PROMPT_ECHO_ON"
                    } else {
                        "PAM_PROMPT_ECHO_OFF"
                    };
                    let prompt = trimmed.trim_start_matches(prefix).trim().to_string();
                    let _ = evt_tx.send(PolkitHelperEvent::Prompt {
                        echo,
                        text: prompt,
                    });
                    let Some(password) = pwd_rx.recv().await else {
                        return Err("Authentication cancelled.".to_string());
                    };
                    let clean_pwd = password.trim_end_matches(&['\r', '\n'][..]);
                    stdin
                        .write_all(format!("{clean_pwd}\n").as_bytes())
                        .await
                        .map_err(|e| format!("Failed to send password to Polkit helper: {e}"))?;
                    stdin
                        .flush()
                        .await
                        .map_err(|e| format!("Failed to flush password to Polkit helper: {e}"))?;
                } else if trimmed.starts_with("PAM_ERROR_MSG") {
                    let msg = trimmed.trim_start_matches("PAM_ERROR_MSG").trim();
                    if !msg.is_empty() {
                        last_error_msg = Some(msg.to_string());
                        let _ = evt_tx.send(PolkitHelperEvent::Info(msg.to_string()));
                    }
                } else if trimmed.starts_with("PAM_TEXT_INFO") {
                    let info = trimmed.trim_start_matches("PAM_TEXT_INFO").trim();
                    crate::log_info!("POLKIT", "PAM info: {info}");
                    if !info.is_empty() {
                        let _ = evt_tx.send(PolkitHelperEvent::Info(info.to_string()));
                    }
                } else if trimmed == "SUCCESS" {
                    crate::log_info!("POLKIT", "Polkit authentication SUCCESS via {helper}");
                    let _ = child.wait().await;
                    return Ok(());
                } else if trimmed == "FAILURE" {
                    crate::log_warn!("POLKIT", "Polkit authentication FAILURE via {helper}");
                    let _ = child.wait().await;
                    return Err(last_error_msg
                        .unwrap_or_else(|| "Incorrect password. Please try again.".to_string()));
                } else {
                    crate::log_info!("POLKIT", "Unhandled polkit helper line: '{trimmed}'");
                }
            }

            drop(stdin);
            let status = child
                .wait()
                .await
                .map_err(|e| format!("Failed waiting for Polkit helper: {e}"))?;
            let mut stderr_buf = Vec::new();
            if let Some(ref mut err_pipe) = stderr {
                let _ = err_pipe.read_to_end(&mut stderr_buf).await;
            }
            let stderr_text = String::from_utf8_lossy(&stderr_buf);
            if status.success() {
                return Ok(());
            }
            return Err(last_error_msg.unwrap_or_else(|| extract_stderr_message(&stderr_text)));
        }
    }

    // Fallback to socket activation if available (requires password on prompt).
    if std::path::Path::new(POLKIT_AGENT_HELPER_SOCKET).exists() {
        let _ = evt_tx.send(PolkitHelperEvent::Prompt {
            echo: false,
            text: "Password:".to_string(),
        });
        let Some(password) = pwd_rx.recv().await else {
            return Err("Authentication cancelled.".to_string());
        };
        return tokio::time::timeout(
            std::time::Duration::from_secs(60),
            authenticate_via_socket(user_name, cookie, &password),
        )
        .await
        .map_err(|_| "Authentication service timed out.".to_string())?;
    }

    Err("Cannot authenticate: neither Polkit socket nor setuid polkit-agent-helper-1 is available.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_get_username_from_uid() {
        let current_uid = unsafe { libc::getuid() as u32 };
        let username = get_username_from_uid(current_uid);
        assert!(username.is_some(), "Expected username for current UID");
    }

    #[test]
    fn test_get_current_session_id() {
        let session_id = get_current_session_id();
        assert!(
            session_id.is_some(),
            "Expected session ID from env or procfs"
        );
    }

    #[tokio::test]
    async fn helper_preserves_password_bytes_and_reports_failed_authentication() {
        let output = run_helper_process(
            "/bin/sh",
            &["-c", "IFS= read -r cookie; IFS= read -r password; [ \"$cookie\" = test-cookie ] && [ \"$password\" = ' pass ñ ' ] && printf 'SUCCESS\\n'"],
            "test-cookie\n pass ñ \n",
            2,
        ).await.expect("helper response");
        assert!(output.status.success());
        assert_eq!(output.stdout, b"SUCCESS\n");
        let failed = run_helper_process(
            "/bin/sh",
            &[
                "-c",
                "printf 'FAILURE\\n'; printf 'Credentials rejected\\n' >&2; exit 1",
            ],
            "test-cookie\ninvalid-password\n",
            2,
        )
        .await
        .expect("failed helper response");
        assert!(!failed.status.success());
        assert_eq!(
            extract_stderr_message(&String::from_utf8_lossy(&failed.stderr)),
            "Credentials rejected"
        );
    }

    #[tokio::test]
    async fn cancelling_authentication_stops_the_running_helper() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("test timestamp")
            .as_nanos();
        let pid_path = std::path::PathBuf::from(format!(
            "/tmp/starshell-polkit-helper-{}-{nonce}.pid",
            std::process::id()
        ));
        let script = format!(
            "printf '%s' \"$$\" > '{}'; exec /bin/sleep 30",
            pid_path.display()
        );
        let task = tokio::spawn(async move {
            run_helper_process("/bin/sh", &["-c", &script], "test-cookie\n", 30).await
        });
        let pid = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if let Ok(text) = tokio::fs::read_to_string(&pid_path).await
                    && let Ok(pid) = text.parse::<libc::pid_t>()
                {
                    break pid;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("helper started");
        task.abort();
        assert!(
            task.await
                .expect_err("cancelled helper task")
                .is_cancelled()
        );
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let status = unsafe { libc::kill(pid, 0) };
                if status == -1
                    && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("helper exited after cancellation");
        tokio::fs::remove_file(pid_path)
            .await
            .expect("remove fixture");
    }

    #[tokio::test]
    async fn test_queue_and_cancellation() {
        let service = PolkitService;
        let cookie = "test-cookie-1234";
        push_cancelled_cookie(cookie);
        assert_eq!(pop_cancelled_cookie(), Some(cookie.to_string()));
        assert_eq!(pop_cancelled_cookie(), None);
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            service.wait_for_change(),
        )
        .await
        .expect("retained cancellation event");
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(10),
                service.wait_for_change()
            )
            .await
            .is_err()
        );
        let request = |cookie: &str| PolkitAuthRequest {
            action_id: "test.action".into(),
            message: "Authenticate".into(),
            icon_name: String::new(),
            user_name: "test-user".into(),
            cookie: cookie.into(),
            uid: 1000,
            identity_kind: "unix-user".into(),
            identity_details: HashMap::new(),
        };
        let (first_sender, first_receiver) = tokio::sync::oneshot::channel();
        let (second_sender, second_receiver) = tokio::sync::oneshot::channel();
        push_polkit_request(request("first"), first_sender);
        push_polkit_request(request("second"), second_sender);
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            service.wait_for_change(),
        )
        .await
        .expect("retained request event");
        assert!(cancel_polkit_request("second"));
        assert!(second_receiver.await.expect("cancelled responder").is_err());
        let (first, responder) = service
            .pop_request()
            .expect("first request survives cancellation of second");
        assert_eq!(first.cookie, "first");
        responder.send(Ok(())).expect("reply to first request");
        assert!(first_receiver.await.expect("successful responder").is_ok());
        assert!(service.pop_request().is_none());
    }
}
