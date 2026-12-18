## Context

The observer is a single small Rust binary with a LaunchAgent, a filesystem watcher, persisted JSON offsets, and per-route durable spool files. Configuration is reloaded inside the watch loop, but scan size, drain duration, payload budget, and route concurrency are currently compile-time constants. The existing picker already demonstrates raw-terminal input without adding a TUI dependency. See `proposal.md` for motivation and the runtime specs for observable behavior.

## Goals / Non-Goals

**Goals:**

- Keep control operations local, inspectable, and independent of network availability.
- Make pause and throttle changes visible to a running LaunchAgent promptly.
- Bound the expensive work itself, not merely lower process priority.
- Preserve the current durable-offset rule: advance only after records are durably queued or intentionally skipped.
- Keep the binary small and avoid an additional terminal UI framework.

**Non-Goals:**

- A macOS menu-bar or AppKit application.
- Remote control, authentication, or a local HTTP control server.
- Exact CPU-percentage enforcement or OS-wide bandwidth shaping.
- Deleting or rewriting existing backlog as part of throttling.

## Decisions

### Persist controls in the existing machine configuration

Add `paused` and a serialized throttle profile to `config.toml`, using serde defaults so existing installations migrate to `paused = false` and `gentle`. Configuration writes will use a staged file and atomic rename so the daemon never observes a partially written control update.

This avoids a second state file and lets every CLI invocation share one source of truth. A socket or local HTTP service was rejected because it complicates upgrades and makes controls unavailable when the daemon is stopped.

### Use three fixed profiles rather than arbitrary numeric tuning

A profile resolves to a typed runtime budget: minimum scan interval, per-file read ceiling, payload ceiling, drain duration, maximum concurrent route uploads, and delay between request groups. Fixed profiles provide safe combinations and a small UI. Arbitrary knobs were rejected because unsafe combinations are difficult to explain and test.

The intended ordering is:

| Profile | Scan interval | Read/file/pass | Payload | Drain pass | Upload concurrency | Inter-group delay |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| gentle | 60 s | 256 KiB | 256 KiB | 10 s | 1 | 500 ms |
| balanced | 15 s | 1 MiB | 512 KiB | 30 s | 2 | 100 ms |
| fast | event debounce | 4 MiB | 900 KiB | 120 s | all routes | none |

### Treat config changes as control-plane events

The observer will watch the configuration directory in addition to transcript roots. A config event reloads pause/profile state without forcing an immediate transcript scan. While paused, the process remains alive but does not call capture or drain code. This keeps resume responsive while avoiding a polling loop that would itself add load.

Event-driven transcript scans will also check the profile's minimum interval. Notifications arriving sooner are coalesced into the normal fallback pass rather than sleeping inside the event handler.

### Keep the dashboard separate from the observer singleton

`khotan-observer control` is a second process that reads configuration, LaunchAgent state, offset count, and spool cursor metadata. It never scans transcript roots and never acquires the singleton. Raw terminal mode, ANSI redraw, and byte input follow the existing picker pattern.

Keys are `p` pause/resume, `1` gentle, `2` balanced, `3` fast, `s` stop, `r` resume/start, `e` edit repositories, and `q` exit dashboard. Scriptable `pause`, `resume`, and `throttle <profile>` commands call the same control functions.

The repository editor temporarily drops the dashboard's raw-terminal guard, opens the existing `configure` checkbox picker, atomically saves a changed allowlist, then restores dashboard raw mode. It reuses destination discovery, validation, exact-name matching, and cancel behavior instead of maintaining a second selection model.

Pending counts are labeled as records waiting to upload. Zero renders as `caught up`, because capture and delivery normally complete within one observer pass and an empty durable spool is the healthy steady state.

The dashboard uses the current public Khotan palette: forest `#1f4235`, cream `#efe2c7`, yellow `#ffec88`, and sky `#b9d9e3`. A large block-character Khotan lockup with an `OBSERVER` subtitle anchors the screen. Sparse geometric particles move through unused cells on a forest background. Animation redraws at a modest frame rate, while filesystem/config/spool snapshots refresh at most once per second, so visual polish does not multiply disk work. The dashboard runs as a separate process and therefore adds no animation cost to the background observer.

An alternate-screen RAII guard owns raw mode, cursor visibility, and screen restoration. It can suspend itself before the repository picker and resume afterward. Rendering uses a compact fallback below the full-lockup width.

### Pass runtime budgets into capture and drain boundaries

The per-file ceiling becomes an argument to capture collection rather than a global constant. Drain receives a budget and processes route lanes in chunks no larger than the configured concurrency. Every lane still gets one turn per cycle; a budget check happens between complete cycles so a slow customer cannot corrupt or partially commit another customer's turn.

Request groups sleep only after a group completes and only when more work remains. The existing payload-halving behavior remains bounded by the profile payload ceiling.

## Risks / Trade-offs

- **[A gentle profile can take a long time to clear a large backlog]** → The dashboard exposes the backlog and makes balanced/fast a one-key, reversible choice.
- **[A network request can outlast the nominal drain duration]** → Duration is a cooperative boundary checked between complete route turns; requests are never killed mid-flight.
- **[Rapid live transcript growth can keep a progress total moving]** → The dashboard reports current durable pending counts rather than claiming a fixed completion percentage.
- **[Config replacement can invalidate a file watch]** → Watch the configuration directory, filter events to the config filename, and reload after each matching event.
- **[Terminal state can be left raw after interruption]** → Use an RAII guard that restores the saved `stty` state on every normal error and drop path.
- **[Animation could cause unnecessary disk or CPU work]** → Decouple frequent in-memory frame rendering from one-second state snapshots and use deterministic sparse particles with no new dependency.

## Migration Plan

1. Existing configs deserialize with default control fields.
2. The next explicit configure/control write renders the new fields atomically.
3. Install the binary using the existing new-inode replacement workflow.
4. Start the LaunchAgent; it defaults to gentle and honors any persisted paused state.
5. Roll back by installing the previous release. Unknown fields are ignored by the previous serde configuration, and queues/offsets remain compatible.
