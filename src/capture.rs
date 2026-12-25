use crate::config::state_dir;
use crate::context::{self, SessionContext};
use crate::destination::{self, RouteRef};
use crate::devin;
use crate::record::{now_ms, LinePart, Record, SCHEMA};
use crate::redact;
use crate::sources::Source;
use crate::workspace::WorkspaceIndex;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

#[cfg(test)]
const TEST_MAX_READ_PER_FILE: u64 = 4 * 1024 * 1024;

/// Longest line sent in one record. A longer line goes in ordered parts of at
/// most this many bytes, so each record fits the smallest upload budget
/// (256 KiB) after JSON escaping, and never parks in quarantine.
pub const MAX_LINE_BYTES: usize = 128 * 1024;

/// Longest redacted line sent in parts. Matches the server's
/// `MAX_RAW_LINE_BYTES`. A longer line is cut to `MAX_LINE_BYTES` and marked
/// `line_truncated`.
pub const MAX_PARTED_LINE_BYTES: usize = 8 * 1024 * 1024;

/// Chunk size when reading on to the end of a line longer than the read budget.
const LONG_LINE_CHUNK: usize = 1024 * 1024;

/// Why a transcript is waiting instead of being sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldReason {
    NotAllowed,
    NoDestination,
    BadDestination,
    AmbiguousCheckout,
    NoProject,
}

impl HoldReason {
    pub const ALL: [HoldReason; 5] = [
        HoldReason::NotAllowed,
        HoldReason::NoDestination,
        HoldReason::BadDestination,
        HoldReason::AmbiguousCheckout,
        HoldReason::NoProject,
    ];

    pub fn key(self) -> &'static str {
        match self {
            HoldReason::NotAllowed => "not_allowed",
            HoldReason::NoDestination => "no_destination",
            HoldReason::BadDestination => "bad_destination",
            HoldReason::AmbiguousCheckout => "ambiguous_checkout",
            HoldReason::NoProject => "no_project",
        }
    }

    pub fn means(self) -> &'static str {
        match self {
            HoldReason::NotAllowed => "Held: repo is not on the allow list",
            HoldReason::NoDestination => "Held: repo has no env.khotan.local",
            HoldReason::BadDestination => "Held: dest file missing fields or conflicts",
            HoldReason::AmbiguousCheckout => "Held: same encoded path matches two checkouts",
            HoldReason::NoProject => "Held: chat has no project folder",
        }
    }
}

/// A transcript with bytes the observer read past nothing yet, because it has
/// nowhere to send them. It is read from its offset once it routes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldFile {
    pub tool: String,
    pub reason: HoldReason,
    pub label: String,
    pub since_ms: u128,
    /// File length when last reported. A pass reports a held file only when it grew.
    pub seen_len: u64,
    /// Bytes waiting: file length minus the delivered offset.
    pub bytes: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct FileState {
    #[serde(default)]
    contexts: HashMap<String, SessionContext>,
    #[serde(default)]
    held: HashMap<String, HeldFile>,
}

/// Persistent per-file byte offsets so restarts resume instead of re-sending,
/// plus each file's session context and hold state.
pub struct Offsets {
    map: HashMap<String, u64>,
    path: PathBuf,
    files: FileState,
    files_path: PathBuf,
}

impl Offsets {
    pub fn load() -> Offsets {
        Offsets::load_at(&state_dir())
    }

    pub fn load_at(dir: &Path) -> Offsets {
        let path = dir.join("offsets.json");
        let map = fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<HashMap<String, u64>>(&s).ok())
            .unwrap_or_default();
        let files_path = dir.join("files.json");
        let files = fs::read_to_string(&files_path)
            .ok()
            .and_then(|s| serde_json::from_str::<FileState>(&s).ok())
            .unwrap_or_default();
        Offsets {
            map,
            path,
            files,
            files_path,
        }
    }

    pub fn save(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        write_atomic(&self.path, &serde_json::to_string(&self.map)?)?;
        write_atomic(&self.files_path, &serde_json::to_string(&self.files)?)?;
        Ok(())
    }

    pub fn get(&self, key: &str) -> u64 {
        *self.map.get(key).unwrap_or(&0)
    }

    pub fn set(&mut self, key: String, val: u64) {
        self.map.insert(key, val);
    }

    /// Tracked transcript files. A Devin session counts as one.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Fresh progress state stored in `dir`, ignoring anything already there.
    #[cfg(test)]
    pub fn empty_at(dir: &Path) -> Offsets {
        Offsets {
            map: HashMap::new(),
            path: dir.join("offsets.json"),
            files: FileState::default(),
            files_path: dir.join("files.json"),
        }
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.map.keys()
    }

    pub fn context(&self, key: &str) -> Option<&SessionContext> {
        self.files.contexts.get(key)
    }

    pub fn held(&self) -> &HashMap<String, HeldFile> {
        &self.files.held
    }

    /// Record a file's progress once its records are queued, or once it is
    /// deliberately advanced past (a Devin session with only system context).
    pub fn commit(&mut self, file: &CapturedFile) {
        self.set(file.offset_key.clone(), file.next_offset);
        self.files.held.remove(&file.offset_key);
        if let Some(context) = &file.context {
            self.files
                .contexts
                .insert(file.offset_key.clone(), context.clone());
        }
    }

    /// Remember a file that has nowhere to go. Its offset does not move. True
    /// when the pass should report it: it is new to the hold, or it grew.
    pub fn hold(&mut self, file: &CapturedFile) -> bool {
        let Some(hold) = &file.hold else {
            return false;
        };
        let since_ms = self
            .files
            .held
            .get(&file.offset_key)
            .filter(|held| held.reason == hold.reason)
            .map(|held| held.since_ms)
            .unwrap_or_else(now_ms);
        let previous = self.files.held.insert(
            file.offset_key.clone(),
            HeldFile {
                tool: file.tool.to_string(),
                reason: hold.reason,
                label: hold.label.clone(),
                since_ms,
                seen_len: hold.file_len,
                bytes: hold.bytes,
            },
        );
        previous.is_none_or(|previous| {
            previous.seen_len != hold.file_len || previous.reason != hold.reason
        })
    }

    /// Give up on held files deliberately: move their offsets to the end so
    /// their waiting bytes are never sent. Returns how many files and bytes.
    pub fn discard_held(&mut self) -> (usize, u64) {
        let held = std::mem::take(&mut self.files.held);
        let mut bytes = 0;
        for (key, file) in &held {
            // Read where the transcript ends now: lines written since the
            // last scan belong to the chat being dropped.
            let end = current_end(key).unwrap_or(file.seen_len).max(self.get(key));
            bytes += end.saturating_sub(self.get(key));
            self.set(key.clone(), end);
        }
        (held.len(), bytes)
    }

    /// Forget held files whose transcript is gone. Devin keys end `#<session>`.
    pub fn prune_held(&mut self) -> usize {
        let before = self.files.held.len();
        self.files.held.retain(|key, _| {
            let path = key.split_once(".db#").map(|(db, _)| format!("{db}.db"));
            Path::new(path.as_deref().unwrap_or(key)).exists()
        });
        before - self.files.held.len()
    }
}

fn write_atomic(path: &Path, contents: &str) -> Result<()> {
    let staged = path.with_extension("json.new");
    fs::write(&staged, contents)?;
    fs::rename(&staged, path)?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteWarning {
    pub label: String,
    pub tool: String,
    pub means: String,
}

impl RouteWarning {
    fn new(
        label: impl Into<String>,
        tool: impl Into<String>,
        means: impl Into<String>,
    ) -> RouteWarning {
        RouteWarning {
            label: label.into(),
            tool: tool.into(),
            means: means.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hold {
    pub reason: HoldReason,
    pub label: String,
    /// Bytes (or Devin nodes) past the delivered offset.
    pub bytes: u64,
    /// File length when this pass looked, for change detection.
    pub file_len: u64,
}

#[derive(Debug)]
pub struct CapturedFile {
    pub tool: &'static str,
    pub route: Option<RouteRef>,
    pub records: Vec<Record>,
    pub offset_key: String,
    /// The next byte to read for JSONL, or the next `node_id` for a Devin
    /// session, whose key is `<sessions.db path>#<session id>`.
    pub next_offset: u64,
    pub route_warning: Option<RouteWarning>,
    /// Set when the file has nowhere to go. Its offset must not move.
    pub hold: Option<Hold>,
    /// True only when the caller may advance without a route: a Devin session
    /// that so far holds nothing but system context.
    pub advance_unrouted: bool,
    /// Session context after this read, saved with the offset.
    pub context: Option<SessionContext>,
    /// Lines cut to `MAX_LINE_BYTES`.
    pub truncated: usize,
    /// Lines sent in parts.
    pub split: usize,
}

/// Read newly-appended complete lines without mutating offsets. The caller
/// commits each returned offset only after the records are durably queued. A
/// file with no valid customer destination is held, never advanced.
#[cfg(test)]
pub fn collect_new(
    sources: &[Source],
    offsets: &Offsets,
    workspaces: &WorkspaceIndex,
    allow_repos: &[String],
) -> Vec<CapturedFile> {
    collect_new_bounded(
        sources,
        offsets,
        workspaces,
        allow_repos,
        TEST_MAX_READ_PER_FILE,
    )
}

pub fn collect_new_bounded(
    sources: &[Source],
    offsets: &Offsets,
    workspaces: &WorkspaceIndex,
    allow_repos: &[String],
    max_read_per_file: u64,
) -> Vec<CapturedFile> {
    let mut captured = Vec::new();
    for src in sources {
        for file in src.files() {
            if src.tool == "devin" {
                captured.extend(read_devin_db(src, &file, offsets, allow_repos));
                continue;
            }
            match read_file(
                src,
                &file,
                offsets,
                workspaces,
                allow_repos,
                max_read_per_file,
            ) {
                Ok(Some(result)) => captured.push(result),
                Ok(None) | Err(_) => continue,
            }
        }
    }
    captured
}

/// Read only files named by a coalesced filesystem event burst. Devin stays on
/// the periodic full scan because reading its database changes its own files.
pub fn collect_changed_bounded(
    sources: &[Source],
    changed_paths: &[PathBuf],
    offsets: &Offsets,
    workspaces: &WorkspaceIndex,
    allow_repos: &[String],
    max_read_per_file: u64,
) -> Vec<CapturedFile> {
    let mut captured = Vec::new();
    for src in sources {
        for file in src.changed_files(changed_paths) {
            match read_file(
                src,
                &file,
                offsets,
                workspaces,
                allow_repos,
                max_read_per_file,
            ) {
                Ok(Some(result)) => captured.push(result),
                Ok(None) | Err(_) => continue,
            }
        }
    }
    captured
}

struct Routing {
    route: Option<RouteRef>,
    warning: Option<RouteWarning>,
    hold: Option<(HoldReason, String)>,
}

/// Decide where a transcript's records go. Every source shares these rules.
/// Anything without a route is held: its offset stays, so adding the repo to
/// the allow list or adding its env file later delivers what is still on disk.
fn route_for(
    tool: &str,
    workspace_result: Result<Option<PathBuf>, &'static str>,
    project: &str,
    allow_repos: &[String],
) -> Routing {
    let held = |reason: HoldReason, label: String| Routing {
        route: None,
        warning: Some(RouteWarning::new(label.clone(), tool, reason.means())),
        hold: Some((reason, label)),
    };
    match workspace_result {
        Err(_) => held(HoldReason::AmbiguousCheckout, project.to_string()),
        Ok(Some(workspace)) if !destination::workspace_allowed(&workspace, allow_repos) => {
            let name = workspace
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| project.to_string());
            held(HoldReason::NotAllowed, name)
        }
        Ok(Some(workspace)) => match destination::resolve(&workspace) {
            Ok(Some(route)) => Routing {
                route: Some(route),
                warning: None,
                hold: None,
            },
            Ok(None) => held(HoldReason::NoDestination, project.to_string()),
            Err(_) => held(HoldReason::BadDestination, project.to_string()),
        },
        Ok(None) => held(HoldReason::NoProject, project.to_string()),
    }
}

/// One captured file per Devin session whose conversation moved past its
/// cursor. Each line is Devin's own `chat_message` JSON, and `seq` is the
/// `node_id`. A database that cannot be read now is tried again next pass.
fn read_devin_db(
    src: &Source,
    db: &Path,
    offsets: &Offsets,
    allow_repos: &[String],
) -> Vec<CapturedFile> {
    let Ok(sessions) = devin::sessions(db) else {
        return Vec::new();
    };
    let mut captured = Vec::new();
    for session in sessions {
        let key = format!("{}#{}", db.display(), session.id);
        let mut from = offsets.get(&key);
        if session.head + 1 == from {
            continue;
        }
        // Node ids only grow, so a head below the cursor means a rebuilt session.
        if session.head + 1 < from {
            from = 0;
        }
        let project = session
            .working_directory
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| src.tool.to_string());
        let routing = route_for(
            src.tool,
            Ok(session.working_directory.clone()),
            &project,
            allow_repos,
        );
        if let Some((reason, label)) = routing.hold {
            // Nowhere to send it yet: do not read, do not advance.
            captured.push(CapturedFile {
                tool: src.tool,
                route: None,
                records: Vec::new(),
                offset_key: key,
                next_offset: from,
                route_warning: routing.warning,
                hold: Some(Hold {
                    reason,
                    label,
                    bytes: session.head + 1 - from,
                    file_len: session.head + 1,
                }),
                advance_unrouted: false,
                context: None,
                truncated: 0,
                split: 0,
            });
            continue;
        }
        let Ok(nodes) = devin::chain_from(db, &session, from) else {
            continue;
        };
        let Some(next_offset) = nodes.last().map(|node| node.node_id + 1) else {
            // Only system context so far. Move the cursor without queueing.
            captured.push(CapturedFile {
                tool: src.tool,
                route: None,
                records: Vec::new(),
                offset_key: key,
                next_offset: session.head + 1,
                route_warning: None,
                hold: None,
                advance_unrouted: true,
                context: None,
                truncated: 0,
                split: 0,
            });
            continue;
        };
        let git = session
            .working_directory
            .as_deref()
            .map(context::git_info)
            .unwrap_or_default();
        let mut truncated = 0;
        let mut split = 0;
        let mut records = Vec::new();
        for node in nodes {
            let raw = node.message.as_bytes();
            let outs = scrub_parts(raw, raw.len() as u64);
            truncated += usize::from(outs.iter().any(|out| out.cut.is_some()));
            split += usize::from(outs.len() > 1);
            let captured_at_ms = now_ms();
            for out in outs {
                records.push(Record {
                    schema: SCHEMA.to_string(),
                    tool: src.tool.to_string(),
                    project: project.clone(),
                    session_id: session.id.clone(),
                    thread_id: Some(session.id.clone()),
                    agent_role: Some("root".to_string()),
                    seq: Some(node.node_id),
                    captured_at_ms,
                    line: out.line,
                    remote: git.remote.clone(),
                    branch: git.branch.clone(),
                    commit: git.commit.clone(),
                    harness: context::harness_name("devin", None, None),
                    parent_session_id: None,
                    line_truncated: out.cut.is_some(),
                    line_bytes: out.cut,
                    line_part: out.part,
                });
            }
        }
        captured.push(CapturedFile {
            tool: src.tool,
            route: routing.route,
            records,
            offset_key: key,
            next_offset,
            route_warning: routing.warning,
            hold: None,
            advance_unrouted: false,
            context: None,
            truncated,
            split,
        });
    }
    captured
}

/// Where a held transcript ends now: the byte after its last complete line,
/// or one past a Devin session's head node.
fn current_end(key: &str) -> Option<u64> {
    if let Some((db, session_id)) = key.split_once(".db#") {
        let db = PathBuf::from(format!("{db}.db"));
        return devin::sessions(&db)
            .ok()?
            .into_iter()
            .find(|session| session.id == session_id)
            .map(|session| session.head + 1);
    }
    end_of_last_line(Path::new(key)).ok()
}

/// The offset just past the last newline, read back from the end of the file.
fn end_of_last_line(path: &Path) -> Result<u64> {
    const STEP: u64 = 64 * 1024;
    let mut file = fs::File::open(path)?;
    let mut end = file.metadata()?.len();
    let mut chunk = vec![0u8; STEP as usize];
    while end > 0 {
        let start = end.saturating_sub(STEP);
        let len = (end - start) as usize;
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut chunk[..len])?;
        if let Some(at) = chunk[..len].iter().rposition(|&b| b == b'\n') {
            return Ok(start + at as u64 + 1);
        }
        end = start;
    }
    Ok(0)
}

/// One record's worth of a source line.
#[derive(Debug)]
struct LineOut {
    line: String,
    part: Option<LinePart>,
    /// The source line's size in bytes, set only when the line was cut.
    cut: Option<u64>,
}

/// Redact a line and fit it to records. A line up to `MAX_LINE_BYTES` after
/// redaction goes whole. A longer one up to `MAX_PARTED_LINE_BYTES` goes in
/// ordered parts. The whole line is redacted before it is split, so a secret
/// across a part boundary is still redacted whole. Anything longer, or a line
/// whose head is all we kept, is cut to `MAX_LINE_BYTES` as before.
fn scrub_parts(head: &[u8], total_len: u64) -> Vec<LineOut> {
    let whole = head.len() as u64 == total_len;
    if whole && total_len as usize <= MAX_PARTED_LINE_BYTES {
        let line = redact::scrub(&String::from_utf8_lossy(head));
        if line.len() <= MAX_LINE_BYTES {
            return vec![LineOut {
                line,
                part: None,
                cut: None,
            }];
        }
        if line.len() <= MAX_PARTED_LINE_BYTES {
            return split_line(&line);
        }
    }
    vec![scrub_cut_head(head, total_len)]
}

/// Split a redacted line on character boundaries into parts of at most
/// `MAX_LINE_BYTES`, each naming the SHA-256 of the whole line.
fn split_line(line: &str) -> Vec<LineOut> {
    let digest = ring::digest::digest(&ring::digest::SHA256, line.as_bytes());
    let id: String = digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mut pieces = Vec::new();
    let mut start = 0;
    while start < line.len() {
        let mut end = (start + MAX_LINE_BYTES).min(line.len());
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        pieces.push(&line[start..end]);
        start = end;
    }
    let count = pieces.len() as u32;
    pieces
        .into_iter()
        .enumerate()
        .map(|(index, piece)| LineOut {
            line: piece.to_string(),
            part: Some(LinePart {
                id: id.clone(),
                index: index as u32,
                count,
            }),
            cut: None,
        })
        .collect()
}

/// Cut a line to `MAX_LINE_BYTES` and redact what is left. Send only bytes
/// from before the cut, so nothing past it can slip in when a redaction
/// shortens the text. A secret the cut splits cannot match its full pattern;
/// `scrub_cut` takes whatever is left open.
fn scrub_cut_head(head: &[u8], total_len: u64) -> LineOut {
    let mut cut = head.len().min(MAX_LINE_BYTES);
    while cut > 0 && !is_utf8_start(head.get(cut).copied()) {
        cut -= 1;
    }
    LineOut {
        line: redact::scrub_cut(&String::from_utf8_lossy(&head[..cut])),
        part: None,
        cut: Some(total_len),
    }
}

/// Whether a cut before this byte keeps whole UTF-8 characters.
fn is_utf8_start(byte: Option<u8>) -> bool {
    byte.is_none_or(|byte| byte & 0b1100_0000 != 0b1000_0000)
}

/// Read on from the end of `head` to the end of a line longer than the read
/// budget, keeping enough of it to choose between parts and a cut. Returns
/// the head and the line's full length, or `None` when the line is still
/// being written.
fn read_long_line(file: &mut fs::File, mut head: Vec<u8>) -> Result<Option<(Vec<u8>, u64)>> {
    let keep = MAX_PARTED_LINE_BYTES + 1;
    let mut total = head.len() as u64;
    head.truncate(keep);
    let mut chunk = vec![0u8; LONG_LINE_CHUNK];
    loop {
        let n = file.read(&mut chunk)?;
        if n == 0 {
            return Ok(None);
        }
        let part = &chunk[..n];
        let end = part.iter().position(|&b| b == b'\n');
        let used = end.unwrap_or(n);
        if head.len() < keep {
            let room = keep - head.len();
            head.extend_from_slice(&part[..used.min(room)]);
        }
        total += used as u64;
        if end.is_some() {
            return Ok(Some((head, total)));
        }
    }
}

fn read_file(
    src: &Source,
    file: &Path,
    offsets: &Offsets,
    workspaces: &WorkspaceIndex,
    allow_repos: &[String],
    max_read_per_file: u64,
) -> Result<Option<CapturedFile>> {
    let key = file.to_string_lossy().to_string();
    let meta = fs::metadata(file).with_context(|| format!("stat {}", file.display()))?;
    let len = meta.len();
    let mut offset = offsets.get(&key);

    // File shrank (rotation/truncation) — restart from the beginning.
    if len < offset {
        offset = 0;
    }
    if len == offset {
        return Ok(None);
    }

    // Route from the path alone, before reading a byte. A file with nowhere to
    // go is held where it is.
    let workspace_result = workspaces.resolve_checked(src.tool, file, &src.root);
    let workspace = workspace_result
        .as_ref()
        .ok()
        .and_then(|path| path.as_deref())
        .map(Path::to_path_buf);
    let mut provenance = provenance(src.tool, file, &src.root, workspace.as_deref());
    let routing = route_for(src.tool, workspace_result, &provenance.project, allow_repos);
    if let Some((reason, label)) = routing.hold {
        return Ok(Some(CapturedFile {
            tool: src.tool,
            route: None,
            records: Vec::new(),
            offset_key: key,
            next_offset: offset,
            route_warning: routing.warning,
            hold: Some(Hold {
                reason,
                label,
                bytes: len - offset,
                file_len: len,
            }),
            advance_unrouted: false,
            context: None,
            truncated: 0,
            split: 0,
        }));
    }

    let mut f = fs::File::open(file)?;
    let mut context = offsets.context(&key).cloned().unwrap_or_default();
    if src.tool == "codex" && !context.bootstrapped && offset > 0 {
        // Codex writes its git block and parent only on line one.
        if let Some(first) = first_line(&mut f)? {
            context.observe(src.tool, &String::from_utf8_lossy(&first));
        }
    }
    context.bootstrapped = true;
    f.seek(SeekFrom::Start(offset))?;
    let mut buf = Vec::new();
    (&mut f).take(max_read_per_file).read_to_end(&mut buf)?;

    // Lines as (start offset within the read, bytes kept, full length).
    let mut lines: Vec<(usize, Vec<u8>, u64)> = Vec::new();
    let next_offset = match buf.iter().rposition(|&b| b == b'\n') {
        Some(last_nl) => {
            let mut cursor = 0usize;
            while cursor <= last_nl {
                let rest = &buf[cursor..=last_nl];
                let line_end = rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
                let raw = &rest[..line_end];
                if !raw.is_empty() {
                    lines.push((cursor, raw.to_vec(), raw.len() as u64));
                }
                cursor += line_end + 1;
            }
            offset + last_nl as u64 + 1
        }
        // A whole read with no newline is one line longer than the budget.
        // Read on to its end rather than stall the file behind it forever.
        None if buf.len() as u64 >= max_read_per_file && max_read_per_file > 0 => {
            match read_long_line(&mut f, buf)? {
                Some((head, total)) => {
                    let next = offset + total + 1;
                    lines.push((0, head, total));
                    next
                }
                None => return Ok(None),
            }
        }
        None => return Ok(None), // no complete line yet
    };

    if provenance.agent_role == "subagent" {
        // A Claude subagent: its parent is the directory above `subagents`.
        context.parent_session_id = Some(provenance.thread_id.clone());
    }
    let mut lineage_tried = false;
    apply_codex_lineage(&mut context, &mut provenance, &src.root, &mut lineage_tried);
    // The session's own folder knows its branch; the matched workspace may be
    // the primary checkout of a linked worktree on another branch.
    let git_for = |context: &SessionContext| {
        context
            .cwd
            .as_deref()
            .map(Path::new)
            .filter(|cwd| cwd.is_dir())
            .or(workspace.as_deref())
            .map(context::git_info)
            .unwrap_or_default()
    };
    let mut git_cwd = context.cwd.clone();
    let mut git = git_for(&context);

    let mut records = Vec::new();
    let mut truncated = 0;
    let mut split = 0;
    for (start, raw, total) in lines {
        let raw_text = String::from_utf8_lossy(&raw);
        context.observe(src.tool, &raw_text);
        apply_codex_lineage(&mut context, &mut provenance, &src.root, &mut lineage_tried);
        if context.cwd != git_cwd {
            git_cwd = context.cwd.clone();
            git = git_for(&context);
        }
        let outs = scrub_parts(&raw, total);
        truncated += usize::from(outs.iter().any(|out| out.cut.is_some()));
        split += usize::from(outs.len() > 1);
        let (branch, commit, remote) = context::merge_git(&context, &git);
        let captured_at_ms = now_ms();
        let harness = context.harness_name(src.tool);
        for out in outs {
            records.push(Record {
                schema: SCHEMA.to_string(),
                tool: src.tool.to_string(),
                project: provenance.project.clone(),
                session_id: provenance.session_id.clone(),
                thread_id: Some(provenance.thread_id.clone()),
                agent_role: Some(provenance.agent_role.clone()),
                seq: Some(offset + start as u64),
                captured_at_ms,
                line: out.line,
                remote: remote.clone(),
                branch: branch.clone(),
                commit: commit.clone(),
                harness: harness.clone(),
                parent_session_id: context.parent_session_id.clone(),
                line_truncated: out.cut.is_some(),
                line_bytes: out.cut,
                line_part: out.part,
            });
        }
    }

    Ok(Some(CapturedFile {
        tool: src.tool,
        route: routing.route,
        records,
        offset_key: key,
        next_offset,
        route_warning: routing.warning,
        hold: None,
        advance_unrouted: false,
        context: Some(context),
        truncated,
        split,
    }))
}

/// The first line of a file, bounded so a corrupt file cannot exhaust memory.
fn first_line(file: &mut fs::File) -> Result<Option<Vec<u8>>> {
    file.seek(SeekFrom::Start(0))?;
    let mut buf = Vec::new();
    file.take(8 * 1024 * 1024).read_to_end(&mut buf)?;
    Ok(buf
        .iter()
        .position(|&b| b == b'\n')
        .map(|end| buf[..end].to_vec()))
}

/// Once a Codex `session_meta` names a parent, this file is a subagent whose
/// thread is its root ancestor's.
fn apply_codex_lineage(
    context: &mut SessionContext,
    provenance: &mut Provenance,
    root: &Path,
    tried: &mut bool,
) {
    if context.parent_ref.is_none() {
        return;
    }
    // Look again on a later read until the whole chain is on disk, but at
    // most once per read: the search walks the sessions folder.
    if !context.lineage_resolved && !*tried {
        *tried = true;
        link_codex_parent(context, root);
    }
    if let Some(parent) = &context.parent_session_id {
        provenance.agent_role = "subagent".to_string();
        provenance.thread_id = context.thread_id.clone().unwrap_or_else(|| parent.clone());
    }
}

/// Codex names a session file `rollout-<time>-<thread id>.jsonl`.
fn find_codex_session(root: &Path, thread_id: &str) -> Option<PathBuf> {
    let suffix = format!("-{thread_id}.jsonl");
    crate::sources::jsonl_files(&root.to_path_buf())
        .into_iter()
        .find(|path| path.to_string_lossy().ends_with(&suffix))
}

fn session_stem(path: &Path) -> Option<String> {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
}

/// The parent id a Codex session names on its first line, if any.
fn codex_parent_of(path: &Path) -> Option<String> {
    let mut file = fs::File::open(path).ok()?;
    let first = first_line(&mut file).ok()??;
    let mut context = SessionContext::default();
    context.observe("codex", &String::from_utf8_lossy(&first));
    context.parent_ref
}

/// Resolve a Codex parent thread id to the parent's own session id (its file
/// stem) and the root thread, read from each ancestor's first line. Reading
/// the files, not saved progress, gets the root right even when a nested
/// subagent and its parent are first seen in the same pass.
fn link_codex_parent(context: &mut SessionContext, root: &Path) {
    let Some(parent_ref) = context.parent_ref.clone() else {
        return;
    };
    let Some(parent) = find_codex_session(root, &parent_ref) else {
        // Not on disk yet. Send the raw id so the link still exists, and
        // look again on a later read.
        context.parent_session_id = Some(parent_ref.clone());
        context.thread_id = Some(parent_ref);
        context.lineage_resolved = false;
        return;
    };
    let stem = session_stem(&parent).unwrap_or_else(|| parent_ref.clone());
    let mut thread = stem.clone();
    let mut resolved = true;
    let mut current = parent;
    let mut seen = vec![current.clone()];
    while let Some(up) = codex_parent_of(&current) {
        // Too deep or a cycle: keep the best root found and look again later.
        if seen.len() > MAX_CODEX_DEPTH {
            resolved = false;
            break;
        }
        match find_codex_session(root, &up) {
            Some(path) if seen.contains(&path) => {
                resolved = false;
                break;
            }
            Some(path) => {
                thread = session_stem(&path).unwrap_or(up);
                seen.push(path.clone());
                current = path;
            }
            None => {
                thread = up;
                resolved = false;
                break;
            }
        }
    }
    context.parent_session_id = Some(stem);
    context.thread_id = Some(thread);
    context.lineage_resolved = resolved;
}

/// How many Codex ancestors to follow before giving up on a cycle.
const MAX_CODEX_DEPTH: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Provenance {
    project: String,
    session_id: String,
    thread_id: String,
    agent_role: String,
}

/// Derive project, session, and thread from the transcript path.
/// `project` is a human-readable workspace label when we can recover one
/// (e.g. `harness-message-capture` from Cursor's encoded project dir).
/// `session_id` is the file stem. `thread_id` is the root session, so a
/// subagent inherits its parent.
fn provenance(tool: &str, file: &Path, root: &Path, workspace: Option<&Path>) -> Provenance {
    let session_id = file
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let project = match tool {
        "cursor" | "claude" => workspace
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| workspace_label(file, root)),
        "codex" => workspace
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "codex".to_string()),
        _ => parent_dir_name(file),
    };
    let (thread_id, agent_role) = thread_of(file, root, &session_id);
    Provenance {
        project,
        session_id,
        thread_id,
        agent_role,
    }
}

/// If any path component below the tool root is `subagents`, the transcript
/// is a subagent and its thread is the directory above `subagents`.
fn thread_of(file: &Path, root: &Path, session_id: &str) -> (String, String) {
    let Ok(rel) = file.strip_prefix(root) else {
        return (session_id.to_string(), "root".to_string());
    };
    let components: Vec<_> = rel
        .iter()
        .map(|c| c.to_string_lossy().into_owned())
        .collect();
    if let Some(idx) = components.iter().position(|c| c == "subagents") {
        if idx > 0 {
            return (components[idx - 1].clone(), "subagent".to_string());
        }
    }
    (session_id.to_string(), "root".to_string())
}

fn parent_dir_name(file: &Path) -> String {
    file.parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// First path component under the tool root is the encoded workspace slug.
fn workspace_label(file: &Path, root: &Path) -> String {
    let slug = file
        .strip_prefix(root)
        .ok()
        .and_then(|rel| rel.components().next())
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .unwrap_or_else(|| parent_dir_name(file));
    humanize_workspace_slug(&slug)
}

/// Turn Cursor/Claude encoded path dirs into a short chat/workspace label.
///
/// Examples:
/// - `Users-adeep-Developer-harness-message-capture` → `harness-message-capture`
/// - `-Users-adeep-Developer-khotan--claude-worktrees-foo` → `foo`
pub fn humanize_workspace_slug(slug: &str) -> String {
    let s = slug.trim().trim_start_matches('-');
    if s.is_empty() {
        return "unknown".into();
    }
    // Prefer the leaf after a worktrees marker when present.
    for marker in ["-worktrees-", "--claude-worktrees-", "-claude-worktrees-"] {
        if let Some(idx) = s.rfind(marker) {
            let leaf = &s[idx + marker.len()..];
            if !leaf.is_empty() {
                return leaf.to_string();
            }
        }
    }
    for marker in ["Developer-", "Projects-", "repos-", "code-"] {
        if let Some(idx) = s.rfind(marker) {
            let rest = &s[idx + marker.len()..];
            if !rest.is_empty() {
                return rest.to_string();
            }
        }
    }
    s.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::{encoded_path, WorkspaceIndex};
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hmc-capture-{name}-{stamp}"));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn git_repo(path: &Path, branch: &str, sha: &str) {
        let reference = path.join(format!(".git/refs/heads/{branch}"));
        fs::create_dir_all(reference.parent().unwrap()).unwrap();
        fs::write(
            path.join(".git/HEAD"),
            format!("ref: refs/heads/{branch}\n"),
        )
        .unwrap();
        fs::write(&reference, format!("{sha}\n")).unwrap();
        fs::write(
            path.join(".git/config"),
            "[remote \"origin\"]\n\turl = https://bot:secret@github.com/acme/customer.git\n",
        )
        .unwrap();
    }

    fn env_file(path: &Path) {
        fs::write(
            path.join("env.khotan.local"),
            "KHOTAN_API_URL='https://customer.example'\nKHOTAN_API_KEY='fake-key'\nKHOTAN_ORG_ID='org-test'\n",
        )
        .unwrap();
    }

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn a_chat_held_for_a_missing_env_file_is_sent_once_the_file_exists() {
        let temp = temp_dir("held-then-routed");
        let workspace = temp.join("customer");
        git_repo(&workspace, "main", SHA);
        let source_root = temp.join("cursor-projects");
        let transcript = source_root
            .join(encoded_path(&workspace, "cursor"))
            .join("agent-transcripts/session/session.jsonl");
        fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        fs::write(&transcript, "{\"role\":\"user\",\"n\":1}\n").unwrap();
        let source = Source {
            tool: "cursor",
            root: source_root,
        };
        let workspaces = WorkspaceIndex::from_candidates(vec![workspace.clone()]);
        let allow = ["customer".to_string()];
        let mut offsets = Offsets::empty_at(&temp.join("state"));

        let held = collect_new(std::slice::from_ref(&source), &offsets, &workspaces, &allow);
        assert_eq!(held.len(), 1);
        assert_eq!(
            held[0].hold.as_ref().map(|h| h.reason),
            Some(HoldReason::NoDestination)
        );
        assert!(offsets.hold(&held[0]), "first sighting is reported");
        assert!(
            !offsets.hold(&held[0]),
            "an unchanged held file is not reported again"
        );
        assert_eq!(offsets.get(&transcript.to_string_lossy()), 0);

        fs::write(&transcript, "{\"role\":\"user\",\"n\":1}\n{\"n\":2}\n").unwrap();
        let grown = collect_new(std::slice::from_ref(&source), &offsets, &workspaces, &allow);
        assert!(
            offsets.hold(&grown[0]),
            "a held file that grew is reported again"
        );

        env_file(&workspace);
        let routed = collect_new(std::slice::from_ref(&source), &offsets, &workspaces, &allow);
        assert!(routed[0].route.is_some());
        assert_eq!(
            routed[0].records.len(),
            2,
            "every earlier line is still delivered"
        );
        assert_eq!(routed[0].records[0].branch.as_deref(), Some("main"));
        assert_eq!(routed[0].records[0].commit.as_deref(), Some(SHA));
        assert_eq!(
            routed[0].records[0].remote.as_deref(),
            Some("https://github.com/acme/customer.git")
        );
        assert_eq!(routed[0].records[0].harness.as_deref(), Some("cursor"));
        offsets.commit(&routed[0]);
        assert!(offsets.held().is_empty());
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn discarding_held_files_moves_their_offsets_to_the_end() {
        let temp = temp_dir("discard-held");
        let transcript = temp.join("p/session.jsonl");
        fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        fs::write(&transcript, "{}\n{}\n").unwrap();
        let source = Source {
            tool: "cursor",
            root: temp.clone(),
        };
        let mut offsets = Offsets::empty_at(&temp.join("state"));
        let held = collect_new(&[source], &offsets, &WorkspaceIndex::default(), &[]);
        offsets.hold(&held[0]);
        // Lines written after the scan are part of the chat being dropped; a
        // half-written line is left for the next read.
        fs::write(&transcript, "{}\n{}\n{}\n{\"partial").unwrap();
        assert_eq!(offsets.discard_held(), (1, 9));
        assert_eq!(offsets.get(&transcript.to_string_lossy()), 9);
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn nested_and_orphaned_codex_subagents_find_their_root() {
        let temp = temp_dir("codex-nested");
        let workspace = temp.join("customer");
        git_repo(&workspace, "main", SHA);
        env_file(&workspace);
        let root = temp.join("codex-sessions");
        let day = root.join("2026/12/25");
        fs::create_dir_all(&day).unwrap();
        let meta = |id: &str, parent: Option<&str>| {
            let source = parent.map_or("\"cli\"".to_string(), |parent| {
                format!(r#"{{"subagent":{{"thread_spawn":{{"parent_thread_id":"{parent}"}}}}}}"#)
            });
            format!(
                r#"{{"type":"session_meta","payload":{{"id":"{id}","cwd":"{}","source":{source}}}}}"#,
                workspace.display()
            ) + "\n"
        };
        let file = |id: &str| day.join(format!("rollout-2026-12-25T10-00-00-{id}.jsonl"));
        let stem = |id: &str| format!("rollout-2026-12-25T10-00-00-{id}");
        // Root, child and grandchild all first seen in one pass.
        fs::write(file("root"), meta("root", None)).unwrap();
        fs::write(file("kid"), meta("kid", Some("root"))).unwrap();
        fs::write(file("grandkid"), meta("grandkid", Some("kid"))).unwrap();
        // An orphan whose parent is not on disk yet.
        fs::write(file("orphan"), meta("orphan", Some("late"))).unwrap();
        let source = Source {
            tool: "codex",
            root: root.clone(),
        };
        let workspaces = WorkspaceIndex::from_candidates(vec![workspace.clone()]);
        let allow = ["customer".to_string()];
        let mut offsets = Offsets::empty_at(&temp.join("state"));
        let got = collect_new(std::slice::from_ref(&source), &offsets, &workspaces, &allow);
        let record = |files: &[CapturedFile], id: &str| {
            files
                .iter()
                .find(|f| f.offset_key.ends_with(&format!("-{id}.jsonl")))
                .map(|f| f.records[0].clone())
                .unwrap()
        };
        let grandkid = record(&got, "grandkid");
        assert_eq!(grandkid.parent_session_id, Some(stem("kid")));
        assert_eq!(
            grandkid.thread_id,
            Some(stem("root")),
            "the root, not the parent"
        );
        let orphan = record(&got, "orphan");
        assert_eq!(orphan.parent_session_id.as_deref(), Some("late"));
        for file in &got {
            offsets.commit(file);
        }

        // The parent arrives, then the orphan writes again: it is relinked.
        fs::write(file("late"), meta("late", None)).unwrap();
        fs::write(
            file("orphan"),
            meta("orphan", Some("late")) + "{\"type\":\"event_msg\"}\n",
        )
        .unwrap();
        let later = collect_new(&[source], &offsets, &workspaces, &allow);
        let orphan = record(&later, "orphan");
        assert_eq!(orphan.parent_session_id, Some(stem("late")));
        assert_eq!(orphan.thread_id, Some(stem("late")));
        let _ = fs::remove_dir_all(temp);
    }

    fn routed_claude(temp: &Path) -> (PathBuf, Source, WorkspaceIndex) {
        let workspace = temp.join("customer");
        git_repo(&workspace, "feat/login", SHA);
        env_file(&workspace);
        let root = temp.join("claude-projects");
        let dir = root.join(encoded_path(&workspace, "claude"));
        fs::create_dir_all(&dir).unwrap();
        (
            dir,
            Source {
                tool: "claude",
                root,
            },
            WorkspaceIndex::from_candidates(vec![workspace]),
        )
    }

    #[test]
    fn a_line_longer_than_the_read_budget_is_sent_and_the_file_moves_on() {
        let temp = temp_dir("long-line");
        let (dir, source, workspaces) = routed_claude(&temp);
        let transcript = dir.join("s.jsonl");
        let long = format!("{{\"pad\":\"{}\"}}", "x".repeat(5000));
        fs::write(&transcript, format!("{long}\n{{\"n\":2}}\n")).unwrap();
        let offsets = Offsets::empty_at(&temp.join("state"));
        let first = collect_new_bounded(
            std::slice::from_ref(&source),
            &offsets,
            &workspaces,
            &["customer".into()],
            1024,
        );
        assert_eq!(first[0].records.len(), 1);
        assert_eq!(
            first[0].records[0].line, long,
            "under the send limit, so not cut"
        );
        assert!(!first[0].records[0].line_truncated);
        assert_eq!(first[0].next_offset, long.len() as u64 + 1);
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn a_huge_line_is_sent_whole_in_ordered_parts() {
        let temp = temp_dir("huge-line");
        let (dir, source, workspaces) = routed_claude(&temp);
        let transcript = dir.join("s.jsonl");
        let huge = format!("{{\"pad\":\"{}\"}}", "y".repeat(3 * MAX_LINE_BYTES));
        fs::write(&transcript, format!("{huge}\n")).unwrap();
        let offsets = Offsets::empty_at(&temp.join("state"));
        for budget in [TEST_MAX_READ_PER_FILE, 4096] {
            let got = collect_new_bounded(
                std::slice::from_ref(&source),
                &offsets,
                &workspaces,
                &["customer".into()],
                budget,
            );
            let records = &got[0].records;
            assert_eq!(records.len(), 4);
            let joined: String = records.iter().map(|record| record.line.as_str()).collect();
            assert_eq!(joined, huge);
            let id = sha256_hex(&huge);
            for (index, record) in records.iter().enumerate() {
                assert!(record.line.len() <= MAX_LINE_BYTES);
                assert!(!record.line_truncated);
                assert_eq!(record.line_bytes, None);
                assert_eq!(record.seq, Some(0));
                assert_eq!(record.captured_at_ms, records[0].captured_at_ms);
                assert_eq!(
                    record.line_part,
                    Some(LinePart {
                        id: id.clone(),
                        index: index as u32,
                        count: 4
                    })
                );
            }
            assert_eq!(got[0].truncated, 0);
            assert_eq!(got[0].split, 1);
            assert_eq!(got[0].next_offset, huge.len() as u64 + 1);
        }
        let _ = fs::remove_dir_all(temp);
    }

    fn sha256_hex(text: &str) -> String {
        ring::digest::digest(&ring::digest::SHA256, text.as_bytes())
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    #[test]
    fn a_line_that_fits_one_record_has_no_part() {
        let outs = scrub_parts(b"{\"a\":1}", 7);
        assert_eq!(outs.len(), 1);
        assert!(outs[0].part.is_none());
        assert!(outs[0].cut.is_none());
    }

    #[test]
    fn parts_never_split_a_utf8_character() {
        // Two-, three-, and four-byte characters cross every part boundary.
        let line = format!("{{\"t\":\"{}\"}}", "é日🙂".repeat(MAX_LINE_BYTES / 3));
        let outs = scrub_parts(line.as_bytes(), line.len() as u64);
        assert!(outs.len() > 1);
        let mut joined = String::new();
        for out in &outs {
            assert!(out.line.len() <= MAX_LINE_BYTES);
            assert!(std::str::from_utf8(out.line.as_bytes()).is_ok());
            joined.push_str(&out.line);
        }
        assert_eq!(joined, line);
        assert_eq!(outs[0].part.as_ref().unwrap().count as usize, outs.len());
    }

    #[test]
    fn a_secret_across_a_part_boundary_is_redacted_whole() {
        let mut line = "a".repeat(MAX_LINE_BYTES - 10).into_bytes();
        line.extend_from_slice(
            b"KHOTAN_API_KEY=khk_live_abcdefghijklmnopqrstuvwxyz0123456789 tail",
        );
        let outs = scrub_parts(&line, line.len() as u64);
        let joined: String = outs.iter().map(|out| out.line.as_str()).collect();
        assert!(outs.iter().all(|out| out.cut.is_none()));
        for out in &outs {
            assert!(!out.line.contains("khk_live"), "no part holds a fragment");
            assert!(!out.line.contains("0123456789"));
        }
        assert!(!joined.contains("khk_live_abcdef"));
        assert!(joined.ends_with(" tail"));
    }

    #[test]
    fn a_line_over_the_part_cap_is_cut_and_marked() {
        let line = "b".repeat(MAX_PARTED_LINE_BYTES + 1);
        let outs = scrub_parts(line.as_bytes(), line.len() as u64);
        assert_eq!(outs.len(), 1);
        assert!(outs[0].part.is_none());
        assert_eq!(outs[0].cut, Some(line.len() as u64));
        assert_eq!(outs[0].line.len(), MAX_LINE_BYTES);
    }

    #[test]
    fn a_line_over_the_part_cap_in_a_file_is_cut_and_marked() {
        let temp = temp_dir("over-cap-line");
        let (dir, source, workspaces) = routed_claude(&temp);
        let transcript = dir.join("s.jsonl");
        let huge = "c".repeat(MAX_PARTED_LINE_BYTES + 10);
        fs::write(&transcript, format!("{huge}\n{{\"after\":1}}\n")).unwrap();
        let offsets = Offsets::empty_at(&temp.join("state"));
        let got = collect_new_bounded(
            std::slice::from_ref(&source),
            &offsets,
            &workspaces,
            &["customer".into()],
            4096,
        );
        let record = &got[0].records[0];
        assert!(record.line_truncated);
        assert!(record.line_part.is_none());
        assert_eq!(record.line_bytes, Some(huge.len() as u64));
        assert_eq!(record.line.len(), MAX_LINE_BYTES);
        assert_eq!(got[0].truncated, 1);
        assert_eq!(got[0].split, 0);
        assert_eq!(got[0].next_offset, huge.len() as u64 + 1);
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn a_long_devin_message_goes_in_parts() {
        let temp = temp_dir("devin-long");
        let workspace = temp.join("customer");
        fs::create_dir_all(workspace.join(".git")).unwrap();
        fs::write(
            workspace.join("env.khotan.local"),
            "KHOTAN_API_URL='https://customer.example'\nKHOTAN_API_KEY='fake-key'\nKHOTAN_ORG_ID='org-test'\n",
        )
        .unwrap();
        let root = temp.join("devin-cli");
        fs::create_dir_all(&root).unwrap();
        let content = "d".repeat(2 * MAX_LINE_BYTES + 5);
        crate::devin::tests::fixture_db_with_message(&root, &workspace, &content);
        let source = Source {
            tool: "devin",
            root,
        };
        let offsets = Offsets::empty_at(&temp.join("offsets"));
        let got = collect_new(
            std::slice::from_ref(&source),
            &offsets,
            &WorkspaceIndex::default(),
            &["customer".to_string()],
        );
        let parts: Vec<_> = got[0]
            .records
            .iter()
            .filter(|record| record.line_part.is_some())
            .collect();
        assert_eq!(parts.len(), 3);
        assert!(parts.iter().all(|record| record.seq == Some(1)));
        let joined: String = parts.iter().map(|record| record.line.as_str()).collect();
        assert!(joined.contains(&content));
        assert_eq!(parts[0].line_part.as_ref().unwrap().id, sha256_hex(&joined));
        assert_eq!(got[0].split, 1);
        assert_eq!(got[0].records.last().unwrap().seq, Some(2));
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn a_secret_straddling_the_cut_is_redacted_whole() {
        let mut line = "a".repeat(MAX_LINE_BYTES - 10).into_bytes();
        line.extend_from_slice(b"KHOTAN_API_KEY=khk_live_abcdefghijklmnopqrstuvwxyz0123456789");
        let out = scrub_cut_head(&line, line.len() as u64);
        assert!(out.cut.is_some());
        assert!(
            !out.line.contains("khk_live_abcdef"),
            "no fragment of the key survives"
        );

        // A shortening redaction before the cut must not pull later bytes in.
        let mut line = "password=\"x\" ".repeat(2000).into_bytes();
        line.extend("a".repeat(MAX_LINE_BYTES - line.len() - 8).bytes());
        line.extend_from_slice(b"ghp_abcdefghijklmnopqrstuvwxyz0123456789 tail");
        let scrubbed = scrub_cut_head(&line, line.len() as u64).line;
        assert!(
            !scrubbed.contains("ghp_"),
            "{}",
            &scrubbed[scrubbed.len() - 40..]
        );
        assert!(!scrubbed.contains("tail"));
    }

    #[test]
    fn claude_records_carry_branch_commit_remote_harness_and_parent() {
        let temp = temp_dir("claude-context");
        let (dir, source, workspaces) = routed_claude(&temp);
        let root_line = r#"{"type":"user","entrypoint":"t3-code","gitBranch":"feat/login","sessionId":"parent"}"#;
        fs::write(dir.join("parent.jsonl"), format!("{root_line}\n")).unwrap();
        let sub = dir.join("parent/subagents/agent-a1.jsonl");
        fs::create_dir_all(sub.parent().unwrap()).unwrap();
        fs::write(
            &sub,
            r#"{"type":"user","isSidechain":true,"entrypoint":"t3-code","gitBranch":"other","sessionId":"parent"}"#.to_string() + "\n",
        )
        .unwrap();
        let offsets = Offsets::empty_at(&temp.join("state"));
        let got = collect_new(&[source], &offsets, &workspaces, &["customer".into()]);
        let root = got
            .iter()
            .find(|f| f.offset_key.ends_with("parent.jsonl"))
            .unwrap();
        let r = &root.records[0];
        assert_eq!(r.branch.as_deref(), Some("feat/login"));
        assert_eq!(r.commit.as_deref(), Some(SHA));
        assert_eq!(r.harness.as_deref(), Some("t3-code"));
        assert_eq!(r.parent_session_id, None);
        assert_eq!(r.agent_role.as_deref(), Some("root"));
        let child = got
            .iter()
            .find(|f| f.offset_key.ends_with("agent-a1.jsonl"))
            .unwrap();
        let c = &child.records[0];
        assert_eq!(c.agent_role.as_deref(), Some("subagent"));
        assert_eq!(c.thread_id.as_deref(), Some("parent"));
        assert_eq!(c.parent_session_id.as_deref(), Some("parent"));
        assert_eq!(c.branch.as_deref(), Some("other"));
        assert_eq!(c.commit, None, "the checkout is on another branch");
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn codex_subagents_link_to_their_parent_across_passes() {
        let temp = temp_dir("codex-lineage");
        let workspace = temp.join("customer");
        git_repo(&workspace, "main", SHA);
        env_file(&workspace);
        let root = temp.join("codex-sessions");
        let day = root.join("2026/12/25");
        fs::create_dir_all(&day).unwrap();
        let meta = |id: &str, source: &str| {
            format!(
                r#"{{"type":"session_meta","payload":{{"id":"{id}","cwd":"{}","originator":"codex_cli_rs","source":{source},"git":{{"branch":"main","commit_hash":"{SHA}","repository_url":"git@github.com:acme/customer.git"}}}}}}"#,
                workspace.display()
            )
        };
        let parent = day.join("rollout-2026-12-25T10-00-00-p-uuid.jsonl");
        let child = day.join("rollout-2026-12-25T10-05-00-c-uuid.jsonl");
        fs::write(&parent, meta("p-uuid", "\"cli\"") + "\n").unwrap();
        fs::write(
            &child,
            meta(
                "c-uuid",
                r#"{"subagent":{"thread_spawn":{"parent_thread_id":"p-uuid","depth":1}}}"#,
            ) + "\n",
        )
        .unwrap();
        let source = Source {
            tool: "codex",
            root: root.clone(),
        };
        let workspaces = WorkspaceIndex::from_candidates(vec![workspace]);
        let mut offsets = Offsets::empty_at(&temp.join("state"));
        let got = collect_new(
            std::slice::from_ref(&source),
            &offsets,
            &workspaces,
            &["customer".into()],
        );
        let c = got
            .iter()
            .find(|f| f.offset_key.ends_with("c-uuid.jsonl"))
            .unwrap();
        let r = &c.records[0];
        assert_eq!(r.agent_role.as_deref(), Some("subagent"));
        assert_eq!(
            r.parent_session_id.as_deref(),
            Some("rollout-2026-12-25T10-00-00-p-uuid")
        );
        assert_eq!(
            r.thread_id.as_deref(),
            Some("rollout-2026-12-25T10-00-00-p-uuid")
        );
        assert_eq!(r.harness.as_deref(), Some("codex-cli"));
        assert_eq!(
            r.remote.as_deref(),
            Some("git@github.com:acme/customer.git")
        );
        for file in &got {
            offsets.commit(file);
        }

        // A later pass starts mid-file and still knows the lineage.
        fs::write(
            &child,
            fs::read_to_string(&child).unwrap() + "{\"type\":\"event_msg\"}\n",
        )
        .unwrap();
        let later = collect_new(&[source], &offsets, &workspaces, &["customer".into()]);
        let r = &later[0].records[0];
        assert_eq!(r.agent_role.as_deref(), Some("subagent"));
        assert_eq!(
            r.parent_session_id.as_deref(),
            Some("rollout-2026-12-25T10-00-00-p-uuid")
        );
        assert_eq!(r.branch.as_deref(), Some("main"));
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn humanizes_cursor_developer_slug() {
        assert_eq!(
            humanize_workspace_slug("Users-adeep-Developer-harness-message-capture"),
            "harness-message-capture"
        );
    }

    #[test]
    fn humanizes_claude_worktree_slug() {
        assert_eq!(
            humanize_workspace_slug(
                "-Users-adeep-Developer-notanerp--claude-worktrees-blissful-roentgen"
            ),
            "blissful-roentgen"
        );
    }

    #[test]
    fn cursor_provenance_uses_workspace_not_session_dir() {
        let root = PathBuf::from("/Users/adeep/.cursor/projects");
        let file = root
            .join("Users-adeep-Developer-harness-message-capture")
            .join("agent-transcripts")
            .join("76a56200-c845-4f62-b741-ca6237573ade")
            .join("76a56200-c845-4f62-b741-ca6237573ade.jsonl");
        let got = provenance("cursor", &file, &root, None);
        assert_eq!(got.project, "harness-message-capture");
        assert_eq!(got.session_id, "76a56200-c845-4f62-b741-ca6237573ade");
        assert_eq!(got.thread_id, "76a56200-c845-4f62-b741-ca6237573ade");
        assert_eq!(got.agent_role, "root");
    }

    #[test]
    fn thread_of_cursor_root() {
        let root = PathBuf::from("/Users/adeep/.cursor/projects");
        let file = root
            .join("Users-adeep-Developer-harness-message-capture")
            .join("agent-transcripts")
            .join("76a56200-c845-4f62-b741-ca6237573ade")
            .join("76a56200-c845-4f62-b741-ca6237573ade.jsonl");
        let (thread, role) = thread_of(&file, &root, "76a56200-c845-4f62-b741-ca6237573ade");
        assert_eq!(thread, "76a56200-c845-4f62-b741-ca6237573ade");
        assert_eq!(role, "root");
    }

    #[test]
    fn thread_of_cursor_subagent() {
        let root = PathBuf::from("/Users/adeep/.cursor/projects");
        let file = root
            .join("Users-adeep-Developer-harness-message-capture")
            .join("agent-transcripts")
            .join("76a56200-c845-4f62-b741-ca6237573ade")
            .join("subagents")
            .join("470b9dee-3acb-421d-96e5-20a4aa2b3811.jsonl");
        let (thread, role) = thread_of(&file, &root, "470b9dee-3acb-421d-96e5-20a4aa2b3811");
        assert_eq!(thread, "76a56200-c845-4f62-b741-ca6237573ade");
        assert_eq!(role, "subagent");
    }

    #[test]
    fn thread_of_claude_root() {
        let root = PathBuf::from("/Users/adeep/.claude/projects");
        let file = root
            .join("-Users-adeep-Developer-khotan")
            .join("878fdf14-322f-4772-bf37-99daaf983ce2.jsonl");
        let (thread, role) = thread_of(&file, &root, "878fdf14-322f-4772-bf37-99daaf983ce2");
        assert_eq!(thread, "878fdf14-322f-4772-bf37-99daaf983ce2");
        assert_eq!(role, "root");
    }

    #[test]
    fn thread_of_claude_subagent() {
        let root = PathBuf::from("/Users/adeep/.claude/projects");
        let file = root
            .join("-Users-adeep-Developer-khotan")
            .join("878fdf14-322f-4772-bf37-99daaf983ce2")
            .join("subagents")
            .join("agent-a299bcb2ba0808226.jsonl");
        let (thread, role) = thread_of(&file, &root, "agent-a299bcb2ba0808226");
        assert_eq!(thread, "878fdf14-322f-4772-bf37-99daaf983ce2");
        assert_eq!(role, "subagent");
    }

    #[test]
    fn thread_of_codex_is_always_root() {
        let root = PathBuf::from("/Users/adeep/.codex/sessions");
        let file = root
            .join("2026")
            .join("08")
            .join("23")
            .join("rollout-2026-08-23T11-38-01-01a02c44-7e9c-7db3-a9f0-64c4f742c79c.jsonl");
        let stem = "rollout-2026-08-23T11-38-01-01a02c44-7e9c-7db3-a9f0-64c4f742c79c";
        let (thread, role) = thread_of(&file, &root, stem);
        assert_eq!(thread, stem);
        assert_eq!(role, "root");
    }

    #[test]
    fn collection_does_not_commit_offset_before_durable_queue() {
        let temp = temp_dir("offset");
        let workspace = temp.join("customer");
        fs::create_dir_all(workspace.join(".git")).unwrap();
        fs::write(
            workspace.join("env.khotan.local"),
            "KHOTAN_API_URL='https://customer.example'\nKHOTAN_API_KEY='fake-key'\nKHOTAN_ORG_ID='org-test'\n",
        )
        .unwrap();
        let source_root = temp.join("cursor-projects");
        let transcript = source_root
            .join(encoded_path(&workspace, "cursor"))
            .join("agent-transcripts")
            .join("session")
            .join("session.jsonl");
        fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        fs::write(&transcript, "{\"role\":\"user\"}\n").unwrap();

        let offsets = Offsets::empty_at(&temp.join("offsets"));
        let source = Source {
            tool: "cursor",
            root: source_root,
        };
        let workspaces = WorkspaceIndex::from_candidates(vec![workspace]);
        let captured = collect_new(&[source], &offsets, &workspaces, &["customer".into()]);

        assert_eq!(captured.len(), 1);
        assert!(captured[0].route.is_some());
        assert_eq!(offsets.get(&transcript.to_string_lossy()), 0);
        assert!(captured[0].next_offset > 0);

        let workspace = workspaces.candidates()[0].clone();
        // A destination file missing a required value (no API key) stays
        // blocked, so the offset must not advance past lines it never queued.
        fs::write(
            workspace.join("env.khotan.local"),
            "KHOTAN_API_URL='https://customer.example'\n",
        )
        .unwrap();
        let blocked = collect_new(
            &[Source {
                tool: "cursor",
                root: transcript.ancestors().nth(4).unwrap().to_path_buf(),
            }],
            &offsets,
            &workspaces,
            &["customer".into()],
        );
        assert_eq!(blocked.len(), 1);
        assert!(!blocked[0].advance_unrouted);
        assert_eq!(
            blocked[0].hold.as_ref().map(|h| h.reason),
            Some(HoldReason::BadDestination)
        );
        assert_eq!(
            blocked[0].route_warning,
            Some(RouteWarning::new(
                "customer",
                "cursor",
                HoldReason::BadDestination.means()
            ))
        );

        let skipped = collect_new(
            &[Source {
                tool: "cursor",
                root: transcript.ancestors().nth(4).unwrap().to_path_buf(),
            }],
            &offsets,
            &workspaces,
            &["other-customer".into()],
        );
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].route.is_none());
        assert!(
            !skipped[0].advance_unrouted,
            "a repo off the allow list is held, not dropped"
        );
        assert_eq!(skipped[0].next_offset, 0);
        assert!(skipped[0].records.is_empty(), "a held file is not read");
        assert_eq!(
            skipped[0].route_warning,
            Some(RouteWarning::new(
                "customer",
                "cursor",
                HoldReason::NotAllowed.means()
            ))
        );
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn unresolved_workspace_explains_skip() {
        let temp = temp_dir("unresolved");
        let source_root = temp.join("cursor-projects");
        let transcript = source_root
            .join("Users-adeep-Developer-empty-window")
            .join("agent-transcripts")
            .join("session")
            .join("session.jsonl");
        fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        fs::write(&transcript, "{\"role\":\"user\"}\n").unwrap();
        let offsets = Offsets::empty_at(&temp.join("offsets"));
        let captured = collect_new(
            &[Source {
                tool: "cursor",
                root: source_root,
            }],
            &offsets,
            &WorkspaceIndex::from_candidates(vec![]),
            &["empty-window".into()],
        );
        assert_eq!(captured.len(), 1);
        assert!(!captured[0].advance_unrouted);
        assert_eq!(
            captured[0].hold.as_ref().map(|h| h.reason),
            Some(HoldReason::NoProject)
        );
        assert_eq!(
            captured[0].route_warning,
            Some(RouteWarning::new(
                "empty-window",
                "cursor",
                HoldReason::NoProject.means()
            ))
        );
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn seq_is_byte_offset_and_continues_after_partial_read() {
        let temp = temp_dir("seq");
        let workspace = temp.join("customer");
        fs::create_dir_all(workspace.join(".git")).unwrap();
        fs::write(
            workspace.join("env.khotan.local"),
            "KHOTAN_API_URL='https://customer.example'\nKHOTAN_API_KEY='fake-key'\nKHOTAN_ORG_ID='org-test'\n",
        )
        .unwrap();
        let source_root = temp.join("cursor-projects");
        let transcript = source_root
            .join(encoded_path(&workspace, "cursor"))
            .join("agent-transcripts")
            .join("session")
            .join("session.jsonl");
        fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        let first = "{\"role\":\"user\"}\n";
        let second = "{\"role\":\"assistant\"}\n";
        fs::write(&transcript, format!("{first}{second}")).unwrap();

        let mut offsets = Offsets::empty_at(&temp.join("offsets"));
        let source = Source {
            tool: "cursor",
            root: source_root.clone(),
        };
        let workspaces = WorkspaceIndex::from_candidates(vec![workspace]);
        let first_pass = collect_new_bounded(
            std::slice::from_ref(&source),
            &offsets,
            &workspaces,
            &["customer".into()],
            second.len() as u64,
        );
        assert_eq!(first_pass.len(), 1);
        assert_eq!(first_pass[0].records.len(), 1);
        assert_eq!(first_pass[0].records[0].seq, Some(0));
        assert_eq!(first_pass[0].records[0].schema, SCHEMA);
        assert_eq!(
            first_pass[0].records[0].thread_id.as_deref(),
            Some("session")
        );
        assert_eq!(first_pass[0].records[0].agent_role.as_deref(), Some("root"));

        offsets.set(first_pass[0].offset_key.clone(), first_pass[0].next_offset);
        let second_pass = collect_new_bounded(
            &[source],
            &offsets,
            &workspaces,
            &["customer".into()],
            second.len() as u64,
        );
        assert_eq!(second_pass.len(), 1);
        assert_eq!(second_pass[0].records.len(), 1);
        assert_eq!(second_pass[0].records[0].seq, Some(first.len() as u64));
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn devin_sessions_route_by_working_directory_and_resume_by_node() {
        let temp = temp_dir("devin");
        let workspace = temp.join("customer");
        fs::create_dir_all(workspace.join(".git")).unwrap();
        fs::write(
            workspace.join("env.khotan.local"),
            "KHOTAN_API_URL='https://customer.example'\nKHOTAN_API_KEY='fake-key'\nKHOTAN_ORG_ID='org-test'\n",
        )
        .unwrap();
        let root = temp.join("devin-cli");
        fs::create_dir_all(&root).unwrap();
        crate::devin::tests::fixture_db(&root, &workspace);
        let source = Source {
            tool: "devin",
            root,
        };
        let mut offsets = Offsets::empty_at(&temp.join("offsets"));
        let workspaces = WorkspaceIndex::default();
        let allow = ["customer".to_string()];

        let first = collect_new(std::slice::from_ref(&source), &offsets, &workspaces, &allow);
        assert_eq!(first.len(), 1);
        assert!(first[0].route.is_some());
        let seqs: Vec<_> = first[0].records.iter().map(|r| r.seq).collect();
        assert_eq!(seqs, vec![Some(2), Some(4), Some(5), Some(7)]);
        assert_eq!(first[0].records[0].tool, "devin");
        assert_eq!(first[0].records[0].project, "customer");
        assert_eq!(first[0].records[0].session_id, "quiet-otter");
        assert!(first[0].records[0].line.contains("\"run ls\""));
        assert!(first[0].offset_key.ends_with("sessions.db#quiet-otter"));
        offsets.commit(&first[0]);

        let unchanged = collect_new(std::slice::from_ref(&source), &offsets, &workspaces, &allow);
        assert!(unchanged.is_empty());

        let skipped = collect_new(
            &[source],
            &Offsets::empty_at(&temp.join("other")),
            &workspaces,
            &["other".to_string()],
        );
        assert!(skipped[0].route.is_none());
        assert!(!skipped[0].advance_unrouted);
        assert_eq!(
            skipped[0].hold.as_ref().map(|h| h.reason),
            Some(HoldReason::NotAllowed)
        );
        let _ = fs::remove_dir_all(temp);
    }

    #[test]
    fn identical_turn_ended_lines_keep_distinct_seq() {
        let temp = temp_dir("turns");
        let workspace = temp.join("customer");
        fs::create_dir_all(workspace.join(".git")).unwrap();
        fs::write(
            workspace.join("env.khotan.local"),
            "KHOTAN_API_URL='https://customer.example'\nKHOTAN_API_KEY='fake-key'\nKHOTAN_ORG_ID='org-test'\n",
        )
        .unwrap();
        let source_root = temp.join("cursor-projects");
        let transcript = source_root
            .join(encoded_path(&workspace, "cursor"))
            .join("agent-transcripts")
            .join("session")
            .join("session.jsonl");
        fs::create_dir_all(transcript.parent().unwrap()).unwrap();
        let line = r#"{"type":"turn_ended","status":"success"}"#;
        fs::write(&transcript, format!("{line}\n{line}\n")).unwrap();
        let offsets = Offsets::empty_at(&temp.join("offsets"));
        let captured = collect_new(
            &[Source {
                tool: "cursor",
                root: source_root,
            }],
            &offsets,
            &WorkspaceIndex::from_candidates(vec![workspace]),
            &["customer".into()],
        );
        assert_eq!(captured[0].records.len(), 2);
        assert_eq!(captured[0].records[0].line, captured[0].records[1].line);
        assert_ne!(captured[0].records[0].seq, captured[0].records[1].seq);
        assert_eq!(captured[0].records[0].seq, Some(0));
        assert_eq!(captured[0].records[1].seq, Some((line.len() + 1) as u64));
        let _ = fs::remove_dir_all(temp);
    }
}
