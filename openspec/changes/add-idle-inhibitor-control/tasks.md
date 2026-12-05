# Tasks

## 1. Lock daemon

- [x] 1.1 Add the runtime manual inhibit to the idle service. Gate both Wayland action notifications and the fallback tracker, cancel pending idle work on enable, and rearm enabled timers on release. Verify both actions stay paused while inhibited, full delays apply on release, and explicit lock and sleep still work.
- [x] 1.2 Publish the acknowledged manual state and the active MPRIS sources from the fallback predicate. Verify sources appear and disappear as the predicate changes and ordinary playback on the Wayland path creates no named entry.
- [x] 1.3 Add observer-scoped Wayland v2 probes and publish settled compositor status. Test inhibited, clear, inconclusive, and unsupported states, including an out-of-order probe pair and a reconnect. Verify the action notifications still honor external inhibitors.

## 2. IPC

- [x] 2.1 Add a status subscription and an acknowledged manual-state request to the existing lock-daemon socket. Test initial snapshots, live changes, repeated set requests, acknowledgement after applying the gate, and compatibility with the current lock and config-reload commands.

## 3. Control Center

- [x] 3.1 Move Idle from the header to the tile grid below Microphone and Camera. Use the clock icon and Idle label, span both columns when Idle is the only tile in its row, and restore one-column width if it shares a row. Reuse the inline panel and update the Control Center design reference. Verify lone and paired row layouts, expansion below the row, the bounded source list, and preservation of manual state on open and close.
- [x] 3.2 Subscribe to daemon state while the panel is open and handle pending, unavailable, and failed controls. Verify the switch follows acknowledgements and reloads state after disconnect and reconnect. Update the Control Center design reference with the button and panel behavior.

## 4. Integration

- [x] 4.1 Exercise the relocated Idle tile with the shell and lock daemon in a test Wayland session. Verify its full-width placement and inline panel, manual pause across both configured delays, release with and without a separate Wayland inhibitor, and the unnamed compositor row on Niri. Run formatting, Clippy, and relevant workspace tests.
