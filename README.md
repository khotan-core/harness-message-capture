# khotan-observer

Tiny macOS background agent that captures local AI coding-agent transcripts
(Cursor, Claude Code, Codex, Devin CLI) and ships redacted lines to the Khotan organization
pinned by each customer repository.

Designed to feel barely there: a single ~2 MB Rust binary, event-driven file
watching, durable local spool, and a LaunchAgent that starts at login.

## Install (one line)

```bash
curl -fsSL https://raw.githubusercontent.com/khotan-core/harness-message-capture/main/dist/install.sh | bash
```

This downloads the matching macOS binary from [GitHub Releases](https://github.com/khotan-core/harness-message-capture/releases/latest),
verifies its SHA-256 checksum, and installs it to `~/.local/bin/khotan-observer`.
After that, `khotan-observer update` is the upgrade path.

Pin a version:

```bash
KHOTAN_OBSERVER_VERSION=v0.1.0 \
  curl -fsSL https://raw.githubusercontent.com/khotan-core/harness-message-capture/main/dist/install.sh | bash
```

## Update

```bash
khotan-observer update
khotan-observer update --version v0.1.21
```

That downloads `releases/latest` (or the pinned tag), checks the SHA-256,
replaces `~/.local/bin/khotan-observer` on a new inode, and restarts a
running LaunchAgent. `install` is the same command. A foreground `run` from
v0.1.31 on sees the new binary within one poll and restarts itself in the same
terminal. An older foreground `run` keeps the old build until you press Ctrl-C
and start it again.

## Choose repositories and run

The installer writes `~/.config/harness-message-capture/config.toml` with
laptop-friendly runtime defaults. Choose which repositories may upload and,
when needed, select a resource profile. A log glossary ships in the binary. Run
`khotan-observer docs`, or open `~/.local/share/khotan-observer/help.md`.

```bash
# Checkbox list of every repository that has a destination file.
# Arrows move, space toggles, type to filter, enter saves, esc cancels.
khotan-observer configure

# Same choice without a prompt, for scripts and machines with no terminal.
# --allow-repo replaces the whole list.
khotan-observer configure --allow-repo podium-automation --allow-repo chief-nutrition

# Adjust the list without retyping it: --add-repo and --remove-repo keep the rest.
khotan-observer configure --add-repo dev-serve-robotics --remove-repo old-checkout

# Foreground — live log of allowed repos. Ctrl-C stops and returns to the shell.
khotan-observer run
khotan-observer run --all-logs   # include skip lines for other repos

# Or run as a persistent background LaunchAgent:
khotan-observer start
khotan-observer control   # animated dashboard, controls, and workspace editor
khotan-observer pause     # stay loaded, but do no capture or upload work
khotan-observer resume    # clear pause and start the LaunchAgent if needed
khotan-observer throttle gentle   # gentle (default), balanced, or fast
khotan-observer logs      # follow background activity
khotan-observer status
khotan-observer docs      # what status and log lines mean
khotan-observer stop
khotan-observer uninstall
khotan-observer clear-queue --yes  # permanently discard unsent records
khotan-observer discard-held --yes # never send chats held for repos with no route
khotan-observer repair-hooks       # remove hooks that call the retired Bun recorder

# Local proof sink (optional): receive into a directory, then inspect.
khotan-observer receive --token qa-token
khotan-observer read --tool cursor --limit 20
```

Only one observer can run at a time. If a background LaunchAgent is loaded,
then `run` stops it first. Ctrl-C then exits the observer and returns you
to the shell. You do not need `khotan-observer stop` after a foreground
session. `start` still uses `stop` because that process is not attached to
a terminal. The process lock is released automatically if the process exits
or crashes.

`clear-queue --yes` only discards records waiting in the local delivery queue.
It does not delete the original AI-tool transcripts or reset their offsets.
`discard-held --yes` moves held transcripts' offsets to their end, so chats now
waiting for a route are never sent. It does not delete the transcripts either.

## Background control and throttling

Use `khotan-observer control` for the normal always-on workflow. It is a branded,
animated terminal dashboard that shows whether the service is active, paused,
or stopped; the selected throttle; the latest observer activity; tracked
transcript totals; records waiting to upload; and the included customer
workspaces. An empty delivery queue is shown as **caught up**: capture and
upload normally happen in the same pass, so zero is the healthy steady state.
Its keys are:

| Key | Action |
| --- | --- |
| `p` | Pause or resume capture and upload |
| `r` | Resume and start the background observer if it is stopped |
| `s` | Stop and unload the LaunchAgent |
| `e` | Edit included Khotan-identified workspaces |
| `1` | Use `gentle` |
| `2` | Use `balanced` |
| `3` | Use `fast` |
| `q` | Close only the dashboard; the observer keeps its current state |

Pause and stop preserve source offsets and every queued record. Paused state
also survives a restart, so a LaunchAgent cannot unexpectedly resume a large
backlog. The same controls are scriptable with `pause`, `resume`, `stop`, and
`throttle <profile>`.

The workspace editor is the same validated checkbox picker used by
`khotan-observer configure`. It lists repositories with a usable
`env.khotan.local`, keeps the current selections checked, and atomically applies
changes to a running observer. Press Escape to cancel without changing the
allowlist.

| Profile | Intended use | Scan/read behavior | Upload behavior |
| --- | --- | --- | --- |
| `gentle` | Everyday laptop use; default | At most once a minute, 256 KiB per file | One customer at a time, 256 KiB requests, 10-second drain |
| `balanced` | Moderate catch-up | At most every 15 seconds, 1 MiB per file | Two customers at a time, 512 KiB requests, 30-second drain |
| `fast` | Deliberate backfill while idle | Event-driven, 4 MiB per file | All customers, 900 KiB requests, two-minute drain |

Changing profiles never drops or rewinds work. A constrained profile simply
continues the same durable backlog over more passes.

Running in the foreground shows what it's doing:

```
  khotan-observer  0.1.31

    Sources    claude, codex, cursor
    Allow      podium-automation, chief-nutrition · 2 ready

  ✓ Watching in 3ms  · Ctrl-C to stop

  15:53:05   harness-message-capture (cursor)   captured 12   uploaded 12
  15:58:05   idle (No new lines this pass · 3,952 files)
```

If GitHub has a newer tagged release, `run` prints a bright-red `ALERT`
after the banner. Capture still starts.

Default `run` prints only repositories on the allow list. Failures for those
repos still print. Skip lines for other folders stay off unless you pass
`--all-logs`.

Each allowed workspace prints on its own line. The name in parentheses is
the transcript source. Counts on that line belong to that folder and source
only:

```
  16:30:09   harness-message-capture (cursor)   captured 10   uploaded 10
  16:30:09   khotan (claude)   captured 3   uploaded 3
```

If a customer endpoint is unreachable, nothing is lost. That customer's
records stay in its local queue. Other customers keep draining:

```
  15:52:47   podium-automation (cursor)   captured 5   queued 531   (Host is up in DNS, port is closed)
```

Background mode writes the same log to
`~/Library/Logs/khotan-observer.log`; `khotan-observer logs` tails it.

## What it captures

Only directories that already exist on the machine are watched:

| Tool        | Path                          |
|-------------|-------------------------------|
| Cursor      | `~/.cursor/projects/**/*.jsonl` |
| Claude Code | `~/.claude/projects/**/*.jsonl`, `~/.claude-*/projects`, `$CLAUDE_CONFIG_DIR/projects` |
| Codex       | `~/.codex/sessions/**/*.jsonl`, `~/.codex-*/sessions`, `$CODEX_HOME/sessions` |
| Devin CLI   | `~/.local/share/devin/cli/sessions.db` |

The LaunchAgent does not inherit your shell's environment, so `configure` and
`start` record `CLAUDE_CONFIG_DIR` and `CODEX_HOME` in `config.toml` as
`claude_config_dirs` and `codex_homes`. Restart the observer after adding one.

### Capture matrix

Each record carries the session's `branch`, `commit`, and `remote` (without
credentials), the `harness` that started it, and for a subagent its
`parent_session_id`. The test
`every_harness_arrives_with_git_context_lineage_and_a_heartbeat` in
`src/main.rs` drives the captured rows end to end: transcript, spool, upload,
and heartbeat, against a local server.

| Harness | Provider | Captured | Branch | Commit | Harness name | Subagents linked | Checked by |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Claude Code in T3 Code | Anthropic | Yes | Every line (`gitBranch`) | From the checkout, on the same branch | `t3-code` | Yes, from `subagents/` | End-to-end test |
| Claude Code CLI | Anthropic | Yes | Every line | From the checkout | `claude-code-cli` | Yes | Unit tests |
| Claude Code in VS Code | Anthropic | Yes | Every line | From the checkout | `claude-code-vscode` | Yes | Unit tests |
| Conductor (Claude Agent SDK) | Anthropic | Yes | Every line | From the checkout | `conductor`, from the workspace path | Yes | Unit tests |
| Codex CLI | OpenAI | Yes | `session_meta.git` | `session_meta.git` | `codex-cli` | Yes, `thread_spawn.parent_thread_id` | End-to-end test |
| Codex in T3 Code or VS Code | OpenAI | Yes | `session_meta.git` | `session_meta.git` | `t3-code`, `codex-vscode` | Yes | Unit tests |
| Cursor agent | Cursor | Yes | From the checkout | From the checkout | `cursor` | Partly: Cursor records no parent | End-to-end test |
| Devin CLI | Cognition | Yes | From the working folder | From the working folder | `devin-cli` | No subagents | Unit tests |
| Custom `CLAUDE_CONFIG_DIR` or `CODEX_HOME` | Anthropic, OpenAI | Yes, once recorded or named `~/.claude-*` / `~/.codex-*` | As above | As above | As above | Yes | Unit tests |
| Cursor chat (non-agent) and Cursor tab | Cursor | No: kept in SQLite, not JSONL | — | — | — | — | — |
| Claude Desktop, ChatGPT app, web chats | Any | No: not on disk as transcripts | — | — | — | — | — |
| Codex archived sessions (`~/.codex/archived_sessions`) | OpenAI | No: only live `sessions/` | — | — | — | — | — |

"Unit tests" means the harness name, git context, and lineage rules for that
row are tested in `src/context.rs` and `src/capture.rs`, but no recorded
transcript from that harness runs through the whole pipeline yet.

"From the checkout" means the observer reads the session folder's `.git`
directly (`HEAD`, refs, `packed-refs`, linked worktrees). It never runs `git`.

### Held chats

A chat with nowhere to go is held, never dropped: the repo is off the allow
list, it has no destination file, the file is incomplete, the chat has no
project folder, or two checkouts encode the same. The observer leaves the
transcript's offset where it is and reads nothing from it. When the reason goes
away, the next scan sends everything still on disk. `status` totals held chats
by reason; `discard-held --yes` gives up on them on purpose. A harness can still
delete its own transcripts (Claude Code's `cleanupPeriodDays`), and then a held
chat is gone with it.

### Long lines

A line longer than 128 KB is redacted whole, then sent in ordered parts of at
most 128 KB. Each part carries `line_part` with the SHA-256 of the whole
redacted line, its index, and the part count. The server joins the parts into
one event. Only a line longer than 8 MB is cut to 128 KB and sent with
`line_truncated: true` and its original `line_bytes`. A secret the cut splits
is redacted, not sent in part. A line longer than the per-pass read budget is
read to its end in 1 MB steps, so no line stops its file.

### Health reports

Every 15 minutes, and even when every queue is empty, the observer posts a
health report to `POST /api/v1/observer/heartbeat` on each allowed
organization. It carries the device id, computer name, login, version, whether
the LaunchAgent is loaded, last capture and delivery times, pending count, and
per-source counts of tracked, captured, held (by reason), cut, and quarantined
records. It carries no transcript text, paths, repository names, or keys.
Khotan lists devices under **Data → Implementation → Observers** and marks one
stale after 48 hours without a report.

Devin CLI keeps every session in one SQLite database. Its
`transcripts/*.json` files exist only for sessions run with `--export`, so the
observer reads the database instead, read-only, through the system
`/usr/bin/sqlite3`. One record is one message on the session's main chain:
a prompt, a reply, a tool call, or a tool result. System context and Devin's
draft copies are left out, and a message Devin copies onto a resumed chain
is sent once. The folder is polled every `poll_secs`, not watched, because a
read touches the database's `-shm` file.

The observer needs no agent hooks. The retired Bun recorder installed hooks
in `~/.claude/settings.json` and `~/.cursor/hooks.json` that call
`.../Khotan/Agent Message Capture/.../agent-message-capture`. Once that file
is gone, Claude Code, Cursor, and Devin (which imports Claude hooks) warn on
every tool call. The installer runs `khotan-observer repair-hooks` after it
checks the new binary runs. That command removes only those dead entries,
keeps every other hook and setting, and backs up each file it changes.
`status` lists any that remain.

Every newly appended JSONL line is redacted client-side (API keys, tokens,
connection strings, common `password=` / `api_key=` assignments) before it is
spooled and uploaded. The client stays dumb: it ships redacted raw lines; the
server can parse per-tool semantics later.

Only workspaces that resolve to a complete repo-local destination are captured.
A destination is complete with two values — an origin and a key:

```dotenv
KHOTAN_API_URL='https://customer.example'
KHOTAN_API_KEY='organization-scoped-key'
# KHOTAN_ORG_ID='expected-organization-id'   # optional, see below
```

The observer checks `GET /api/v1/me` before delivery and takes the key's
organization from that call, stamping it on every batch and pinning it to the
queue the first time it resolves. Once pinned — or when `KHOTAN_ORG_ID` is
declared — a later disagreement blocks the route rather than delivering to the
wrong organization. Declaring `KHOTAN_ORG_ID` is optional but keeps the stronger
guarantee: a key pasted into the wrong repository is caught on the first upload,
before any organization is pinned. API keys are read at send time; they are
never copied into message records, queue metadata, or logs — a queue records
only a non-reversible fingerprint of its key. Chats from repositories without a
valid destination are held, so adding a destination later uploads the chats
still on disk.

To choose which repositories upload, run `configure` and tick them in the list,
or edit `allow_repos` in `~/.config/harness-message-capture/config.toml`. From
a script, `--allow-repo` replaces the whole list, while `--add-repo` and
`--remove-repo` change it one entry at a time and leave the rest alone. The
list shows only repositories that already have a destination file, because no
other repository can upload. A repository you allowed earlier stays on the list
even after its destination file goes away, so saving never drops an entry
silently. Each entry must be the exact folder name. `podium-automation` does not match
`podium-automation-mirror`. An empty list sends nothing. The next scan reads
the file; you do not need to restart.

`status` lists the working customer routes, then any allowed repository whose
destination file cannot upload — with the reason, so a half-filled file is not
mistaken for one that was never set up — and flags allow-list entries that match
no repository with a destination file.

```toml
allow_repos = [
  "podium-automation",
  "chief-nutrition",
  "dev-serve-robotics",
]
```

Records already queued for a repo that is no longer allowed stay on disk until
`khotan-observer clear-queue --yes`. The observer does not keep retrying them.

## Local inbox reader

The bundled receiver remains useful for inspecting the legacy batch shape:

1. Start the local receiver (writes authenticated batches to a directory):

   ```bash
   khotan-observer receive --bind 127.0.0.1:8787 --token qa-token
   ```

   Default inbox: `~/.local/state/harness-message-capture/inbox/`
   Layout: `{device_id}/{tool}/{project}/{thread_id}/{session_id}.ndjson`

2. Inspect records already written to the inbox:

   ```bash
   khotan-observer read --tool cursor --limit 20
   khotan-observer read --thread 76a56200-c845-4f62-b741-ca6237573ade
   khotan-observer read --raw --limit 5
   ```

`read` renders recognizable user/assistant text when the line shape is known
(Cursor-style, and similar Claude `type` envelopes). Unrecognized harness
events are shown as preserved redacted raw JSONL with provenance — nothing is
dropped just because the local reader can't parse it yet.

Tip: to avoid uploading historical transcripts on first run, baseline offsets
to the current end of every `*.jsonl` under the source roots before the first
`run` / `run-once`.

### Throwaway Python receiver (optional)

If you only need to dump POSTs without using `receive`/`read`:

```bash
python3 - <<'PY'
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
class H(BaseHTTPRequestHandler):
    def do_POST(self):
        n = int(self.headers.get("Content-Length", 0))
        body = self.rfile.read(n)
        print(body.decode()[:2000])
        open("/tmp/khotan-observer-received.ndjson", "ab").write(body + b"\n")
        self.send_response(204); self.end_headers()
    def log_message(self, *a): pass
HTTPServer(("127.0.0.1", 8787), H).serve_forever()
PY
```

## Build from source

```bash
cargo build --release
./target/release/khotan-observer status
```

## Release

Push a version tag (or run the **Release** workflow manually):

```bash
git tag v0.1.0
git push origin v0.1.0
```

GitHub Actions builds `aarch64-apple-darwin` and `x86_64-apple-darwin`, then
publishes both binaries plus `.sha256` sidecars to a GitHub Release. The
installer always targets `releases/latest` unless `KHOTAN_OBSERVER_VERSION` is set.

## Privacy & consent

This tool is intended for consented employee installs. Nothing is uploaded for
a workspace unless its repository contains a complete Khotan destination whose
key the endpoint verifies before delivery, and the workspace matches
`allow_repos` in the machine config. An empty allow list sends nothing. Secrets
are scrubbed on-device before leaving the machine; see `src/redact.rs` for the
pattern list. A held chat is not copied anywhere: the observer only remembers
where it stopped reading. Health reports carry counts and timestamps, never
transcript text.
