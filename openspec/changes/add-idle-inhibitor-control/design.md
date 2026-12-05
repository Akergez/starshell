# Design

## Context

`starshell-lock` owns the inactivity timers. The Wayland watcher creates two independent idle notifications with the configured delays, and the fallback tracker uses physical activity and an MPRIS playback predicate for locking. Explicit lock and logind sleep use their own paths. The bar's Control Center runs in the shell process and already supports inline expansion.

Niri 26.04 applies an aggregate inhibition state to its Wayland notifier. The public IPC has no inhibitor-owner query. Wayland idle-notify v2 supplies both ordinary and input-only notifications. Together they can show the difference between inactivity and compositor inhibition, with no owner metadata. [Niri inhibition state](https://github.com/niri-wm/niri/blob/v26.04/src/niri.rs#L3680-L3691) · [Niri IPC](https://github.com/niri-wm/niri/blob/v26.04/niri-ipc/src/lib.rs) · [Wayland protocol XML](https://gitlab.freedesktop.org/wayland/wayland-protocols/-/blob/main/staging/ext-idle-notify/ext-idle-notify-v1.xml)

## Goals / Non-Goals

**Goals**

- Keep the runtime inhibit in the process that owns the timers.
- Report confirmed sources and distinguish missing information from an empty list.

**Non-Goals**

- Changes to the compositor, persistent keep-awake preferences, or remote control of other applications' inhibitors.
- New system suspend policies or new monitor power backends.

## Decisions

1. **Open Idle from the tile grid.** Place Idle in the next row after Microphone and Camera. Lay it out across both columns while it is alone in its row. Use the standard tile width if another tile shares that row in the future. Use the existing tile component with `clock.svg` and the Idle label. The tile body opens and closes the details panel, which spans the full width below the row. Keep awake and the bounded inhibitor list live inside the panel. Reuse the grid's expansion state, theme tokens, focus behavior, and reduced-motion handling. Remove the earlier Idle header entry so the tile is the entry point.

2. **Make the lock daemon authoritative.** Keep one runtime manual flag in the idle service. While enabled, remove the two action notifications and cancel queued idle power-off work before acknowledging the change. On release, recreate both enabled notifications with their configured delays. Apply the same gate to the fallback tracker and reset its inactivity baseline on release. Keep the Wayland action notifications inhibitor-aware. Explicit lock and logind sleep paths remain callable independently. A Wayland inhibitor tied to the menu surface would depend on that surface remaining visible.

3. **Expose the status over the existing lock-daemon socket.** Add a typed status subscription that sends an initial snapshot and updates, plus an acknowledged request that sets the desired manual state. Keep the existing line-based commands compatible. Include the acknowledged manual flag, known active sources, and the compositor observation in the snapshot. Serialize changes in the daemon, treat repeat requests for the same state as idempotent, and keep socket work off the GPUI executor. Subscribe while the panel is open and reconnect after a bounded delay if the daemon restarts. A fire-and-forget toggle cannot distinguish a successful change from a disconnected daemon.

4. **Use evidence from the active idle path.** Name the manual inhibit and the MPRIS players that satisfy the existing fallback predicate when that fallback is active. For Wayland, negotiate idle-notify v2 and use a separate pair of short, equal-timeout notifications on the same seat while the panel is observed. Compare ordinary and input-only idle states after their events settle. When input-only idle is confirmed and the ordinary notification stays active, publish a generic compositor inhibitor. Reset the observation on activity and on reconnect. Keep these probes independent of the action timers, including when both actions are disabled. Logind lists its own locks and MPRIS playback on the Wayland path is insufficient evidence of an inhibitor. [logind inhibitor documentation](https://www.freedesktop.org/software/systemd/man/latest/systemd-inhibit.html)

## Risks / Trade-offs

- **Short differences between probe events** → coalesce events and wait for a stable comparison before reporting compositor inhibition. Represent inconclusive and unsupported observations explicitly.
- **Late events from retired idle timers** → discard stale notification events and check manual state at dispatch. Acknowledge a manual change after applying it to the idle action path.
- **Old daemon or temporary disconnect** → show that control is unavailable until a compatible daemon sends a fresh snapshot. Client errors leave confirmed state unchanged until recovery.

## Migration Plan

Ship the shell and lock daemon together. The feature keeps its manual state in memory and needs no config migration. Rolling back uses the existing shell and lock binaries.
