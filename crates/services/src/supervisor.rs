use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const RESTART_DELAY: Duration = Duration::from_secs(1);
const QUICK_CRASH_WINDOW: Duration = Duration::from_secs(10);
const MAX_QUICK_CRASHES: u32 = 5;

// A shell daemon that dies leaves the session without a bar or, worse, locked
// with nothing to type the password into, so the daemon is restarted until it
// exits cleanly or the compositor is gone.
pub fn supervise_daemon(supervised_env: &str, log_name: &str) -> std::io::Result<()> {
    crate::init_logger_named(log_name);
    crate::install_panic_hook();
    let program = std::env::args_os()
        .next()
        .map_or_else(std::env::current_exe, |program| Ok(program.into()))?;
    let mut quick_crashes = 0;
    loop {
        let started = Instant::now();
        let status = Command::new(&program).env(supervised_env, "1").status()?;
        if status.success() || !compositor_running() {
            return Ok(());
        }
        quick_crashes = if started.elapsed() < QUICK_CRASH_WINDOW {
            quick_crashes + 1
        } else {
            0
        };
        if quick_crashes >= MAX_QUICK_CRASHES {
            crate::log_error!(
                "Supervisor",
                "{program:?} keeps crashing ({status}), giving up"
            );
            return Err(std::io::Error::other(format!("{program:?} keeps crashing")));
        }
        crate::log_error!("Supervisor", "{program:?} exited ({status}), restarting");
        std::thread::sleep(RESTART_DELAY);
    }
}

fn compositor_running() -> bool {
    let (Some(runtime_dir), Some(display)) = (
        std::env::var_os("XDG_RUNTIME_DIR"),
        std::env::var_os("WAYLAND_DISPLAY"),
    ) else {
        return false;
    };
    Path::new(&runtime_dir).join(display).exists()
}
