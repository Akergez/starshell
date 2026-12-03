use chrono::Local;
use std::fs::OpenOptions;
use std::io::Write;
use std::sync::Mutex;

static LOG_FILE: Mutex<Option<std::fs::File>> = Mutex::new(None);

pub fn init_logger() {
    init_logger_named("starshell");
}

pub fn init_logger_named(name: &str) {
    let log_dir = dirs::data_local_dir()
        .map(|p| p.join("starshell"))
        .unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
    let _ = std::fs::create_dir_all(&log_dir);
    let file_path = log_dir.join(format!("{name}.log"));

    match OpenOptions::new()
        .create(true)
        .append(true)
        .open(&file_path)
    {
        Ok(file) => {
            if let Ok(mut guard) = LOG_FILE.lock() {
                *guard = Some(file);
            }
        }
        Err(err) => {
            eprintln!(
                "[LOG ERROR] Failed to open log file at {:?}: {err}",
                file_path
            );
        }
    }
}

pub fn log(level: &str, target: &str, msg: &str) {
    let timestamp = Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let line = format!("[{timestamp}] [{level}] [{target}] {msg}\n");

    let _ = std::io::stderr().write_all(line.as_bytes());

    if let Ok(mut guard) = LOG_FILE.lock()
        && let Some(file) = guard.as_mut()
    {
        let _ = file.write_all(line.as_bytes());
        let _ = file.flush();
    }
}

// A daemon that dies silently looks exactly like a wedged one; make sure a
// panic always reaches the log file before the process goes down.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        log("ERROR", "PANIC", &info.to_string());
    }));
}

#[macro_export]
macro_rules! log_info {
    ($target:expr, $($arg:tt)*) => {
        $crate::logger::log("INFO", $target, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_warn {
    ($target:expr, $($arg:tt)*) => {
        $crate::logger::log("WARN", $target, &format!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_error {
    ($target:expr, $($arg:tt)*) => {
        $crate::logger::log("ERROR", $target, &format!($($arg)*))
    };
}
