# khotan-observer log lines

This file ships inside the binary. Run `khotan-observer docs` to print it.
Install also writes a copy to `~/.local/share/khotan-observer/help.md`.

Nothing leaves this machine unless the chat maps to a git repo on the allow
list, and that repo has a complete `env.khotan.local` or `.env.khotan.local`.
A destination file is complete with `KHOTAN_API_URL` and `KHOTAN_API_KEY`.
`KHOTAN_ORG_ID` is optional: the organization is otherwise read from the key at
send time. Declaring it keeps the stronger check that a key pasted into the
wrong repository is caught on the first upload rather than after it resolves.

Deliveries print in green. Warnings print in orange. Errors print in red.

Each record names its root chat as `thread_id` and marks `agent_role` as
`root` or `subagent`. `seq` is the byte offset of that line in the source file.
For Devin, `seq` is the message's `node_id` in `sessions.db`. A subagent also
names its parent as `parent_session_id`, for Claude Code and Codex alike.

Each record carries the session's `branch`, `commit`, and `remote` when the
transcript or the checkout's `.git` folder records them, and the `harness` that
started it, such as `t3-code`, `conductor`, `claude-code-cli`, or `codex-cli`.
Remotes lose any user name and token before they leave the machine.

A chat that has nowhere to go yet is **held**, not dropped. Its transcript
stays where the agent wrote it, and the observer does not move past it. Allow
the repo or add its env file later, and the held lines are sent then. To give
up on them on purpose, run `khotan-observer discard-held --yes`.

Default `run` and `run-once` print only repositories on the allow list.
Their captures, uploads, and failures still print. Skip lines for other
folders stay off. To print every skip line, run `khotan-observer run --all-logs`.

## Activity lines

Each workspace prints on its own line. The name in parentheses is the
transcript source: `cursor`, `claude`, `codex`, or `devin`. Counts on that line
belong to that folder and source only.

`usi (cursor)   held 48 KB   queued 200   (Held: repo is not on the allow list)`

`usi` is the folder name. 48 KB of its Cursor chats wait in their transcripts
until you allow it. The 200 queued lines are leftovers from when that folder
was allowed. A held folder prints once, and again only when its chats grow.

`dev-serve-robotics   queued 188   (Host is up in DNS, port is closed)`

The endpoint did not accept those 188 lines. They stay on disk.

`captured N` means new transcript lines were written to the local queue.

`uploaded N` means those lines were sent to the customer endpoint.

`held N KB` means that much transcript waits for a route. Nothing was lost.

`skipped N` means lines were not sent.

`queued N` means lines wait on disk because the endpoint did not accept them.

`+N more   held M KB` means more held folders were folded off this pass.

`idle (No new lines this pass · N files)` means the watcher is up and quiet.

## Startup warns (orange)

`No Cursor, Claude, Codex, or Devin folders`

None of the transcript roots exist on this machine.

## Status lines

`mode     : paused`

The LaunchAgent may still be loaded, but it does not scan, advance offsets, or
upload until `khotan-observer resume` clears the persisted pause.

`throttle : gentle`

The current resource profile. `gentle` is the everyday default; `balanced`
does more catch-up work; `fast` is for an intentional backfill while the
machine is otherwise idle.

`dead hooks   : run khotan-observer repair-hooks`

An agent settings file still has hooks that call the retired Bun recorder,
whose executable is gone. Each one fails and makes the agent warn around tool
calls. `khotan-observer repair-hooks` removes only those entries.

## Startup alerts (red)

`ALERT  Newer observer v0.1.17 is out (this binary is 0.1.16)`

GitHub Releases has a newer tagged build than this binary. Capture still
runs. The line prints as a bright-red bar so it cannot hide in skip noise.
Reinstall to pick up the new binary.

## Hold reasons (orange)

A held chat is sent as soon as its reason goes away. `status` totals them under
`held chats`. Before v0.1.31 these chats were skipped and lost.

`empty-window (cursor)   held 3 KB   (Held: chat has no project folder)`

The chat is not tied to a checkout. Cursor names that window `empty-window`.
It is sent if the folder later becomes a repository with a destination.

`podium-mirror (cursor)   held 40 KB   (Held: repo is not on the allow list)`

The folder exists. You did not select it in `configure`.

`podium-automation (claude)   held 8 KB   (Held: repo has no env.khotan.local)`

The repository has no destination file. Add one, and its chats still on disk
are sent on the next scan.

`podium-automation (claude)   held 8 KB   (Held: dest file missing fields or conflicts)`

The dest file is missing fields, or `env.khotan.local` and `.env.khotan.local`
disagree. Fix the file and the held lines go out.

`empty-window (cursor)   held 4 KB   (Held: same encoded path matches two checkouts)`

Two checkouts encode to the same chat folder name. The observer does not guess.

Older builds printed these as `skipped`. The glossary keeps their old words so
an old log still reads: `Chat has no project folder`, `Repo is real, but not on
the allow list`, `Repo found, dest file missing fields or conflicts`, and
`Same encoded path matches two checkouts`. One old example:
`usi (cursor)   skipped 432   (Repo is real, but not on the allow list)`.

## Long lines

A transcript line longer than 128 KB is redacted whole and sent in ordered
parts of at most 128 KB, each with `line_part`. The server joins them into one
event. `status` counts these as `split lines`. Only a line longer than 8 MB is
cut to 128 KB and sent with `line_truncated` and its full size in
`line_bytes`. A secret the cut splits is redacted, not sent in part. `status`
counts these as `cut lines`. No line of any size stops a file from moving on.

## Health reports

Every 15 minutes, and even when nothing is queued, the observer sends each
allowed organization a health report: device, version, owner, last capture,
last delivery, pending count, held totals, cut lines, and quarantine count per
source. It carries numbers and tool names only: no chat text, no file paths, no
repository names, and no keys. Khotan marks a device stale after 48 hours of
silence. `status` shows `last report`, and any error from the last attempt.

`podium-automation · health report not sent · heartbeat 404`

That Khotan server does not take health reports yet. Capture is unaffected.

## Custom agent folders

Claude Code and Codex can run from a custom folder (`CLAUDE_CONFIG_DIR`,
`CODEX_HOME`). The observer watches any `~/.claude-*` or `~/.codex-*` folder
that holds transcripts. `configure` and `start` also record the two variables
from your shell in `config.toml`, because the LaunchAgent cannot see them.
Restart the observer after you add a folder.

## Delivery problems

`podium-automation (Host is up in DNS, port is closed)` — orange. Retry later.

`podium-automation (No answer in time)` — orange. Retry later.

`podium-automation (DNS failed)` — orange. Retry later.

`podium-automation (Server error or rate limit · ingest 503 · upstream timeout)`
— orange. Retry later. Delivery lines carry the HTTP status and the first words
of the server's own answer, so a refusal names its cause.

`podium-automation (Key or request refused · ingest 401 · invalid key · queue
keeps the lines)` — red.

`podium-automation (One record was too big to send · ingest 413 · Body exceeded
1mb limit)` — orange. Batches shrink themselves when a server refuses their
size. A single line no batch size can carry moves to `quarantine/` so the rest
of the queue keeps going. `status` counts these as `quarantined`, and every
health report carries the count, so a parked record never goes unseen.

`podium-automation (Key resolves to a different org than this queue is bound to)`
— red. The endpoint reported a different organization than the one declared in
the destination file, or the one already pinned to this queue. The lines stay
queued rather than going to the wrong organization.

`podium-automation (Dest file gone and no repo with the same key was found)` —
red. The file this queue was pinned to no longer produces a key, and no other
allowed repository on the machine carries the same origin and key to deliver
through instead.

`podium-automation (The /api/v1/me body was not usable)` — red.

`podium-automation (A queued file is unreadable)` — red.

`podium-automation (Send worked, local delete failed)` — red.

`podium-automation (Disk write to the spool failed)` — red.

`observer (Progress file did not write)` — red.

## Commands

```
khotan-observer configure
khotan-observer start
khotan-observer control
khotan-observer pause
khotan-observer resume
khotan-observer throttle gentle
khotan-observer update
khotan-observer docs
khotan-observer status
```

The control dashboard uses `p` to pause/resume, `r` to resume/start, `s` to
stop, `e` to edit included Khotan-identified workspaces, `1`/`2`/`3` for
gentle/balanced/fast, and `q` to close only the dashboard. Pause and stop keep
all offsets and queued records. The workspace editor uses the same validated
checkbox list as `configure`; Escape cancels without changing the allowlist.

The delivery count is records waiting to upload, not a lifetime capture total.
The observer usually captures and uploads in the same pass, so `caught up` and
zero waiting records mean the durable delivery queue is empty and healthy.
