use std::io::Write;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle};

use crate::compositor::{CompositorService, FocusedWindowTarget};

mod virtual_keyboard_protocol {
    #![allow(dead_code, non_camel_case_types, unused_unsafe, unused_variables)]
    #![allow(non_upper_case_globals, non_snake_case, unused_imports)]
    #![allow(missing_docs, clippy::all)]

    use wayland_client;
    use wayland_client::backend as wayland_backend;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        use wayland_client::backend as wayland_backend;
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/virtual-keyboard-unstable-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("protocols/virtual-keyboard-unstable-v1.xml");
}

use virtual_keyboard_protocol::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};

// Linux evdev keycodes (input-event-codes.h).
const KEY_LEFTCTRL: u32 = 29;
const KEY_LEFTSHIFT: u32 = 42;
const KEY_V: u32 = 47;

// Wayland wl_keyboard::key_state values.
const KEY_STATE_RELEASED: u32 = 0;
const KEY_STATE_PRESSED: u32 = 1;

// Wayland wl_keyboard::keymap_format::xkb_v1.
const KEYMAP_FORMAT_XKB_V1: u32 = 1;

// Standard XKB real modifier bits.
const MOD_SHIFT: u32 = 1 << 0;
const MOD_CTRL: u32 = 1 << 2;

// Minimal valid US QWERTY XKB v1 keymap containing Left Ctrl, Left Shift, and V.
// Using an explicit Group1 US mapping guarantees Ctrl+V / Ctrl+Shift+V works
// reliably even when the user's physical keyboard is switched to a non-Latin
// layout (e.g. Russian).
const MINIMAL_XKB_KEYMAP: &[u8] = concat!(
    "xkb_keymap {\n",
    "    xkb_keycodes \"(unnamed)\" {\n",
    "        minimum = 8;\n",
    "        maximum = 255;\n",
    "        <LCTL> = 37;\n",
    "        <LFSH> = 50;\n",
    "        <AB04> = 55;\n",
    "    };\n",
    "    xkb_types \"(unnamed)\" {\n",
    "        type \"ONE_LEVEL\" {\n",
    "            modifiers = none;\n",
    "            level_name[Level1] = \"Any\";\n",
    "        };\n",
    "        type \"ALPHABETIC\" {\n",
    "            modifiers = Shift;\n",
    "            map[Shift] = Level2;\n",
    "            level_name[Level1] = \"Base\";\n",
    "            level_name[Level2] = \"Caps\";\n",
    "        };\n",
    "    };\n",
    "    xkb_compatibility \"(unnamed)\" {\n",
    "        interpret.useModMapMods = AnyLevel;\n",
    "        interpret.repeat = False;\n",
    "        interpret Shift_L+AnyOf(all) {\n",
    "            action = SetMods(modifiers=Shift);\n",
    "        };\n",
    "        interpret Control_L+AnyOf(all) {\n",
    "            action = SetMods(modifiers=Control);\n",
    "        };\n",
    "        interpret Any+AnyOf(all) {\n",
    "            action = SetMods(modifiers=modMapMods, clearLocks);\n",
    "        };\n",
    "    };\n",
    "    xkb_symbols \"(unnamed)\" {\n",
    "        key <LCTL> {\n",
    "            type = \"ONE_LEVEL\",\n",
    "            symbols[Group1] = [ Control_L ]\n",
    "        };\n",
    "        key <LFSH> {\n",
    "            type = \"ONE_LEVEL\",\n",
    "            symbols[Group1] = [ Shift_L ]\n",
    "        };\n",
    "        key <AB04> {\n",
    "            type = \"ALPHABETIC\",\n",
    "            symbols[Group1] = [ v, V ]\n",
    "        };\n",
    "        modifier_map Shift { <LFSH> };\n",
    "        modifier_map Control { <LCTL> };\n",
    "    };\n",
    "};\n\0"
)
.as_bytes();

const TERMINAL_APP_IDS: &[&str] = &[
    "alacritty",
    "blackbox",
    "com.mitchellh.ghostty",
    "com.raggesilver.blackbox",
    "com.lassevestergaard.termy",
    "contour",
    "cool-retro-term",
    "cosmic-term",
    "deepin-terminal",
    "dev.warp.warp",
    "foot",
    "footclient",
    "ghostty",
    "gnome-terminal",
    "gnome-terminal-server",
    "guake",
    "hyper",
    "kgx",
    "kitty",
    "konsole",
    "lxterminal",
    "mate-terminal",
    "mlterm",
    "org.contourterminal.contour",
    "org.gnome.console",
    "org.gnome.ptyxis",
    "org.gnome.terminal",
    "org.kde.konsole",
    "org.kde.yakuake",
    "org.wezfurlong.wezterm",
    "ptyxis",
    "qterminal",
    "rio",
    "rxvt",
    "sakura",
    "st",
    "st-256color",
    "tabby",
    "terminator",
    "termy",
    "tilda",
    "tilix",
    "tty7",
    "tty7-app",
    "urxvt",
    "uxterm",
    "warp",
    "waveterm",
    "wezterm",
    "xfce4-terminal",
    "xterm",
    "yakuake",
    "zutty",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteShortcut {
    CtrlV,
    CtrlShiftV,
}

pub fn shortcut_for_app(app_id: Option<&str>) -> PasteShortcut {
    let Some(raw) = app_id else {
        return PasteShortcut::CtrlV;
    };
    let normalized = raw.trim().to_ascii_lowercase();
    let normalized = normalized.strip_suffix(".desktop").unwrap_or(&normalized);
    if normalized.is_empty() {
        return PasteShortcut::CtrlV;
    }
    if TERMINAL_APP_IDS.contains(&normalized) {
        return PasteShortcut::CtrlShiftV;
    }
    if let Some(tail) = normalized.rsplit('.').next()
        && tail != normalized
        && !matches!(tail, "terminal" | "console" | "app" | "desktop")
        && TERMINAL_APP_IDS.contains(&tail)
    {
        return PasteShortcut::CtrlShiftV;
    }
    PasteShortcut::CtrlV
}

/// Triggers an automatic paste into the previously focused window after the
/// clipboard overlay has closed.
pub fn auto_paste_after_close(
    compositor: CompositorService,
    target: Option<FocusedWindowTarget>,
) {
    crate::spawn_tokio(async move {
        // Give the overlay layer-shell window a brief moment to flush its unmap
        // request to the compositor.
        tokio::time::sleep(Duration::from_millis(25)).await;

        let active_app_id = if compositor.is_niri() {
            match restore_and_wait_niri_focus(&compositor, target.as_ref()).await {
                Some(app_id) => app_id,
                None => {
                    crate::log_info!(
                        "Clipboard",
                        "Skipping auto-paste: no focused window after closing overlay"
                    );
                    return;
                }
            }
        } else {
            tokio::time::sleep(Duration::from_millis(75)).await;
            let live = compositor.focused_application().await;
            live.or_else(|| target.as_ref().and_then(|t| t.app_id.clone()))
        };

        // Allow the focused application to finish handling wl_keyboard::enter
        // and the updated clipboard selection offer before synthesizing Ctrl+V.
        tokio::time::sleep(Duration::from_millis(45)).await;

        let shortcut = shortcut_for_app(active_app_id.as_deref());
        let result = crate::spawn_blocking(move || send_paste_shortcut(shortcut)).await;
        match result {
            Ok(Ok(())) => {
                crate::log_info!(
                    "Clipboard",
                    "Auto-pasted ({shortcut:?}) into {:?}",
                    active_app_id.as_deref().unwrap_or("unknown")
                );
            }
            Ok(Err(error)) => {
                crate::log_warn!("Clipboard", "Auto-paste failed: {error}");
            }
            Err(error) => {
                crate::log_warn!("Clipboard", "Auto-paste task failed: {error}");
            }
        }
    });
}

async fn restore_and_wait_niri_focus(
    compositor: &CompositorService,
    target: Option<&FocusedWindowTarget>,
) -> Option<Option<String>> {
    let expected_id = target.and_then(|t| t.id);
    let fallback_app_id = target.and_then(|t| t.app_id.clone());

    let deadline = Instant::now() + Duration::from_millis(220);
    let mut current: Option<FocusedWindowTarget> = None;

    while Instant::now() < deadline {
        let comp = compositor.clone();
        current = crate::spawn_blocking(move || comp.focused_window_target())
            .await
            .ok()
            .flatten();
        if current.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // With focus-follows-mouse enabled, moving the pointer over a centered
    // clipboard overlay to click an item can land the pointer on an adjacent
    // window when the overlay closes. Explicitly restore the pre-overlay window
    // so the pasted content always lands where the user's text cursor was.
    if let Some(expected_id) = expected_id
        && current.as_ref().and_then(|w| w.id) != Some(expected_id)
    {
        let comp = compositor.clone();
        let focused = crate::spawn_blocking(move || comp.focus_window(expected_id))
            .await
            .unwrap_or(false);
        if focused {
            let restore_deadline = Instant::now() + Duration::from_millis(160);
            while Instant::now() < restore_deadline {
                let comp = compositor.clone();
                let probed = crate::spawn_blocking(move || comp.focused_window_target())
                    .await
                    .ok()
                    .flatten();
                if probed.as_ref().and_then(|w| w.id) == Some(expected_id) {
                    current = probed;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }

    let focused = current?;
    Some(focused.app_id.or(fallback_app_id))
}

#[derive(Default)]
struct VkState {
    seat: Option<wl_seat::WlSeat>,
    vk_manager: Option<ZwpVirtualKeyboardManagerV1>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for VkState {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            if interface == "wl_seat" && state.seat.is_none() {
                state.seat = Some(registry.bind::<wl_seat::WlSeat, _, _>(
                    name,
                    version.min(7),
                    qh,
                    (),
                ));
            } else if interface == "zwp_virtual_keyboard_manager_v1" && state.vk_manager.is_none() {
                state.vk_manager = Some(registry.bind::<ZwpVirtualKeyboardManagerV1, _, _>(
                    name,
                    version.min(1),
                    qh,
                    (),
                ));
            }
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for VkState {
    fn event(
        _: &mut Self,
        _: &wl_seat::WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardManagerV1, ()> for VkState {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardManagerV1,
        _: <ZwpVirtualKeyboardManagerV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpVirtualKeyboardV1, ()> for VkState {
    fn event(
        _: &mut Self,
        _: &ZwpVirtualKeyboardV1,
        _: <ZwpVirtualKeyboardV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

pub fn send_paste_shortcut(shortcut: PasteShortcut) -> anyhow::Result<()> {
    match send_via_wayland_virtual_keyboard(shortcut) {
        Ok(()) => Ok(()),
        Err(wayland_error) => {
            if send_via_wtype(shortcut).is_ok() {
                return Ok(());
            }
            Err(wayland_error)
        }
    }
}

fn create_keymap_fd(bytes: &[u8]) -> std::io::Result<OwnedFd> {
    let name = c"starshell-vk-keymap";
    // SAFETY: valid NUL-terminated static C string and standard Linux flags.
    let raw_fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if raw_fd >= 0 {
        // SAFETY: memfd_create returned a newly owned file descriptor.
        let mut file = unsafe { std::fs::File::from_raw_fd(raw_fd) };
        file.write_all(bytes)?;
        return Ok(OwnedFd::from(file));
    }

    // Fallback for environments where memfd_create is restricted.
    let path = std::env::temp_dir().join(format!(
        "starshell-vk-keymap-{}.xkb",
        std::process::id()
    ));
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)?;
    let _ = std::fs::remove_file(&path);
    file.write_all(bytes)?;
    Ok(OwnedFd::from(file))
}

fn send_via_wayland_virtual_keyboard(shortcut: PasteShortcut) -> anyhow::Result<()> {
    let conn = Connection::connect_to_env()?;
    let display = conn.display();
    let mut event_queue = conn.new_event_queue::<VkState>();
    let qh = event_queue.handle();

    let _registry = display.get_registry(&qh, ());
    let mut state = VkState::default();
    event_queue.roundtrip(&mut state)?;

    let seat = state
        .seat
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Wayland compositor exposes no wl_seat"))?;
    let manager = state.vk_manager.as_ref().ok_or_else(|| {
        anyhow::anyhow!("Wayland compositor does not support zwp_virtual_keyboard_manager_v1")
    })?;

    let vk = manager.create_virtual_keyboard(seat, &qh, ());
    let keymap_fd = create_keymap_fd(MINIMAL_XKB_KEYMAP)?;
    vk.keymap(
        KEYMAP_FORMAT_XKB_V1,
        keymap_fd.as_fd(),
        MINIMAL_XKB_KEYMAP.len() as u32,
    );
    event_queue.roundtrip(&mut state)?;

    let start = Instant::now();
    let timestamp = || start.elapsed().as_millis() as u32;
    let use_shift = shortcut == PasteShortcut::CtrlShiftV;
    let active_mods = if use_shift {
        MOD_CTRL | MOD_SHIFT
    } else {
        MOD_CTRL
    };

    // Press modifiers first and advertise modifier state.
    vk.key(timestamp(), KEY_LEFTCTRL, KEY_STATE_PRESSED);
    if use_shift {
        vk.key(timestamp(), KEY_LEFTSHIFT, KEY_STATE_PRESSED);
    }
    vk.modifiers(active_mods, 0, 0, 0);
    event_queue.roundtrip(&mut state)?;
    std::thread::sleep(Duration::from_millis(10));

    // Press and release V.
    vk.key(timestamp(), KEY_V, KEY_STATE_PRESSED);
    event_queue.roundtrip(&mut state)?;
    std::thread::sleep(Duration::from_millis(15));

    vk.key(timestamp(), KEY_V, KEY_STATE_RELEASED);
    if use_shift {
        vk.key(timestamp(), KEY_LEFTSHIFT, KEY_STATE_RELEASED);
    }
    vk.key(timestamp(), KEY_LEFTCTRL, KEY_STATE_RELEASED);
    vk.modifiers(0, 0, 0, 0);
    event_queue.roundtrip(&mut state)?;

    // Keep the virtual keyboard alive briefly so the compositor delivers the
    // key-up / modifier-clear events before tearing down the device.
    std::thread::sleep(Duration::from_millis(15));
    vk.destroy();
    event_queue.roundtrip(&mut state)?;
    Ok(())
}

fn send_via_wtype(shortcut: PasteShortcut) -> anyhow::Result<()> {
    let mut cmd = Command::new("wtype");
    cmd.arg("-M").arg("ctrl");
    if shortcut == PasteShortcut::CtrlShiftV {
        cmd.arg("-M").arg("shift");
    }
    cmd.arg("-k").arg("v");
    if shortcut == PasteShortcut::CtrlShiftV {
        cmd.arg("-m").arg("shift");
    }
    cmd.arg("-m").arg("ctrl");
    let status = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    anyhow::ensure!(status.success(), "wtype exited with {status}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_app_ids_use_ctrl_shift_v_and_regular_apps_use_ctrl_v() {
        for app in [
            "kitty",
            "Alacritty",
            "foot",
            "com.lassevestergaard.termy",
            "tty7",
            "tty7-app",
            "org.kde.konsole",
            "org.wezfurlong.wezterm",
            "com.mitchellh.ghostty",
            "org.gnome.Ptyxis",
            "org.gnome.Terminal.desktop",
            "xfce4-terminal",
        ] {
            assert_eq!(
                shortcut_for_app(Some(app)),
                PasteShortcut::CtrlShiftV,
                "expected Ctrl+Shift+V for terminal {app}"
            );
        }

        for app in [
            "google-chrome",
            "firefox",
            "code",
            "antigravity-app",
            "org.telegram.desktop",
            "md.obsidian.Obsidian",
            "ai.opencode.desktop",
            "org.kde.dolphin",
            "thunar",
            "AmneziaVPN",
            "com.freerdp.client.sdl3",
            "",
        ] {
            assert_eq!(
                shortcut_for_app(Some(app)),
                PasteShortcut::CtrlV,
                "expected Ctrl+V for app {app}"
            );
        }

        assert_eq!(shortcut_for_app(None), PasteShortcut::CtrlV);
    }

    #[test]
    fn minimal_keymap_is_nul_terminated_and_defines_paste_keys() {
        assert_eq!(MINIMAL_XKB_KEYMAP.last(), Some(&0));
        let text = std::str::from_utf8(&MINIMAL_XKB_KEYMAP[..MINIMAL_XKB_KEYMAP.len() - 1])
            .expect("valid UTF-8 keymap");
        assert!(text.contains("<LCTL> = 37;"));
        assert!(text.contains("<LFSH> = 50;"));
        assert!(text.contains("<AB04> = 55;"));
        assert!(text.contains("[ v, V ]"));
    }

    #[test]
    #[ignore = "sends a live Wayland Ctrl+V keystroke to the currently focused window"]
    fn live_wayland_virtual_keyboard_paste() {
        send_via_wayland_virtual_keyboard(PasteShortcut::CtrlV)
            .expect("virtual keyboard Ctrl+V");
    }
}
