## Why

The observer can already run continuously, but its only practical controls are separate CLI commands and its fixed upload drain can consume enough CPU, disk, and network capacity to make a developer laptop unusable during a large backlog. Operators need one visible, low-friction place to confirm activity, pause work immediately, and choose a sustainable resource level without losing queued data.

## What Changes

- Add an interactive terminal dashboard that shows service state, current throttle profile, source and queue totals, and per-customer pending work.
- Let operators edit the included Khotan-identified repositories from the dashboard with the existing validated checkbox picker.
- Label pending records as work waiting for upload and make the caught-up zero state explicit.
- Give the dashboard a large Khotan Observer lockup and a lightweight animated ambient background using the current Khotan forest, cream, yellow, and sky palette.
- Add single-key controls to pause, resume, stop, and change the throttle profile from the dashboard.
- Persist paused state and throttle choice so the LaunchAgent and future invocations agree on how the observer should behave.
- Add scriptable `pause`, `resume`, and `throttle` commands for automation and non-interactive use.
- Make capture and delivery honor configurable work budgets, including scan cadence, per-file read size, request concurrency, and drain duration.
- Default background operation to a laptop-friendly profile while retaining an explicit faster profile for intentional backfills.
- Preserve offsets and durable queues across pause, stop, restart, and throttle changes.

## Capabilities

### New Capabilities

- `runtime/observer-control`: Background lifecycle state, persisted pause/resume behavior, scriptable controls, and the interactive status dashboard.
- `runtime/resource-throttling`: Named resource profiles and bounded capture/upload behavior that can be changed without losing progress.

### Modified Capabilities

None.

## Impact

- Adds CLI surface and a small terminal UI module to `khotan-observer`.
- Extends machine configuration with persisted control state and a throttle profile.
- Changes the capture loop and uploader drain scheduling to consume profile-specific budgets.
- Updates LaunchAgent operation, status/help output, documentation, and unit tests.
- Avoids a new terminal UI dependency unless the existing raw-terminal primitives prove insufficient; binary size remains a constraint.
