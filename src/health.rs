//! Capture health: what this device captured, held, cut, and delivered, kept
//! in `health.json` and reported to each allowed Khotan organization as a
//! heartbeat. A heartbeat goes out even when every queue is empty, so a
//! stopped observer shows up in Khotan as stale instead of quiet.
//!
//! A heartbeat carries counts, timestamps, tool names and hold reasons. It
//! never carries transcript content, file paths, repository names, or keys.

use crate::capture::{HoldReason, Offsets};
use crate::config::Config;
use crate::destination::{self, RouteRef};
use crate::record::now_ms;
use crate::sources::Source;
use crate::spool::Spool;
use crate::uploader::{self, Upload};
use crate::workspace::WorkspaceIndex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// How often each organization hears from this device.
pub const HEARTBEAT_EVERY_MS: u128 = 15 * 60 * 1000;

static LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolHealth {
    #[serde(default)]
    pub last_capture_ms: Option<u128>,
    #[serde(default)]
    pub captured_total: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteHealth {
    #[serde(default)]
    pub last_success_ms: Option<u128>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_error_ms: Option<u128>,
    #[serde(default)]
    pub delivered_total: u64,
    #[serde(default)]
    pub last_heartbeat_ms: Option<u128>,
    #[serde(default)]
    pub last_heartbeat_error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Health {
    #[serde(default)]
    pub last_capture_ms: Option<u128>,
    #[serde(default)]
    pub last_delivery_ms: Option<u128>,
    #[serde(default)]
    pub truncated_total: u64,
    /// Long lines sent in ordered parts.
    #[serde(default)]
    pub split_total: u64,
    #[serde(default)]
    pub tools: BTreeMap<String, ToolHealth>,
    #[serde(default)]
    pub routes: BTreeMap<String, RouteHealth>,
}

fn path_in(dir: &Path) -> PathBuf {
    dir.join("health.json")
}

/// Tests never touch the real state folder.
fn health_dir() -> PathBuf {
    #[cfg(test)]
    {
        std::env::temp_dir().join(format!("hmc-health-process-{}", std::process::id()))
    }
    #[cfg(not(test))]
    {
        crate::config::state_dir()
    }
}

pub fn load() -> Health {
    load_at(&health_dir())
}

fn load_at(dir: &Path) -> Health {
    fs::read_to_string(path_in(dir))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_at(dir: &Path, health: &Health) {
    let _ = fs::create_dir_all(dir);
    let path = path_in(dir);
    let staged = path.with_extension("json.new");
    if let Ok(text) = serde_json::to_string(health) {
        if fs::write(&staged, text).is_ok() {
            let _ = fs::rename(&staged, &path);
        }
    }
}

/// Read, change, and write `health.json` under one process-wide lock, so the
/// capture loop and the delivery thread never lose each other's updates.
fn update(change: impl FnOnce(&mut Health)) {
    update_at(&health_dir(), change)
}

fn update_at(dir: &Path, change: impl FnOnce(&mut Health)) {
    let _guard = LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut health = load_at(dir);
    change(&mut health);
    save_at(dir, &health);
}

pub fn note_captured(tool: &str, records: usize) {
    if records == 0 {
        return;
    }
    let now = now_ms();
    update(|health| {
        health.last_capture_ms = Some(now);
        let entry = health.tools.entry(tool.to_string()).or_default();
        entry.last_capture_ms = Some(now);
        entry.captured_total += records as u64;
    });
}

pub fn note_truncated(lines: usize) {
    update(|health| health.truncated_total += lines as u64);
}

pub fn note_split(lines: usize) {
    update(|health| health.split_total += lines as u64);
}

pub fn note_delivered(route_id: &str, records: usize) {
    if records == 0 {
        return;
    }
    let now = now_ms();
    update(|health| {
        health.last_delivery_ms = Some(now);
        let entry = health.routes.entry(route_id.to_string()).or_default();
        entry.last_success_ms = Some(now);
        entry.delivered_total += records as u64;
        entry.last_error = None;
    });
}

pub fn note_route_error(route_id: &str, reason: &str) {
    let now = now_ms();
    let reason = clip(reason, 160);
    update(|health| {
        let entry = health.routes.entry(route_id.to_string()).or_default();
        entry.last_error = Some(reason);
        entry.last_error_ms = Some(now);
    });
}

fn clip(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// Records parked because the server refused them at any size.
pub fn quarantined_records() -> u64 {
    quarantined_in(&health_dir())
}

fn quarantined_in(dir: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(dir.join("quarantine")) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("oversize-"))
        .filter_map(|entry| fs::read(entry.path()).ok())
        .map(|bytes| bytes.iter().filter(|&&b| b == b'\n').count() as u64)
        .sum()
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct HeldSummary {
    pub reason: &'static str,
    pub files: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SourceReport {
    pub tool: String,
    /// Watched folders for this tool. More than one means a custom
    /// `CLAUDE_CONFIG_DIR` or `CODEX_HOME` is in use.
    pub roots: usize,
    pub files: usize,
    pub last_capture_ms: Option<u128>,
    pub captured_total: u64,
    pub held: Vec<HeldSummary>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RouteReport {
    pub pending: usize,
    pub last_success_ms: Option<u128>,
    pub last_error: Option<String>,
}

/// The heartbeat body. Field names match `apps/web/lib/ai-capture/heartbeat.ts`.
#[derive(Debug, Clone, Serialize)]
pub struct Heartbeat {
    pub device_id: String,
    pub organization_id: String,
    pub device_label: Option<String>,
    pub os_user: Option<String>,
    pub version: String,
    pub platform: String,
    pub agent_loaded: bool,
    pub paused: bool,
    pub throttle: String,
    pub sent_at_ms: u128,
    pub last_capture_ms: Option<u128>,
    pub last_delivery_ms: Option<u128>,
    pub allowed_repos: usize,
    pub sources: Vec<SourceReport>,
    pub route: RouteReport,
    pub held_files: u64,
    pub held_bytes: u64,
    pub truncated_total: u64,
    pub quarantined: u64,
}

/// Per-source status from the progress files. Device-wide, not per customer:
/// numbers only, so it says nothing about other organizations' repositories.
pub fn source_reports(sources: &[Source], offsets: &Offsets, health: &Health) -> Vec<SourceReport> {
    let mut tools: BTreeSet<&str> = sources.iter().map(|source| source.tool).collect();
    tools.extend(health.tools.keys().map(String::as_str));
    tools
        .into_iter()
        .map(|tool| {
            let roots: Vec<&Source> = sources.iter().filter(|s| s.tool == tool).collect();
            let files = offsets
                .keys()
                .filter(|key| {
                    roots
                        .iter()
                        .any(|root| Path::new(key).starts_with(&root.root))
                })
                .count();
            let mut held: BTreeMap<HoldReason, (u64, u64)> = BTreeMap::new();
            for file in offsets.held().values().filter(|file| file.tool == tool) {
                let entry = held.entry(file.reason).or_default();
                entry.0 += 1;
                entry.1 += file.bytes;
            }
            let usage = health.tools.get(tool).cloned().unwrap_or_default();
            SourceReport {
                tool: tool.to_string(),
                roots: roots.len(),
                files,
                last_capture_ms: usage.last_capture_ms,
                captured_total: usage.captured_total,
                held: HoldReason::ALL
                    .iter()
                    .filter_map(|reason| {
                        held.get(reason).map(|(files, bytes)| HeldSummary {
                            reason: reason.key(),
                            files: *files,
                            bytes: *bytes,
                        })
                    })
                    .collect(),
            }
        })
        .collect()
}

/// Allowed organizations this device can reach: one route per API origin and
/// key, from live destination files and from queues already on disk.
fn heartbeat_routes(cfg: &Config, spool: &Spool, workspaces: &WorkspaceIndex) -> Vec<RouteRef> {
    let mut routes = destination::discover_routes(workspaces.candidates(), &cfg.allow_repos);
    for queued in spool.routes() {
        if destination::route_allowed(&queued.route, &cfg.allow_repos) {
            routes.push(queued.route);
        }
    }
    let mut seen = BTreeSet::new();
    routes.retain(|route| seen.insert(route.id.clone()));
    routes
}

/// Send a heartbeat to every allowed organization that has not heard from this
/// device in `HEARTBEAT_EVERY_MS`. Returns the routes that failed, with why.
#[allow(clippy::too_many_arguments)]
pub fn maybe_send(
    cfg: &Config,
    sources: &[Source],
    offsets: &Offsets,
    spool: &Spool,
    workspaces: &WorkspaceIndex,
    agent_loaded: bool,
    force: bool,
) -> Vec<(String, String)> {
    let now = now_ms();
    let health = load();
    let due: Vec<RouteRef> = heartbeat_routes(cfg, spool, workspaces)
        .into_iter()
        .filter(|route| {
            force
                || health
                    .routes
                    .get(&route.id)
                    .and_then(|r| r.last_heartbeat_ms)
                    .is_none_or(|last| now.saturating_sub(last) >= HEARTBEAT_EVERY_MS)
        })
        .collect();
    if due.is_empty() {
        return Vec::new();
    }
    let reports = source_reports(sources, offsets, &health);
    let held_files = offsets.held().len() as u64;
    let held_bytes = offsets.held().values().map(|file| file.bytes).sum();
    let quarantined = quarantined_records();
    let (device_label, os_user) = identity();
    let mut failures = Vec::new();
    for route in due {
        let Ok(credentials) = destination::read_credentials(&route) else {
            continue;
        };
        let organization_id = match uploader::resolve_org(&route, &credentials.api_key) {
            uploader::OrgOutcome::Resolved(org) => org,
            uploader::OrgOutcome::Retry(reason) | uploader::OrgOutcome::Blocked(reason) => {
                failures.push((route.label.clone(), reason));
                continue;
            }
        };
        let route_health = health.routes.get(&route.id).cloned().unwrap_or_default();
        let body = Heartbeat {
            device_id: cfg.device_id.clone(),
            organization_id,
            device_label: device_label.clone(),
            os_user: os_user.clone(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            platform: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
            agent_loaded,
            paused: cfg.paused,
            throttle: cfg.throttle.to_string(),
            sent_at_ms: now,
            last_capture_ms: health.last_capture_ms,
            last_delivery_ms: health.last_delivery_ms,
            allowed_repos: cfg.allow_repos.len(),
            sources: reports.clone(),
            route: RouteReport {
                pending: spool.pending_for(&route),
                last_success_ms: route_health.last_success_ms,
                last_error: route_health.last_error.clone(),
            },
            held_files,
            held_bytes,
            truncated_total: health.truncated_total,
            quarantined,
        };
        let Ok(json) = serde_json::to_string(&body) else {
            continue;
        };
        let outcome = uploader::post_heartbeat(&route, &credentials.api_key, &json);
        let error = match outcome {
            Upload::Ok => None,
            Upload::Retry(reason)
            | Upload::Blocked(reason)
            | Upload::TooLarge(reason)
            | Upload::Backpressure { reason, .. } => Some(reason),
        };
        let id = route.id.clone();
        update(|health| {
            let entry = health.routes.entry(id).or_default();
            // Record the attempt either way, so a refusing server is retried
            // on the next interval, not on every pass.
            entry.last_heartbeat_ms = Some(now);
            entry.last_heartbeat_error = error.clone();
        });
        if let Some(reason) = error {
            failures.push((route.label.clone(), reason));
        }
    }
    failures
}

/// Computer name and login, so a lead can tell devices apart. Read once.
fn identity() -> (Option<String>, Option<String>) {
    static IDENTITY: std::sync::OnceLock<(Option<String>, Option<String>)> =
        std::sync::OnceLock::new();
    IDENTITY
        .get_or_init(|| {
            let label = std::process::Command::new("/usr/sbin/scutil")
                .args(["--get", "ComputerName"])
                .output()
                .ok()
                .filter(|out| out.status.success())
                .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
                .filter(|name| !name.is_empty())
                .map(|name| clip(&name, 128));
            let user = std::env::var("USER")
                .ok()
                .filter(|user| !user.is_empty())
                .map(|user| clip(&user, 64));
            (label, user)
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hmc-health-{name}-{stamp}"));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn split_lines_count_and_default_to_zero() {
        let dir = temp_dir("split");
        fs::write(path_in(&dir), r#"{"truncated_total":1}"#).unwrap();
        assert_eq!(load_at(&dir).split_total, 0);
        update_at(&dir, |health| health.split_total += 1);
        update_at(&dir, |health| health.split_total += 2);
        let health = load_at(&dir);
        assert_eq!(health.split_total, 3);
        assert_eq!(health.truncated_total, 1);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn updates_accumulate_in_one_file() {
        let dir = temp_dir("accumulate");
        update_at(&dir, |health| health.truncated_total += 2);
        update_at(&dir, |health| {
            health
                .tools
                .entry("claude".into())
                .or_default()
                .captured_total += 5
        });
        let health = load_at(&dir);
        assert_eq!(health.truncated_total, 2);
        assert_eq!(health.tools["claude"].captured_total, 5);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn counts_quarantined_records() {
        let dir = temp_dir("quarantine");
        fs::create_dir_all(dir.join("quarantine")).unwrap();
        fs::write(dir.join("quarantine/oversize-a.ndjson"), "{}\n{}\n").unwrap();
        fs::write(dir.join("quarantine/legacy-spool-1.ndjson"), "{}\n").unwrap();
        assert_eq!(quarantined_in(&dir), 2);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn heartbeat_body_has_no_content_or_paths() {
        let body = Heartbeat {
            device_id: "d".into(),
            organization_id: "o".into(),
            device_label: Some("Mac".into()),
            os_user: Some("a".into()),
            version: "0".into(),
            platform: "macos-aarch64".into(),
            agent_loaded: true,
            paused: false,
            throttle: "gentle".into(),
            sent_at_ms: 1,
            last_capture_ms: None,
            last_delivery_ms: None,
            allowed_repos: 1,
            sources: vec![SourceReport {
                tool: "claude".into(),
                roots: 1,
                files: 3,
                last_capture_ms: Some(1),
                captured_total: 9,
                held: vec![HeldSummary {
                    reason: "no_destination",
                    files: 1,
                    bytes: 10,
                }],
            }],
            route: RouteReport {
                pending: 0,
                last_success_ms: None,
                last_error: None,
            },
            held_files: 1,
            held_bytes: 10,
            truncated_total: 0,
            quarantined: 0,
        };
        let json = serde_json::to_string(&body).unwrap();
        assert!(!json.contains('/'), "no paths: {json}");
        assert!(json.contains("\"reason\":\"no_destination\""));
    }
}
