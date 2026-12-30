use super::{IpcCommand, decode_command, encode_command, idle, socket_path};
use crate::idle::{IdleHandle, IdleService};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use tokio::net::UnixListener as TokioUnixListener;

static IPC_WAKEUP: OnceLock<tokio::sync::Notify> = OnceLock::new();

static IPC_QUEUE: OnceLock<Arc<Mutex<VecDeque<IpcCommand>>>> = OnceLock::new();

fn get_ipc_queue() -> &'static Arc<Mutex<VecDeque<IpcCommand>>> {
    IPC_QUEUE.get_or_init(|| Arc::new(Mutex::new(VecDeque::new())))
}

pub fn push_ipc_command(cmd: IpcCommand) {
    if let Ok(mut q) = get_ipc_queue().lock() {
        q.push_back(cmd);
        IPC_WAKEUP
            .get_or_init(tokio::sync::Notify::new)
            .notify_one();
    }
}

pub async fn wait_for_ipc_command() {
    IPC_WAKEUP
        .get_or_init(tokio::sync::Notify::new)
        .notified()
        .await;
}

pub fn pop_ipc_command() -> Option<IpcCommand> {
    if let Ok(mut q) = get_ipc_queue().lock() {
        q.pop_front()
    } else {
        None
    }
}

pub fn send_ipc_command(name: &str, command: &IpcCommand) -> std::io::Result<()> {
    let mut stream = UnixStream::connect(socket_path(name))?;
    stream.set_write_timeout(Some(std::time::Duration::from_millis(100)))?;
    stream.write_all(format!("{}\n", encode_command(command)).as_bytes())?;
    stream.flush()
}

#[derive(Debug, Clone)]
pub struct IpcMessage {
    pub id: u64,
    pub command: IpcCommand,
}

enum AcquireResult {
    Primary(IpcSubscriber),
    Secondary,
    NotRunning,
    Error(String),
}

struct InstanceLock {
    _file: File,
    socket_path: PathBuf,
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

/// Subscriber for IPC messages from other instances based on gpui-shell design.
pub struct IpcSubscriber {
    listener: Option<TokioUnixListener>,
    socket_path: PathBuf,
    _instance_lock: Option<InstanceLock>,
    pub initial_command: Option<IpcCommand>,
}

fn try_lock_instance(name: &str) -> std::io::Result<Option<InstanceLock>> {
    let sock = socket_path(name);
    let lock_path = sock.with_extension("lock");
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)?;
    // SAFETY: `file` owns a valid open file descriptor.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc == 0 {
        let mut f = file;
        let _ = f.set_len(0);
        let _ = write!(f, "{}\n", std::process::id());
        return Ok(Some(InstanceLock {
            _file: f,
            socket_path: sock,
        }));
    }
    let err = std::io::Error::last_os_error();
    if err.kind() == std::io::ErrorKind::WouldBlock {
        Ok(None)
    } else {
        Err(err)
    }
}

impl std::fmt::Debug for IpcSubscriber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IpcSubscriber")
            .field("socket_path", &self.socket_path)
            .field("initial_command", &self.initial_command)
            .finish()
    }
}

impl IpcSubscriber {
    /// Initialize IPC single-instance handling.
    ///
    /// Returns `Some(IpcSubscriber)` when this process should continue as
    /// the primary instance, otherwise `None`.
    pub fn init(cmd_arg: Option<&str>) -> Option<IpcSubscriber> {
        Self::init_named("starshell", cmd_arg)
    }

    pub fn init_named(name: &str, cmd_arg: Option<&str>) -> Option<IpcSubscriber> {
        match Self::acquire(name, cmd_arg) {
            AcquireResult::Primary(subscriber) => Some(subscriber),
            AcquireResult::Secondary => None,
            AcquireResult::NotRunning => {
                eprintln!("Error: {name} is not running. Start it first with '{name}'.");
                std::process::exit(1);
            }
            AcquireResult::Error(err) => {
                crate::log_error!("IPC", "IPC service error: {err}. Retrying...");
                match Self::acquire(name, None) {
                    AcquireResult::Primary(subscriber) => Some(subscriber),
                    AcquireResult::Secondary => None,
                    AcquireResult::NotRunning => {
                        eprintln!("Error: {name} is not running. Start it first with '{name}'.");
                        std::process::exit(1);
                    }
                    AcquireResult::Error(retry_err) => {
                        crate::log_error!(
                            "IPC",
                            "Failed to acquire IPC service on retry: {retry_err}"
                        );
                        None
                    }
                }
            }
        }
    }

    fn acquire(name: &str, cmd_arg: Option<&str>) -> AcquireResult {
        let path = socket_path(name);
        let command = cmd_arg.and_then(decode_command);

        // Try to connect to existing instance (fast, synchronous path)
        if let Ok(mut stream) = UnixStream::connect(&path) {
            if let Some(ref cmd) = command {
                let _ = stream.set_write_timeout(Some(std::time::Duration::from_millis(100)));
                let payload = format!("{}\n", encode_command(cmd));
                if let Err(e) = stream.write_all(payload.as_bytes()) {
                    crate::log_error!("IPC", "Failed to send message to existing instance: {e}");
                    return AcquireResult::Error(format!(
                        "Failed to signal existing instance: {e}"
                    ));
                }
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
                crate::log_info!(
                    "IPC",
                    "Successfully signaled existing instance with command: {:?}",
                    cmd
                );
            }
            return AcquireResult::Secondary;
        }

        // If a command was specified but no daemon is running, do NOT auto-start the daemon.
        if cmd_arg.is_some() {
            return AcquireResult::NotRunning;
        }

        // No existing instance and no command, acquire an OS-level exclusive
        // lock so two daemon instances can never bind concurrently or leave an
        // orphaned duplicate process running in the background.
        let instance_lock = match try_lock_instance(name) {
            Ok(Some(lock)) => lock,
            Ok(None) => {
                crate::log_info!(
                    "IPC",
                    "Another primary {name} instance already holds the instance lock; exiting"
                );
                return AcquireResult::Secondary;
            }
            Err(e) => return AcquireResult::Error(format!("Failed to acquire instance lock: {e}")),
        };

        if path.exists()
            && let Err(e) = std::fs::remove_file(&path)
        {
            crate::log_warn!("IPC", "Failed to remove stale socket: {e}");
        }

        let listener = match UnixListener::bind(&path) {
            Ok(l) => l,
            Err(e) => return AcquireResult::Error(format!("Failed to bind socket: {e}")),
        };

        if let Err(e) = listener.set_nonblocking(true) {
            return AcquireResult::Error(format!("Failed to set socket non-blocking: {e}"));
        }

        let tokio_listener = match TokioUnixListener::from_std(listener) {
            Ok(l) => l,
            Err(e) => return AcquireResult::Error(format!("Failed to create tokio listener: {e}")),
        };

        crate::log_info!("IPC", "Prepared as primary instance, socket at {:?}", path);

        AcquireResult::Primary(IpcSubscriber {
            listener: Some(tokio_listener),
            socket_path: path,
            _instance_lock: Some(instance_lock),
            initial_command: command,
        })
    }

    pub fn start_listener(&mut self) {
        self.start_listener_with(None);
    }

    fn start_listener_with(&mut self, idle: Option<IdleHandle>) {
        if let Some(listener) = self.listener.take() {
            let path_clone = self.socket_path.clone();
            let lock_guard = self._instance_lock.take();
            crate::spawn_tokio(async move {
                let _keep_lock_alive = lock_guard;
                accept_loop(listener, path_clone, idle).await;
            });
        }
    }

    pub fn start(self) {
        self.start_with(None);
    }

    pub fn start_with_idle(self, idle: &IdleService) {
        self.start_with(Some(idle.handle.clone()));
    }

    fn start_with(mut self, idle: Option<IdleHandle>) {
        if let Some(cmd) = self.initial_command.take() {
            push_ipc_command(cmd);
        }
        self.start_listener_with(idle);
    }
}

async fn accept_loop(listener: TokioUnixListener, socket_path: PathBuf, idle: Option<IdleHandle>) {
    use std::sync::atomic::AtomicU64;
    static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(1);

    crate::log_info!("IPC", "Socket listener started at {:?}", socket_path);

    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let idle = idle.clone();
                crate::spawn_tokio(async move {
                    handle_connection(stream, &REQUEST_COUNTER, idle).await;
                });
            }
            Err(e) => {
                crate::log_error!("IPC", "Failed to accept IPC connection: {e}");
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
    }
}

async fn handle_connection(
    stream: tokio::net::UnixStream,
    counter: &std::sync::atomic::AtomicU64,
    idle: Option<IdleHandle>,
) {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let (reader, writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let mut line = String::new();

    let read_result = tokio::time::timeout(
        std::time::Duration::from_millis(50),
        reader.read_line(&mut line),
    )
    .await;

    let payload = match read_result {
        Ok(Ok(_)) => line,
        Ok(Err(e)) => {
            crate::log_warn!("IPC", "Error reading from socket: {e}");
            String::new()
        }
        Err(_) => {
            crate::log_warn!("IPC", "Timeout reading from socket");
            String::new()
        }
    };

    if payload.trim_end() == idle::SUBSCRIBE {
        if let Some(idle) = idle {
            let _ = idle::serve(reader.lines(), writer, &idle).await;
        }
    } else if let Some(command) = decode_command(&payload) {
        let request_id = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        crate::log_info!(
            "IPC",
            "Received & queued command #{request_id}: {:?}",
            command
        );
        push_ipc_command(command);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instance_lock_prevents_duplicate_primary_daemon() {
        let name = format!("starshell-lock-test-{}", std::process::id());
        let first = try_lock_instance(&name)
            .expect("lock attempt 1")
            .expect("first instance acquires lock");
        let second = try_lock_instance(&name).expect("lock attempt 2");
        assert!(second.is_none(), "second instance must not acquire lock");
        drop(first);
        let third = try_lock_instance(&name).expect("lock attempt 3");
        assert!(third.is_some(), "lock should be released after drop");
        let _ = std::fs::remove_file(socket_path(&name).with_extension("lock"));
    }
}
