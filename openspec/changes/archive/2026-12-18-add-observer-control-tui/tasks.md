## 1. Persisted Control and Profiles

- [x] 1.1 Add the serialized throttle profile, runtime budget values, paused state, backward-compatible defaults, and atomic configuration writes with unit tests.
- [x] 1.2 Add scriptable `pause`, `resume`, and `throttle` commands and make help/status output report the persisted control state.

## 2. Bounded Observer Work

- [x] 2.1 Parameterize transcript collection by the profile's per-file byte ceiling and test partial-progress continuation.
- [x] 2.2 Parameterize queue draining by payload, duration, concurrency, and request-delay budgets while retaining fair customer turns and existing delivery behavior.
- [x] 2.3 Make the watch loop respond promptly to config changes, honor persisted pause, and coalesce transcript notifications according to the active profile's scan cadence.

## 3. Interactive Dashboard

- [x] 3.1 Add a dependency-free raw-terminal dashboard that renders service, profile, tracked-file, total-queue, and per-route state without acquiring the observer singleton.
- [x] 3.2 Wire dashboard keys for pause/resume, start, stop, profile selection, and dashboard-only exit, with terminal restoration and non-TTY behavior covered by tests.
- [x] 3.3 Make the dashboard describe pending records as waiting to upload and render an explicit caught-up state when the queue is empty.
- [x] 3.4 Add a dashboard repository-editor key that reuses the validated configure picker, preserves cancel behavior, saves selections atomically, and restores the dashboard terminal state.
- [x] 3.5 Redesign the dashboard with the current Khotan palette, large responsive Khotan Observer lockup, alternate-screen lifecycle, and a lightweight animated background whose refresh does not multiply state reads.

## 4. Documentation and Verification

- [x] 4.1 Document background control, dashboard keys, throttle semantics, and safe backlog operation in the CLI help, README, and embedded glossary where appropriate.
- [x] 4.2 Run formatting, the full locked test suite, release build, offline installer smoke test, and strict OpenSpec validation; fix every failure.
- [x] 4.3 Document the workspace editor and caught-up queue semantics, then rerun full verification for the extended change.
