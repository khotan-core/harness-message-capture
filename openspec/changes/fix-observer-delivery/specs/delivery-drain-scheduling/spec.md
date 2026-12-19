## Purpose

Shares one delivery pass fairly across every customer the machine uploads for,
and shows what each of them received while the pass is still running.

## ADDED Requirements

### Requirement: Every customer gets a turn in every cycle

A delivery pass SHALL send at most one batch per route per cycle and SHALL take
another cycle while any route still has records. No route SHALL have to empty
before another route is served, and the order routes are named in SHALL NOT
decide who is served first.

#### Scenario: One customer has far more queued than another

- **WHEN** a pass drains a customer with several batches queued alongside a
  customer with one
- **THEN** the second customer's batch is delivered before the first customer's
  last batch

#### Scenario: A route can deliver nothing

- **WHEN** a route is refused, or its queue is unreadable
- **THEN** that route leaves the pass with its reason recorded and the remaining
  routes keep taking turns

### Requirement: Routes are drained at the same time

Routes SHALL upload concurrently within a cycle, so one slow endpoint delays
only its own customer.

#### Scenario: Two customers are ready at once

- **WHEN** two routes both have records to send
- **THEN** their requests are in flight together rather than one after the other

### Requirement: A pass gives delivery a bounded share of time

A delivery pass SHALL stop starting new batches once it has run past its time
budget, leaving the remaining records queued, so capturing newly written
transcript lines is not postponed indefinitely by a large backlog.

#### Scenario: A backlog is larger than one pass

- **WHEN** the queues still hold records when the pass budget is spent
- **THEN** the pass ends, the undelivered records stay queued, and the next pass
  resumes them

### Requirement: Delivery does not block transcript capture

The observer SHALL keep filesystem capture responsive while delivery requests
are in flight. A delivery pass SHALL run independently from the filesystem
watcher and SHALL wake when capture appends records.

#### Scenario: A slow backlog request is in flight

- **WHEN** an agent appends a transcript line while a backlog upload is waiting
  for Khotan
- **THEN** the observer reads and durably queues that line without waiting for
  the request to finish

#### Scenario: No queue was pending

- **WHEN** capture appends a live record while the delivery worker is idle
- **THEN** the worker wakes without waiting for the periodic full scan

### Requirement: Filesystem events use targeted capture

The observer SHALL read JSONL paths named by filesystem events instead of
enumerating every transcript file for each event. It SHALL retain periodic full
scans for startup, missed events, and sources that cannot be watched.

#### Scenario: One active transcript changes

- **WHEN** the filesystem watcher reports one JSONL path
- **THEN** the observer reads that path and does not enumerate unrelated
  transcript trees for that event

#### Scenario: An event was missed

- **WHEN** the periodic reconciliation reaches a file whose stored offset is
  behind its length
- **THEN** the missing records are durably queued as backlog

#### Scenario: A Cursor path has a nested repository collision

- **WHEN** a nested repository and a sibling path have the same lossy Cursor
  encoding
- **THEN** targeted resolution finds both identities and fails closed without a
  recursive scan of unrelated source trees

### Requirement: Progress is reported while the pass runs

The observer SHALL report what each route has delivered as the pass proceeds,
not only when it ends, and SHALL apply the same allow-list filtering to those
lines as to any other activity line.

#### Scenario: A drain runs for several cycles

- **WHEN** a route delivers a batch in a cycle after the first
- **THEN** a line for that route reports what it just delivered and how many of
  its records are still queued

#### Scenario: A drain finishes in one cycle

- **WHEN** every route empties in the first cycle
- **THEN** the pass prints its usual end-of-pass line and no duplicate progress
  line
