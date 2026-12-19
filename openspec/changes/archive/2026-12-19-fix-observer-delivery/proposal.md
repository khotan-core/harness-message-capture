## Why

Uploads had stalled: 19 records/second at `batch = 200` and nothing at all at
`batch >= 400`, with a queue of 128,768 records across five customers. Two
faults combined.

A batch was sized in records while what the endpoint and the uplink care about
is bytes, and a captured line varies from about 2 KB to over 150 KB. A fixed
count therefore built a body of unpredictable size — around 1 MiB in the calm
stretches of a queue, tens of MiB where large lines cluster. Once a body was big
enough that the upload could not finish inside the client's 20 second request
timeout, the route delivered nothing and reported `No answer in time`, pass
after pass. The reason line also discarded the HTTP status, so a refusal that
did come from the server read as `Key or request refused` and looked like a
credentials problem.

Meanwhile the drain emptied one customer at a time in label order, so a queue
that never emptied kept every later customer at zero.

## What Changes

- Size an upload batch in bytes (900 KiB budget) instead of records. Keep the
  configured `batch` preset at 2000 for compatibility, but cap each request at
  the ingest contract's 200 records. A stale, lower preset on disk moves up to
  the current one at load.
- Give an upload 60 seconds to answer instead of 20, measured against a
  near-megabyte batch with four customers uploading at once. Keep the identity
  check at 20 seconds, since it carries no records.
- Report the HTTP status and a short, redactor-scrubbed snippet of the server's
  own words in every delivery reason: `ingest 413 · Body exceeded 1mb limit`.
- Classify a size refusal apart from a credential refusal. The uploader halves
  its byte budget and retries instead of abandoning the route.
- Park a single record that no batch size can carry in
  `state/quarantine/oversize-<route>.ndjson` and step over it, so one outsized
  line cannot hold a customer's queue.
- Keep delivery progress in a per-route `cursor.json` (`offset`, `pending`,
  `scanned_to`). Dropping a delivered batch writes the cursor rather than
  rewriting the queue file, which is compacted only past 8 MiB of delivered
  prefix. Route listing reads `pending` from the cursor and scans only bytes
  appended since it last looked.
- Drain every route once per cycle, all routes concurrently, under a 120 second
  per-pass budget, so label order no longer decides who gets served.
- Print per-route delivery progress during a drain instead of only when the pass
  ends.
- Keep filesystem capture independent from delivery, so a slow endpoint or a
  large backlog cannot postpone reading a newly written transcript line.
- Store event-driven captures in a durable live queue beside the existing
  backlog queue, and always offer the live queue first on a route's next turn.
- Read only transcript paths named by filesystem events. Keep a periodic full
  scan for startup, missed events, Devin, and recovery.
- Cap requests at the ingest contract's 200-record limit, and honor
  `Retry-After` when Khotan applies backpressure.
- Refresh old queue labels from the matching live destination, so queues created
  under an earlier checkout name show the customer repository name.
- Replay a body-preserving redirect only when a parsed URL remains on the exact
  configured origin.
- Keep queue authorization pinned to the repository that captured its records,
  even when a credential path or display label moves between that repository's
  worktrees.
- Preserve Cursor's fail-closed path-ambiguity check for nested repositories
  without restoring a full recursive workspace scan.

## Capabilities

### New Capabilities
- `delivery-upload-batching`: how one upload batch is sized, and how the server's
  answer becomes a reason a person can act on.
- `delivery-spool-queue`: the durable per-route queue, its delivery cursor, and
  how records leave it.
- `delivery-drain-scheduling`: how the observer shares one pass across customers
  and reports what it delivered.

### Modified Capabilities
<!-- None. This is the first change recorded for this project. -->

## Impact

- `src/uploader.rs`: `Upload::TooLarge`, status- and body-bearing reasons.
- `Cargo.toml`: direct use of ureq's existing `url` dependency for redirect
  origin validation.
- `src/spool.rs`: `cursor.json`, `peek_batch`, cursor-stepping `drop_front`,
  compaction, `pending_for`, `quarantine_front`.
- `src/main.rs`: round-robin concurrent `drain` under `std::thread::scope`,
  payload budget and pass budget, incremental progress lines, and independent
  capture and delivery loops.
- `src/capture.rs` and `src/sources.rs`: targeted reads for filesystem events,
  with periodic full reconciliation.
- `src/config.rs`: `batch` preset raised to 2000; stale lower values move up.
- `dist/help.md`: the delivery-problem glossary, which ships inside the binary.
- On-disk state gains `spool/<route>/cursor.json`, may gain
  `spool/<route>/live.ndjson` and `live-cursor.json`, and may gain
  `quarantine/oversize-<route>.ndjson`. Existing queues need no migration: a
  missing cursor counts the file once and starts at offset 0.
