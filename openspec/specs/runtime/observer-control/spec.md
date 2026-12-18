# Observer control Specification

## Purpose

Defines a single, observable control surface for understanding and changing the background observer's lifecycle without risking captured data or durable delivery queues.

## Requirements

### Requirement: Interactive observer dashboard
The system SHALL provide an interactive terminal dashboard that can run independently of the background observer and SHALL display whether the observer is running, active, or paused; the selected throttle profile; tracked-source and pending-queue totals; and pending work grouped by customer route.

#### Scenario: Operator opens the dashboard
- **WHEN** an operator runs the dashboard command in a terminal
- **THEN** the system continuously refreshes the current observer and queue state without acquiring the observer singleton or performing capture work

#### Scenario: Dashboard has no terminal
- **WHEN** the dashboard command is run without an interactive terminal
- **THEN** the system exits with a concise instruction to use the scriptable status and control commands

### Requirement: Branded animated terminal experience
The dashboard SHALL render a prominent Khotan Observer lockup, use the current Khotan visual palette, and animate a subtle terminal-native ambient background while keeping state reads and observer work independent of the animation refresh rate.

#### Scenario: Dashboard animates while idle
- **WHEN** the dashboard is open and no key is pressed
- **THEN** the ambient frame continues to animate while service, queue, and configuration state refresh at a lower bounded cadence

#### Scenario: Terminal is narrow
- **WHEN** the terminal is too narrow for the full lockup or multi-column presentation
- **THEN** the dashboard falls back to a compact branded header and retains every control and status value

#### Scenario: Delivery queue is empty
- **WHEN** the dashboard observes zero pending records
- **THEN** it labels the delivery queue as caught up rather than implying that no records have been captured

### Requirement: Editable identified repositories
The dashboard SHALL let an operator open the existing Khotan-identified repository picker, review the currently included repositories, include or exclude entries, and return to the dashboard after saving or cancelling.

#### Scenario: Operator edits included repositories
- **WHEN** the operator opens the repository editor, changes checkbox selections, and saves
- **THEN** the same validated allowlist used by `configure` is atomically persisted and the running observer applies it through config reload

#### Scenario: Operator cancels repository editing
- **WHEN** the operator cancels the repository editor
- **THEN** the allowlist remains unchanged and the control dashboard resumes

### Requirement: Immediate lifecycle controls
The dashboard SHALL provide single-key actions to pause, resume, stop, edit repositories, and exit the dashboard, and SHALL clearly distinguish exiting the dashboard from stopping the observer.

#### Scenario: Pause from dashboard
- **WHEN** the operator presses the pause action while the observer is active
- **THEN** the observer stops capture and upload work promptly, remains installed, and the dashboard reports paused state

#### Scenario: Resume from dashboard
- **WHEN** the operator presses the resume action while the observer is paused or stopped
- **THEN** the system clears paused state, starts the background observer if necessary, and resumes from existing offsets and queues

#### Scenario: Stop from dashboard
- **WHEN** the operator presses the stop action
- **THEN** the LaunchAgent is unloaded without deleting configuration, offsets, or queued records

#### Scenario: Exit dashboard
- **WHEN** the operator presses the dashboard exit action
- **THEN** only the dashboard exits and the observer retains its current lifecycle state

### Requirement: Scriptable lifecycle controls
The system SHALL provide non-interactive commands to pause and resume the observer, and existing start, stop, and status commands SHALL report state consistently with the dashboard.

#### Scenario: Script pauses observer
- **WHEN** `pause` is invoked successfully
- **THEN** paused state is persisted and a running observer ceases capture and upload work without unloading

#### Scenario: Script resumes observer
- **WHEN** `resume` is invoked successfully
- **THEN** paused state is cleared and the background observer is running

### Requirement: Durable control state
Paused state and all lifecycle operations SHALL preserve source offsets and durable queued records across process restarts, application upgrades, and dashboard sessions.

#### Scenario: Restart while paused
- **WHEN** the LaunchAgent restarts while paused state is persisted
- **THEN** the observer remains idle until explicitly resumed and does not advance offsets or drain queues

#### Scenario: Stop with queued work
- **WHEN** the observer is stopped while records are queued
- **THEN** the same queued records remain available when the observer is next started or resumed
