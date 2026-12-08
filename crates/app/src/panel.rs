use std::process::Command;

use gpui::App;
use services::IpcCommand;

pub struct SettingsPanel;

impl SettingsPanel {
    pub fn open(_cx: &mut App) {
        send_or_spawn(IpcCommand::ShowSettings);
    }

    pub fn toggle(_cx: &mut App) {
        send_or_spawn(IpcCommand::ToggleSettings);
    }
}

fn send_or_spawn(command: IpcCommand) {
    if services::send_ipc_command("starshell-settings", &command).is_ok() {
        return;
    }
    let binary = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|dir| dir.join("starshell-settings")))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| std::path::PathBuf::from("starshell-settings"));
    if let Err(error) = Command::new(&binary).spawn() {
        services::log_error!("Settings", "Failed to launch {}: {error}", binary.display());
    }
}
