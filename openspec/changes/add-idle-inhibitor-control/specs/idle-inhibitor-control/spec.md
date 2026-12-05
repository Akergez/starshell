# Idle inhibitor control

## Purpose

Users can see what holds Starshell's idle timers and temporarily prevent automatic lock and monitor power off from the bar's Control Center.

## ADDED Requirements

### Requirement: Idle details in Control Center
Control Center SHALL provide an Idle tile in the grid below the Microphone and Camera row. The tile SHALL span the full grid width when it is alone in its row and use the standard tile width when another tile shares the row. When collapsed, the tile SHALL display its icon and Idle label.

#### Scenario: Idle occupies the unpaired last row
- **GIVEN** Idle is the only tile in its row
- **WHEN** Control Center lays out the grid
- **THEN** Idle fills the width of both columns

#### Scenario: Idle shares its row
- **GIVEN** another tile shares the Idle row
- **WHEN** Control Center lays out the grid
- **THEN** both tiles use the standard width of one column

#### Scenario: Open Idle details
- **GIVEN** the user has opened Control Center from the bar
- **WHEN** the user presses the Idle tile
- **THEN** a full-width panel expands below its row and shows the inhibitor status and Keep awake switch

#### Scenario: Close Idle details
- **WHEN** the user presses the Idle tile again or opens another expandable section
- **THEN** the Idle panel collapses and any active manual inhibit remains effective

### Requirement: Show confirmed inhibitor status
The Idle panel SHALL update while open. It SHALL show each known active source by its available name and represent confirmed compositor inhibition with unknown ownership as a single compositor entry.

#### Scenario: A known blocker changes
- **GIVEN** an application or service is known to actively hold a Starshell idle timer
- **WHEN** the Idle panel is open
- **THEN** the panel shows its available name and removes it when it stops inhibiting idle

#### Scenario: The compositor confirms inhibition without an owner
- **WHEN** the compositor prevents idle and supplies no ownership information
- **THEN** the panel shows a generic compositor inhibitor without attributing it to a particular application

#### Scenario: Compositor status is inconclusive
- **WHEN** the compositor cannot provide sufficient information or the observation is still settling
- **THEN** the panel shows that compositor status is unavailable or pending and retains any confirmed inhibitor entries

#### Scenario: No inhibitors are active
- **WHEN** the available information confirms that no inhibitors are active
- **THEN** the panel shows an empty state indicating that no applications or manual action are holding idle

### Requirement: Set and release the manual inhibitor
The manual inhibitor SHALL pause both Starshell inactivity timers while enabled. Releasing it SHALL start each enabled timer with its full configured delay, subject to any other applicable inhibitors.

#### Scenario: Keep the session awake
- **WHEN** the user enables the manual inhibitor and waits longer than both configured delays without input
- **THEN** Starshell neither locks automatically nor powers off monitors due to those timers
- **AND** opening the Idle panel shows the enabled switch and a manual inhibitor entry

#### Scenario: Resume idle timing
- **GIVEN** the manual inhibitor is active
- **WHEN** the user disables it
- **THEN** the manual entry disappears and each enabled timer starts with its full configured delay
- **AND** any independently active inhibitors continue to apply

#### Scenario: Explicit lock and sleep
- **WHEN** a manual inhibitor is active and the user explicitly locks the session or the system prepares to sleep
- **THEN** Starshell handles locking through the corresponding normal path

#### Scenario: Lock daemon restart
- **WHEN** the lock daemon restarts
- **THEN** the manual inhibitor starts disabled and the panel reflects the new state

### Requirement: Report control availability
The Idle panel SHALL reflect the manual state acknowledged by the lock daemon and SHALL indicate when it cannot read or change that state.

#### Scenario: Lock daemon is temporarily unavailable
- **WHEN** the lock daemon disconnects or a request fails
- **THEN** the panel displays the unavailable or failed state and avoids showing an unconfirmed change as applied
- **AND** the panel loads a fresh snapshot after reconnecting
