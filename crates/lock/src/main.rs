mod components;
mod state;
mod surfaces;
mod view;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use assets::Assets;
use gpui::QuitMode;
use gpui_platform::application;
use services::{ConfigService, IdleService, IpcCommand, MprisService};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

const SOCKET_NAME: &str = "starshell-lock";
const SUPERVISED_ENV: &str = "STARSHELL_LOCK_SUPERVISED";
const SESSION_FLAG: &str = "--session";
const LOCK_SIGNAL_TIMEOUT: Duration = Duration::from_secs(2);
const CRASH_RESTART_DELAY: Duration = Duration::from_millis(250);
const MAX_CRASH_RESTARTS: u32 = 3;

fn main() -> std::io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some(SESSION_FLAG) {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        {
            let _runtime_context = runtime.enter();
            run_session();
        }
        runtime.shutdown_timeout(Duration::from_millis(200));
        return Ok(());
    }

    if args.is_empty() && std::env::var_os(SUPERVISED_ENV).is_none() {
        return services::supervise_daemon(SUPERVISED_ENV, "starshell-lock");
    }

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    {
        let _runtime_context = runtime.enter();
        runtime.block_on(run_daemon(args));
    }
    runtime.shutdown_timeout(Duration::from_millis(200));
    Ok(())
}

async fn run_daemon(args: Vec<String>) {
    services::init_tokio_handle(tokio::runtime::Handle::current());
    services::init_logger_named("starshell-lock");
    services::install_panic_hook();
    services::log_info!(
        "Lock",
        "starshell-lock {} daemon starting",
        env!("CARGO_PKG_VERSION")
    );

    let command = match args.first().map(String::as_str) {
        None => None,
        Some("lock") => Some("lock"),
        Some("reload-config") => Some("reload-config"),
        Some("quit") => Some("quit"),
        Some("--version" | "-v" | "version") => {
            println!("Starshell lock {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Some("--help" | "-h" | "help") => {
            print_help();
            return;
        }
        Some(other) => {
            eprintln!("Error: Unknown command '{other}'.");
            print_help();
            std::process::exit(1);
        }
    };

    let Some(ipc_subscriber) = services::IpcSubscriber::init_named(SOCKET_NAME, command) else {
        return;
    };

    let config = ConfigService::new();
    let mpris = MprisService::new(config.clone());
    let idle = IdleService::new(config.clone(), mpris);
    ipc_subscriber.start_with_idle(&idle);

    let session_active = Arc::new(AtomicBool::new(false));

    loop {
        services::wait_for_ipc_command().await;
        let mut quit = false;
        let mut reload = false;
        let mut lock_requested = false;
        while let Some(command) = services::pop_ipc_command() {
            match command {
                IpcCommand::Lock => lock_requested = true,
                IpcCommand::ReloadConfig => reload = true,
                IpcCommand::Quit => quit = true,
                _ => {}
            }
        }
        if quit {
            break;
        }
        if reload {
            let cfg = config.clone();
            match services::spawn_blocking(move || cfg.reload()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    services::log_warn!("Lock", "Failed to reload config: {error}");
                }
                Err(error) => {
                    services::log_warn!("Lock", "Config reload task failed: {error}");
                }
            }
        }
        if lock_requested {
            spawn_lock_session(session_active.clone());
        }
    }
}

fn strip_deleted_suffix(path: PathBuf) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_suffix(" (deleted)") {
        Some(stripped) => PathBuf::from(stripped),
        None => path,
    }
}

fn resolve_lock_binary() -> std::io::Result<OsString> {
    if let Ok(exe) = std::env::current_exe() {
        if exe.exists() {
            return Ok(exe.into_os_string());
        }
        let cleaned = strip_deleted_suffix(exe);
        if cleaned.exists() {
            return Ok(cleaned.into_os_string());
        }
    }
    if let Some(arg0) = std::env::args_os().next() {
        return Ok(arg0);
    }
    std::env::current_exe().map(PathBuf::into_os_string)
}

fn spawn_lock_session(session_active: Arc<AtomicBool>) {
    if session_active.swap(true, Ordering::AcqRel) {
        services::log_info!("Lock", "Lock requested while session is already locked");
        services::report_session_locked();
        return;
    }

    tokio::spawn(async move {
        let exe = match resolve_lock_binary() {
            Ok(path) => path,
            Err(error) => {
                services::log_error!("Lock", "Failed to resolve starshell-lock binary: {error}");
                session_active.store(false, Ordering::Release);
                services::report_session_locked();
                return;
            }
        };

        for attempt in 0..=MAX_CRASH_RESTARTS {
            let mut child = match Command::new(&exe)
                .arg(SESSION_FLAG)
                .stdout(Stdio::piped())
                .spawn()
            {
                Ok(child) => child,
                Err(error) => {
                    services::log_error!("Lock", "Failed to spawn lock session: {error}");
                    services::report_session_locked();
                    break;
                }
            };

            if let Some(stdout) = child.stdout.take() {
                tokio::spawn(async move {
                    let mut reader = BufReader::new(stdout);
                    let mut line = String::new();
                    let _ = tokio::time::timeout(LOCK_SIGNAL_TIMEOUT, reader.read_line(&mut line))
                        .await;
                    services::report_session_locked();
                });
            } else {
                services::report_session_locked();
            }

            match child.wait().await {
                Ok(status) if status.success() => {
                    services::log_info!("Lock", "Lock session unlocked cleanly");
                    break;
                }
                Ok(status) => {
                    services::log_error!(
                        "Lock",
                        "Lock session exited unexpectedly with {status} (attempt {})",
                        attempt + 1
                    );
                }
                Err(error) => {
                    services::log_error!("Lock", "Failed to wait on lock session: {error}");
                    break;
                }
            }

            if attempt < MAX_CRASH_RESTARTS {
                tokio::time::sleep(CRASH_RESTART_DELAY).await;
            }
        }

        session_active.store(false, Ordering::Release);
    });
}

fn run_session() {
    services::init_tokio_handle(tokio::runtime::Handle::current());
    services::init_logger_named("starshell-lock");
    services::install_panic_hook();
    services::log_info!("Lock", "Starting fresh lock session");

    application()
        .with_assets(Assets {})
        .with_quit_mode(QuitMode::Explicit)
        .run(|cx| {
            if let Err(error) = cx.text_system().add_fonts(assets::load_fonts()) {
                services::log_error!("Lock", "Failed to load fonts: {error}");
            }
            cx.set_global(state::LockState::new());
            surfaces::init(cx);
            surfaces::lock(cx);
        });
}

fn print_help() {
    println!(
        r#"Starshell lock - idle, sleep and session lock daemon

USAGE:
    starshell-lock [COMMAND]

COMMANDS:
    (no args)           Start the daemon
    lock                Lock the screen now
    reload-config       Reload the configuration
    quit                Stop the running daemon
    help, --help, -h    Print this help message"#
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_deleted_suffix_recovers_replaced_binary_path() {
        let deleted = PathBuf::from("/var/home/akergez/.local/bin/starshell-lock (deleted)");
        assert_eq!(
            strip_deleted_suffix(deleted),
            PathBuf::from("/var/home/akergez/.local/bin/starshell-lock")
        );
        let normal = PathBuf::from("/usr/bin/starshell-lock");
        assert_eq!(strip_deleted_suffix(normal.clone()), normal);
    }
}
