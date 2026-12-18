# Resource throttling Specification

## Purpose

Defines predictable resource profiles that bound observer disk, CPU, network, and concurrency costs while preserving eventual capture and delivery of all eligible records.

## Requirements

### Requirement: Named throttle profiles
The system SHALL provide `gentle`, `balanced`, and `fast` throttle profiles and SHALL persist the selected profile so background and foreground invocations use the same limits.

#### Scenario: Fresh or upgraded installation
- **WHEN** no throttle profile has previously been selected
- **THEN** the observer uses the laptop-friendly `gentle` profile

#### Scenario: Operator selects a profile
- **WHEN** an operator chooses a valid profile from the dashboard or scriptable command
- **THEN** the profile is persisted and a running observer applies it without losing progress or requiring manual reinstallation

#### Scenario: Invalid profile
- **WHEN** an operator supplies an unknown profile name
- **THEN** the command fails without changing the previously selected profile and lists the valid names

### Requirement: Bounded capture work
Each throttle profile SHALL bound the frequency of event-driven scans and the maximum bytes read from an individual transcript during one pass, with stricter limits in `gentle` than in `balanced` and stricter limits in `balanced` than in `fast`.

#### Scenario: Transcript has a large backlog
- **WHEN** a transcript contains more unread data than the active profile permits in one pass
- **THEN** the observer commits only the durably queued portion and continues from that offset in later passes

#### Scenario: Transcript receives rapid writes
- **WHEN** filesystem notifications arrive faster than the active profile's scan cadence
- **THEN** notifications are coalesced or deferred so capture scans do not exceed the profile cadence

### Requirement: Bounded delivery work
Each throttle profile SHALL bound upload concurrency, request payload size, delay between request groups, and the duration of a queue-drain pass, with `gentle` minimizing resource contention and `fast` maximizing intentional backfill throughput.

#### Scenario: Multiple customer queues are pending
- **WHEN** a drain pass runs under a constrained profile
- **THEN** no more than the profile's upload concurrency is active at once and every eligible customer receives a turn before the next cycle begins

#### Scenario: Drain budget expires
- **WHEN** the active profile's drain duration is exhausted
- **THEN** the observer returns to its event loop with all undelivered records still durable for a later pass

### Requirement: Live throttle visibility and control
The status command and dashboard SHALL display the selected profile, and both the dashboard and scriptable CLI SHALL allow changing it while the observer is installed.

#### Scenario: Profile changes during a backlog
- **WHEN** the operator changes from `fast` to `gentle` while records remain queued
- **THEN** subsequent capture and drain work uses gentle limits and queued records remain intact
