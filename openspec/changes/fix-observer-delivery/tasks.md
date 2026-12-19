## 1. Read the queue by bytes

- [x] 1.1 Read the front of a route by a byte budget and a record ceiling,
      always returning at least one record so an outsized line cannot stall
- [x] 1.2 Keep a malformed queue line a hard error rather than a skipped row
- [x] 1.3 Cover the budget, the always-one rule, and the malformed line in tests

## 2. Make a refusal legible

- [x] 2.1 Carry the operation, the HTTP status, and a clipped, redacted excerpt
      of the response body in every delivery reason
- [x] 2.2 Separate a size refusal from a credential refusal, and keep a size
      refusal on the identity check from shrinking any batch
- [x] 2.3 Cover a refusal reason, a size refusal, and excerpt clipping in tests

## 3. Replace the queue rewrite with a cursor

- [x] 3.1 Record `offset`, `pending`, and `scanned_to` per route, written
      atomically beside the records
- [x] 3.2 Advance the cursor on a delivered batch instead of rewriting the file,
      and release the file once a route empties
- [x] 3.3 Compact only past 8 MiB of delivered prefix
- [x] 3.4 Count pending from the cursor, scanning only newly appended bytes, and
      discard a cursor that disagrees with the file
- [x] 3.5 Cover the cursor advance, incremental counting, and compaction in tests

## 4. Share the pass across customers

- [x] 4.1 Drain one batch per route per cycle with routes running concurrently
      under a scope
- [x] 4.2 Stop starting batches once the pass budget is spent
- [x] 4.3 Halve a route's byte budget on a size refusal, and send one record at a
      time once the budget bottoms out
- [x] 4.4 Park a single record refused for its size, advance past it, and say so
      on the customer's line
- [x] 4.5 Cover fairness with a test that fails if routes drain in label order

## 5. Report while the pass runs

- [x] 5.1 Print per-route delivered and still-queued counts after each cycle past
      the first, through the same allow-list filter as any activity line

## 6. Raise the ceiling and document it

- [x] 6.1 Raise the `batch` preset and lift a stale lower value at load
- [x] 6.4 Give an upload 60 seconds to answer, leaving the identity check at 20
- [x] 6.2 Update the shipped log glossary for the new delivery reasons
- [x] 6.3 `cargo fmt`, `cargo clippy --all-targets`, `cargo test`, and
      `cargo build --release`

## 7. Verify against the real queue

- [x] 7.1 Confirm the cursor counts the live queue correctly and that a second
      listing is cheaper than the first
- [x] 7.2 Run a live pass against the customer endpoints and read back what the
      servers answer: no size refusal appeared, and the stall was the request
      timeout being passed by an oversized body
- [x] 7.4 Confirm no record is skipped or sent twice by comparing every cursor
      against the records physically left in its file

## 8. Keep live capture ahead of backlog

- [x] 8.1 Add durable live queue files and cursors per route, sum both pending
      counts, and read live before backlog without changing FIFO inside either
- [x] 8.2 Protect spool operations shared by the capture and delivery threads,
      without holding the lock across a network request
- [x] 8.3 Refresh a legacy queue's label and credential path from a discovered
      route with the same identity
- [x] 8.4 Cover live priority, restart persistence, combined pending counts, and
      metadata refresh in spool tests

## 9. Separate capture from delivery

- [x] 9.1 Run delivery on an independent worker that wakes after an append and
      continues retrying without blocking the filesystem watcher
- [x] 9.2 Read only changed JSONL paths for filesystem events, while startup and
      periodic reconciliation retain full scans and Devin polling
- [x] 9.3 Cap an upload at 200 records and honor a valid `Retry-After` value on
      429 or 5xx before reducing the batch
- [x] 9.4 Cover targeted capture, the server record cap, worker wakeup, and
      backpressure delay behavior in tests

## 10. Verify and release

- [x] 10.1 `cargo fmt`, `cargo clippy --all-targets`, `cargo test`,
      `cargo build --release --locked`, and `./dist/smoke-install.sh`
- [x] 10.2 Stop the local observer, install the release build on a new inode,
      start it paused, and confirm `kingston` displays as `flowstate-logistics`
      without changing the combined pending count
- [ ] 10.3 Ship the release and reinstall, per AGENTS.md

## 11. Close security review findings

- [x] 11.1 Resolve redirects with parsed URLs and require the same scheme, host,
      and effective port on every replay
- [x] 11.2 Persist immutable queue authorization provenance and limit metadata
      refresh and credential fallback to the same repository family
- [x] 11.3 Retain nested-repository collision detection through a Cursor
      slug-guided filesystem walk
- [ ] 11.4 Run the full release gates and confirm the Vercel security review is
      clean
