# Proposal

## Why

Starshell's automatic lock and monitor-off timers can be held by idle inhibitors. The bar's Control Center needs a place to show what is holding those timers and let the user keep the session awake temporarily.

## What Changes

- Add an Idle tile to the Control Center grid below Microphone and Camera. It spans the last row while it is the only tile there and expands to reveal the current idle inhibitors and a manual inhibit switch.
- Name sources when their effect on Starshell is known. Show a generic compositor inhibitor when Wayland confirms inhibition but does not identify its owner.
- Let the user enable and release their own inhibit for both Starshell idle timers. The manual inhibit lasts for the running lock daemon and applies while the panel is closed.

## Capabilities

### New Capabilities

- `idle-inhibitor-control` covers idle-inhibitor visibility and the manual control in Control Center.

### Modified Capabilities

## Impact

- Starshell's Control Center tile grid and panel state, the lock daemon's idle service, and the IPC between the shell and lock daemon.
- Uses the installed compositor's Wayland protocol plus Starshell's own idle state. Niri can remain on its standard build.
