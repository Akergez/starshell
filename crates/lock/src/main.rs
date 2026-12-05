mod components;
mod state;
mod surfaces;
mod view;

use assets::Assets;
use gpui::{App, QuitMode};
use gpui_platform::application;
use services::IpcCommand;

const SOCKET_NAME: &str = "starshell-lock";
const SUPERVISED_ENV: &str = "STARSHELL_LOCK_SUPERVISED";

fn main() -> std::io::Result<()> {
    if std::env::args().len() == 1 && std::env::var_os(SUPERVISED_ENV).is_none() {
        return services::supervise_daemon(SUPERVISED_ENV, "starshell-lock");
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let _runtime_context = runtime.enter();
    run();
    Ok(())
}

fn run() {
    services::init_tokio_handle(tokio::runtime::Handle::current());
    services::init_logger_named("starshell-lock");
    services::install_panic_hook();
    services::log_info!(
        "Lock",
        "starshell-lock {} starting",
        env!("CARGO_PKG_VERSION")
    );

    let args: Vec<String> = std::env::args().skip(1).collect();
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

    application()
        .with_assets(Assets {})
        .with_quit_mode(QuitMode::Explicit)
        .run(|cx| {
            if let Err(error) = cx.text_system().add_fonts(assets::load_fonts()) {
                services::log_error!("Lock", "Failed to load fonts: {error}");
            }
            cx.set_global(state::LockState::new());
            surfaces::init(cx);
            handle_commands(cx);
            ipc_subscriber.start_with_idle(&cx.global::<state::LockState>().idle);
        });
}

fn handle_commands(cx: &mut App) {
    cx.spawn(async move |cx| {
        loop {
            services::wait_for_ipc_command().await;
            let config = cx.update(|cx| {
                let mut reload = false;
                while let Some(command) = services::pop_ipc_command() {
                    match command {
                        IpcCommand::Lock => surfaces::lock(cx),
                        IpcCommand::ReloadConfig => reload = true,
                        IpcCommand::Quit => cx.quit(),
                        _ => {}
                    }
                }
                reload.then(|| cx.global::<state::LockState>().config.clone())
            });
            if let Some(config) = config {
                match services::spawn_blocking(move || config.reload()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        services::log_warn!("Lock", "Failed to reload config: {error}")
                    }
                    Err(error) => services::log_warn!("Lock", "Config reload task failed: {error}"),
                }
            }
        }
    })
    .detach();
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
