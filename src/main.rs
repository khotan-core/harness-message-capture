mod agent;
mod capture;
mod config;
mod context;
mod control;
mod dashboard;
mod destination;
mod devin;
mod docs;
mod health;
mod hooks;
mod log;
mod picker;
mod reader;
mod receiver;
mod record;
mod redact;
mod singleton;
mod sources;
mod spool;
mod store;
mod throttle;
mod update;
mod uploader;
mod workspace;

use anyhow::{Context, Result};
use capture::Offsets;
use config::Config;
use notify::{RecursiveMode, Watcher};
use spool::Spool;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

fn main() {
    if let Err(e) = run() {
        eprintln!("khotan-observer: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("help");
    match cmd {
        "configure" => configure(&args[2..]),
        "run" => watch(&args[2..]),
        "start" => agent::start(),
        "stop" => agent::stop(),
        "pause" => control::pause(),
        "resume" => control::resume(),
        "throttle" => control::set_throttle(&args[2..]),
        "control" => dashboard::run(),
        "uninstall" => agent::uninstall(),
        "logs" => agent::logs(!args.iter().any(|a| a == "--no-follow")),
        "run-once" => run_once(&args[2..]),
        "status" => status(),
        "receive" => receive_cmd(&args[2..]),
        "read" => read_cmd(&args[2..]),
        "clear-queue" => clear_queue(&args[2..]),
        "discard-held" => discard_held(&args[2..]),
        "docs" => docs_cmd(&args[2..]),
        "repair-hooks" => repair_hooks(),
        "update" | "install" => update::run(&args[2..]),
        "version" => {
            update::print_version();
            Ok(())
        }
        _ => {
            print_help();
            Ok(())
        }
    }
}

fn print_help() {
    eprintln!(
        "khotan-observer — capture local AI coding-agent transcripts\n\
         \n\
         USAGE:\n\
           khotan-observer configure    Pick the repositories to observe from a checkbox list\n\
           khotan-observer configure --allow-repo <folder> [...]   Replace the list, without a prompt\n\
           khotan-observer configure --add-repo <folder> [...]     Add to the list, keeping the rest\n\
           khotan-observer configure --remove-repo <folder> [...]  Drop from the list, keeping the rest\n\
           khotan-observer run          Capture in the foreground (allowed repos only)\n\
           khotan-observer run --all-logs   Same, and print skip lines for other repos\n\
           khotan-observer start        Install & start the background LaunchAgent\n\
           khotan-observer stop         Stop the background LaunchAgent\n\
           khotan-observer pause        Pause capture and upload without unloading\n\
           khotan-observer resume       Resume and start the background observer if needed\n\
           khotan-observer throttle <gentle|balanced|fast>  Set resource limits\n\
           khotan-observer control      Open the animated dashboard and workspace editor\n\
           khotan-observer logs         Follow the background log\n\
           khotan-observer update       Replace ~/.local/bin/khotan-observer with the latest GitHub Release\n\
           khotan-observer uninstall    Stop & remove the LaunchAgent\n\
           khotan-observer status       Show config, sources, and spool state\n\
           khotan-observer docs         What status and log lines mean\n\
           khotan-observer version      Print this binary's release tag\n\
           khotan-observer run-once     Single scan + upload pass, then exit\n\
           khotan-observer receive      Local ingest server (writes to an inbox dir)\n\
           khotan-observer read         Inspect inbox messages (--thread, --session, --tool)\n\
           khotan-observer clear-queue --yes  Permanently discard queued records\n\
           khotan-observer discard-held --yes Never send chats now held for repos with no route\n\
           khotan-observer repair-hooks Remove agent hooks that call the retired Bun recorder\n"
    );
}

fn repair_hooks() -> Result<()> {
    let repaired = hooks::repair()?;
    if repaired.is_empty() {
        println!("No dead recorder hooks found.");
        return Ok(());
    }
    for done in repaired {
        println!(
            "Removed {} dead recorder hook(s) from {}",
            done.removed,
            done.path.display()
        );
        println!("  backup: {}", done.backup.display());
    }
    Ok(())
}

#[derive(Debug, Default, PartialEq, Eq)]
struct ConfigureArgs {
    /// `--allow-repo`: replace the whole list, as it has always done.
    allow_repos: Option<Vec<String>>,
    /// `--add-repo`: merge these into the stored list.
    add_repos: Vec<String>,
    /// `--remove-repo`: drop these from the stored list.
    remove_repos: Vec<String>,
}

fn parse_configure_args(args: &[String]) -> Result<ConfigureArgs> {
    let mut parsed = ConfigureArgs::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--allow-repo" => {
                let value = value_after(args, i, "--allow-repo")?;
                parsed.allow_repos.get_or_insert_with(Vec::new).push(value);
                i += 2;
            }
            "--add-repo" => {
                parsed.add_repos.push(value_after(args, i, "--add-repo")?);
                i += 2;
            }
            "--remove-repo" => {
                parsed
                    .remove_repos
                    .push(value_after(args, i, "--remove-repo")?);
                i += 2;
            }
            "--poll" | "--batch" | "--search-root" => {
                anyhow::bail!(
                    "poll, batch, and search roots are presets; use --allow-repo <folder>"
                )
            }
            other => anyhow::bail!("unknown flag: {other}"),
        }
    }
    if parsed.allow_repos.is_some()
        && !(parsed.add_repos.is_empty() && parsed.remove_repos.is_empty())
    {
        anyhow::bail!(
            "--allow-repo replaces the list; use --add-repo/--remove-repo to adjust it, not both"
        );
    }
    Ok(parsed)
}

/// The folder name after a repo flag, rejecting a missing value or another flag.
fn value_after(args: &[String], i: usize, flag: &str) -> Result<String> {
    let value = args
        .get(i + 1)
        .with_context(|| format!("{flag} requires a folder name"))?;
    if value.starts_with('-') || value.is_empty() {
        anyhow::bail!("{flag} requires a folder name");
    }
    Ok(value.clone())
}

/// The allow list a non-interactive `configure` should store: the replacement
/// as given, or the stored list with additions and removals folded in. `None`
/// means no list flags were passed, so the checkbox picker decides.
fn next_allow_repos(existing: &[String], parsed: &ConfigureArgs) -> Option<Vec<String>> {
    if let Some(replacement) = &parsed.allow_repos {
        return Some(replacement.clone());
    }
    if !parsed.add_repos.is_empty() || !parsed.remove_repos.is_empty() {
        return Some(merge_allow(
            existing,
            &parsed.add_repos,
            &parsed.remove_repos,
        ));
    }
    None
}

/// Fold `--add-repo`/`--remove-repo` into the stored list. Removals win over
/// the current list, then additions land unless already present. An add of an
/// entry already there, or a remove of one that is absent, changes nothing.
fn merge_allow(existing: &[String], add: &[String], remove: &[String]) -> Vec<String> {
    let norm = |value: &str| value.trim().to_ascii_lowercase();
    let dropped: std::collections::BTreeSet<String> = remove.iter().map(|e| norm(e)).collect();
    let mut result: Vec<String> = existing
        .iter()
        .filter(|entry| !entry.trim().is_empty())
        .filter(|entry| !dropped.contains(&norm(entry)))
        .cloned()
        .collect();
    for entry in add {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !result.iter().any(|kept| norm(kept) == norm(trimmed)) {
            result.push(trimmed.to_string());
        }
    }
    result
}

#[derive(Debug, Default, PartialEq, Eq)]
struct RunArgs {
    all_logs: bool,
}

fn parse_run_args(args: &[String]) -> Result<RunArgs> {
    let mut parsed = RunArgs::default();
    for arg in args {
        match arg.as_str() {
            "--all-logs" => parsed.all_logs = true,
            other => anyhow::bail!("unknown flag: {other}"),
        }
    }
    Ok(parsed)
}

fn configure(args: &[String]) -> Result<()> {
    let parsed = parse_configure_args(args)?;
    let mut cfg = Config::load().unwrap_or(Config::fresh(config::random_id()?));
    match next_allow_repos(&cfg.allow_repos, &parsed) {
        Some(allow_repos) => cfg.allow_repos = allow_repos,
        None => {
            if let Some(chosen) = choose_allow_repos(&cfg)? {
                cfg.allow_repos = chosen;
            }
        }
    }
    cfg.endpoint = None;
    cfg.token = None;
    cfg.record_agent_homes();
    cfg.save()?;
    println!("configured. device_id={}", cfg.device_id);
    println!("config: {}", config::config_path().display());
    match docs::write() {
        Ok(path) => println!("docs: {}", path.display()),
        Err(error) => eprintln!("could not write docs: {error}"),
    }
    if cfg.allow_repos.is_empty() {
        println!("allow_repos: none — nothing is observed until you select a repository");
    } else {
        println!("allow_repos:");
        for name in &cfg.allow_repos {
            println!("  {name}");
        }
    }
    Ok(())
}

/// Open the checkbox picker for a bare `configure`. `Ok(None)` leaves the saved
/// allowlist alone: either the person cancelled, or nothing here can answer.
fn choose_allow_repos(cfg: &Config) -> Result<Option<Vec<String>>> {
    if !picker::is_interactive() {
        eprintln!("no terminal here, so the picker did not open");
        eprintln!("select repositories with: khotan-observer configure --allow-repo <folder>");
        return Ok(None);
    }
    let repos = repos_with_destination(cfg);
    let rows = build_choices(&repos, &cfg.allow_repos);
    if rows.is_empty() {
        eprintln!("no repository under the search roots has a Khotan destination file");
        eprintln!("add env.khotan.local to a repository, then run configure again");
        return Ok(None);
    }
    picker::run(rows)
}

/// A repository that carries a destination file, whether or not that file
/// works. A broken one still earns a row, because a silent omission is what
/// makes a typo hard to find.
struct Found {
    path: PathBuf,
    blocked: Option<String>,
}

/// Every repository with a destination file, nearest first by name. A worktree
/// collapses into its primary checkout, which is what both the selection and
/// the destination already key on.
fn repos_with_destination(cfg: &Config) -> Vec<Found> {
    let index = workspace::WorkspaceIndex::discover(&cfg.search_roots);
    let mut repos: Vec<Found> = Vec::new();
    for candidate in index.candidates() {
        let path = match workspace::primary_repo_for_worktree(candidate) {
            Ok(Some(primary)) => primary,
            _ => candidate.clone(),
        };
        if repos.iter().any(|found| found.path == path) {
            continue;
        }
        match destination::readiness(&path) {
            destination::Readiness::NoFile => {}
            destination::Readiness::Ready => repos.push(Found {
                path,
                blocked: None,
            }),
            destination::Readiness::Blocked(reason) => repos.push(Found {
                path,
                blocked: Some(reason),
            }),
        }
    }
    repos.sort_by_key(|found| leaf(&found.path).to_ascii_lowercase());
    repos
}

/// Rows for the picker. Discovered repositories first, then any repository
/// already selected that matches none of them, still checked, so saving the
/// list never drops an entry the person cannot see.
fn build_choices(repos: &[Found], allow: &[String]) -> Vec<picker::Choice> {
    let paths: Vec<PathBuf> = repos.iter().map(|found| found.path.clone()).collect();
    let mut rows: Vec<picker::Choice> = repos
        .iter()
        .map(|found| {
            let selected = destination::workspace_allowed(&found.path, allow);
            picker::Choice {
                entry: allow_entry(&found.path, &paths, allow),
                label: leaf(&found.path),
                detail: match &found.blocked {
                    Some(reason) => reason.clone(),
                    None => pretty_path(&found.path),
                },
                selected,
                // A repository already selected stays tickable so it can be
                // removed. A broken one nobody chose cannot be turned on.
                disabled: found.blocked.is_some() && !selected,
            }
        })
        .collect();
    for entry in allow {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let claims_a_repo = repos
            .iter()
            .any(|found| destination::workspace_allowed(&found.path, &[entry.to_string()]));
        if claims_a_repo {
            continue;
        }
        rows.push(picker::Choice {
            entry: entry.to_string(),
            label: leaf(Path::new(entry)),
            detail: "selected, but no destination found".to_string(),
            selected: true,
            disabled: false,
        });
    }
    rows
}

/// The string to write for a repository. Two checkouts can share a folder name
/// and a bare name would allow both, so those rows keep the full path. An
/// absolute entry already in the config stays exactly as the person wrote it.
fn allow_entry(repo: &Path, repos: &[PathBuf], allow: &[String]) -> String {
    let existing = allow
        .iter()
        .map(|entry| entry.trim())
        .find(|entry| Path::new(entry).is_absolute() && Path::new(entry) == repo);
    if let Some(entry) = existing {
        return entry.to_string();
    }
    let name = leaf(repo);
    if repos.iter().filter(|other| leaf(other) == name).count() > 1 {
        repo.display().to_string()
    } else {
        name
    }
}

fn leaf(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// `~/Developer/customer` fits a list column better than the absolute path.
fn pretty_path(path: &Path) -> String {
    match path.strip_prefix(config::home()) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

fn status() -> Result<()> {
    let cfg = Config::load()?;
    println!("device_id: {}", cfg.device_id);
    println!("poll_secs: {}", cfg.poll_secs);
    println!("batch    : {}", cfg.batch);
    println!(
        "mode     : {}",
        if cfg.paused { "paused" } else { "active" }
    );
    println!("throttle : {}", cfg.throttle);
    let running = agent::is_loaded();
    println!(
        "background: {}",
        if running {
            log::green("running")
        } else {
            log::dim("stopped")
        }
    );
    println!("log file : {}", agent::log_file().display());
    println!("sources  :");
    for s in sources::discover() {
        println!("  [{}] {}", s.tool, s.root.display());
    }
    println!("search roots:");
    for root in &cfg.search_roots {
        println!("  {}", root.display());
    }
    println!("config    : {}", config::config_path().display());
    println!("docs      : {}", docs::docs_path().display());
    if cfg.allow_repos.is_empty() {
        println!("allow     : none — run khotan-observer configure to select repositories");
    } else {
        println!("allow     :");
        for name in &cfg.allow_repos {
            println!("  {name}");
        }
    }
    let workspaces = workspace::WorkspaceIndex::discover(&cfg.search_roots);
    let routes = destination::discover_routes(workspaces.candidates(), &cfg.allow_repos);
    let spool = Spool::open();
    let _ = spool.refresh_routes(&routes);
    println!("customer routes: {}", routes.len());
    for route in &routes {
        println!("  {}", route.label);
    }
    // A destination file that cannot upload is worth naming: without this a
    // half-filled file looks the same as a repository that was never set up.
    let found = repos_with_destination(&cfg);
    let blocked: Vec<&Found> = found.iter().filter(|repo| repo.blocked.is_some()).collect();
    if blocked.is_empty() {
        println!("blocked repos : none — every destination file is usable");
    } else {
        println!("blocked repos :");
        for repo in blocked {
            let reason = repo.blocked.as_deref().unwrap_or("blocked");
            println!("  {} ({reason})", leaf(&repo.path));
        }
    }
    // An allow-list entry that names no repository with a destination file is a
    // typo or a checkout that moved, and would otherwise upload nothing quietly.
    let orphans: Vec<&str> = cfg
        .allow_repos
        .iter()
        .map(|entry| entry.trim())
        .filter(|entry| !entry.is_empty())
        .filter(|entry| {
            !found
                .iter()
                .any(|repo| destination::workspace_allowed(&repo.path, &[entry.to_string()]))
        })
        .collect();
    if !orphans.is_empty() {
        println!("allowed but no destination found:");
        for entry in orphans {
            println!("  {entry}");
        }
    }
    let mut offsets = Offsets::load();
    offsets.prune_held();
    println!("tracked files: {}", offsets.len());
    println!("spool pending: {}", spool.pending());
    let held = offsets.held();
    if held.is_empty() {
        println!("held chats   : none");
    } else {
        let bytes: u64 = held.values().map(|file| file.bytes).sum();
        println!(
            "held chats   : {} file(s), {} · sent once their repo routes, or run discard-held --yes",
            held.len(),
            log::human_bytes(bytes)
        );
        let mut by_reason: BTreeMap<&str, (usize, u64)> = BTreeMap::new();
        for file in held.values() {
            let entry = by_reason.entry(file.reason.means()).or_default();
            entry.0 += 1;
            entry.1 += file.bytes;
        }
        for (means, (files, bytes)) in by_reason {
            println!("  {means}: {files} file(s), {}", log::human_bytes(bytes));
        }
    }
    let health = health::load();
    let ago = |ms: Option<u128>| match ms {
        Some(ms) => format!(
            "{} ago",
            log::human_age(record::now_ms().saturating_sub(ms))
        ),
        None => "never".to_string(),
    };
    println!("last capture : {}", ago(health.last_capture_ms));
    println!("last delivery: {}", ago(health.last_delivery_ms));
    let last_heartbeat = health
        .routes
        .values()
        .filter_map(|r| r.last_heartbeat_ms)
        .max();
    println!("last report  : {}", ago(last_heartbeat));
    if let Some(error) = health
        .routes
        .values()
        .filter_map(|r| r.last_heartbeat_error.as_deref())
        .next()
    {
        println!("  report error: {error}");
    }
    println!("cut lines    : {}", health.truncated_total);
    println!("split lines  : {}", health.split_total);
    println!("quarantined  : {}", health::quarantined_records());
    println!(
        "legacy quarantine: {}",
        if spool.has_quarantine() {
            "present"
        } else {
            "none"
        }
    );
    println!("inbox dir    : {}", receiver::default_inbox().display());
    let dead = hooks::dead_hooks();
    if dead.is_empty() {
        println!("dead hooks   : none");
    } else {
        println!("dead hooks   : run khotan-observer repair-hooks");
        for (path, count) in dead {
            println!("  {} ({count})", path.display());
        }
    }
    Ok(())
}

/// Single pass: capture new lines, spool them, drain the spool. Handy for tests.
fn run_once(args: &[String]) -> Result<()> {
    let parsed = parse_run_args(args)?;
    let _lock = singleton::acquire()?;
    let cfg = Config::load()?;
    if cfg.paused {
        println!("observer is paused; run `khotan-observer resume` first");
        return Ok(());
    }
    let srcs = sources::discover();
    let mut offsets = Offsets::load();
    let spool = Spool::open();
    let pass = scan_and_ship(&cfg, &srcs, &mut offsets, &spool, parsed.all_logs);
    if !report(pass, &cfg.allow_repos, parsed.all_logs) {
        log::idle(offsets.len(), spool.pending());
    }
    let workspaces = workspace::WorkspaceIndex::discover(&cfg.search_roots);
    send_heartbeats(&cfg, &srcs, &mut offsets, &spool, &workspaces, false, true);
    Ok(())
}

/// How long the loop may sit quiet before printing proof-of-life.
const IDLE_HEARTBEAT: Duration = Duration::from_secs(300);

/// How often the loop asks whether any organization is due a heartbeat.
const HEARTBEAT_CHECK: Duration = Duration::from_secs(60);

/// Report capture health to every allowed organization that is due one. A
/// failure prints once per attempt; it never stops capture.
#[allow(clippy::too_many_arguments)]
fn send_heartbeats(
    cfg: &Config,
    srcs: &[sources::Source],
    offsets: &mut Offsets,
    spool: &Spool,
    workspaces: &workspace::WorkspaceIndex,
    background: bool,
    force: bool,
) {
    if offsets.prune_held() > 0 {
        let _ = offsets.save();
    }
    let agent_loaded = background || agent::is_loaded();
    for (label, reason) in
        health::maybe_send(cfg, srcs, offsets, spool, workspaces, agent_loaded, force)
    {
        log::warn(&format!("{label} · health report not sent · {reason}"));
    }
}

fn acquire_foreground_lock() -> Result<singleton::ObserverLock> {
    let released = agent::release_for_foreground()?;
    if !released {
        return singleton::acquire();
    }
    // launchd needs a moment to exit the previous `run` and drop the lock.
    const ATTEMPTS: u32 = 20;
    let mut last = None;
    for _ in 0..ATTEMPTS {
        match singleton::acquire() {
            Ok(lock) => return Ok(lock),
            Err(error) => {
                last = Some(error);
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }
    Err(last.expect("lock retry always records an error"))
}

fn watch(args: &[String]) -> Result<()> {
    let parsed = parse_run_args(args)?;
    let background = agent::launched_in_background();
    let _lock = if background {
        singleton::acquire()?
    } else {
        acquire_foreground_lock()?
    };
    let started = std::time::Instant::now();
    let mut cfg = Config::load()?;
    let srcs = sources::discover();
    let mut offsets = Offsets::load();
    let spool = Spool::open();

    let (tx, rx) = mpsc::channel();
    let mut watcher = notify::recommended_watcher(move |res| {
        let _ = tx.send(res);
    })
    .context("create fs watcher")?;

    for s in srcs.iter().filter(|s| s.watchable()) {
        // Best-effort: a missing/again-permissioned dir shouldn't kill the daemon.
        let _ = watcher.watch(&s.root, RecursiveMode::Recursive);
    }
    let config_dir = config::config_dir();
    let _ = watcher.watch(&config_dir, RecursiveMode::NonRecursive);

    let tools: Vec<&str> = srcs.iter().map(|s| s.tool).collect();
    let mut workspaces = workspace::WorkspaceIndex::discover(&cfg.search_roots);
    let routes = destination::discover_routes(workspaces.candidates(), &cfg.allow_repos);
    let _ = spool.refresh_routes(&routes);
    let route_count = routes.len();
    log::banner(
        &tools,
        route_count,
        &cfg.allow_repos,
        started.elapsed().as_millis(),
    );
    if srcs.is_empty() {
        log::warn("No Cursor, Claude, Codex, or Devin folders");
    }
    update::warn_if_stale();
    // `update` restarts the LaunchAgent itself. A foreground run restarts here.
    let mut running = (!background).then(update::RunningBinary::current).flatten();
    let (delivery_tx, delivery_handle) = delivery_worker(spool.clone(), parsed.all_logs);

    // Catch up on anything appended while we were stopped, unless the persisted
    // control state says this process must remain idle.
    let mut last_full_scan = None;
    if !cfg.paused {
        scan_and_report_with(
            &cfg,
            &srcs,
            &mut offsets,
            &spool,
            parsed.all_logs,
            &workspaces,
            ScanFiles::Full,
            CaptureQueue::Backlog,
        );
        let _ = delivery_tx.send(());
        last_full_scan = Some(std::time::Instant::now());
    } else {
        log::warn("Paused · run `khotan-observer resume` or open `control`");
    }

    send_heartbeats(
        &cfg,
        &srcs,
        &mut offsets,
        &spool,
        &workspaces,
        background,
        false,
    );
    let mut last_heartbeat_check = std::time::Instant::now();
    let mut last_output = std::time::Instant::now();
    loop {
        let was_paused = cfg.paused;
        if let Ok(next) = Config::load() {
            cfg = next;
        }
        let resumed = was_paused && !cfg.paused;
        let runtime = cfg.throttle.budget();
        let scan_period = Duration::from_secs(cfg.poll_secs).max(runtime.min_scan_interval);
        let elapsed = last_full_scan
            .map(|scan| scan.elapsed())
            .unwrap_or(scan_period);
        let wait = if resumed {
            Duration::from_millis(1)
        } else if cfg.paused {
            Duration::from_secs(1)
        } else {
            scan_period
                .saturating_sub(elapsed)
                .max(Duration::from_millis(1))
        };
        let scan = match rx.recv_timeout(wait) {
            Ok(event) => {
                // Debounce a burst of writes, then coalesce into one scan.
                std::thread::sleep(Duration::from_millis(300));
                let mut paths = event.map(|event| event.paths).unwrap_or_default();
                while let Ok(event) = rx.try_recv() {
                    if let Ok(event) = event {
                        paths.extend(event.paths);
                    }
                }
                if let Ok(next) = Config::load() {
                    cfg = next;
                }
                let now_resumed = was_paused && !cfg.paused;
                if cfg.paused {
                    None
                } else if now_resumed {
                    Some(ScanRequest::Full)
                } else {
                    paths.retain(|path| !path_is_config(path));
                    (!paths.is_empty()).then_some(ScanRequest::Changed(paths))
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Fallback pass: covers missed events and retries the spool.
                (!cfg.paused).then_some(ScanRequest::Full)
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if let Some(scan) = scan {
            let full = matches!(&scan, ScanRequest::Full);
            if full {
                workspaces = workspace::WorkspaceIndex::discover(&cfg.search_roots);
            }
            let queue = if full {
                CaptureQueue::Backlog
            } else {
                CaptureQueue::Live
            };
            let scan_files = match &scan {
                ScanRequest::Full => ScanFiles::Full,
                ScanRequest::Changed(paths) => ScanFiles::Changed(paths),
            };
            if scan_and_report_with(
                &cfg,
                &srcs,
                &mut offsets,
                &spool,
                parsed.all_logs,
                &workspaces,
                scan_files,
                queue,
            ) {
                last_output = std::time::Instant::now();
            }
            let _ = delivery_tx.send(());
            if full {
                last_full_scan = Some(std::time::Instant::now());
            }
        }
        // Paused devices still report, so Khotan shows them paused, not gone.
        if last_heartbeat_check.elapsed() >= HEARTBEAT_CHECK {
            send_heartbeats(
                &cfg,
                &srcs,
                &mut offsets,
                &spool,
                &workspaces,
                background,
                false,
            );
            last_heartbeat_check = std::time::Instant::now();
        }
        if last_output.elapsed() >= IDLE_HEARTBEAT {
            log::idle(offsets.len(), spool.pending());
            last_output = std::time::Instant::now();
        }
        if running
            .as_ref()
            .is_some_and(update::RunningBinary::replaced)
        {
            log::warn("Updated binary installed · restarting");
            let args: Vec<String> = std::env::args().skip(1).collect();
            if let Some(binary) = running.take() {
                let error = binary.restart(&args);
                log::warn(&format!("Restart failed, still on this build · {error:#}"));
            }
        }
    }
    drop(delivery_tx);
    // Do not wait for an in-flight network request on Ctrl-C or `stop`.
    // Dropping the handle lets process shutdown leave any unacknowledged batch
    // on disk for the next run.
    drop(delivery_handle);
    Ok(())
}

fn path_is_config(path: &Path) -> bool {
    let dir = config::config_dir();
    path.parent() == Some(&dir)
}

fn delivery_worker(
    spool: Spool,
    all_logs: bool,
) -> (mpsc::Sender<()>, std::thread::JoinHandle<()>) {
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || loop {
        let cfg = match Config::load() {
            Ok(cfg) => cfg,
            Err(_) => match rx.recv_timeout(Duration::from_secs(5)) {
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Ok(()) | Err(mpsc::RecvTimeoutError::Timeout) => continue,
            },
        };
        let wait = if spool.pending() == 0 {
            Duration::from_secs(30)
        } else {
            cfg.throttle
                .budget()
                .min_scan_interval
                .max(Duration::from_secs(1))
        };
        if !wait_for_delivery(&rx, wait) {
            return;
        }
        let cfg = match Config::load() {
            Ok(cfg) if !cfg.paused => cfg,
            _ => continue,
        };
        if spool.pending() == 0 {
            continue;
        }
        let workspaces = workspace::WorkspaceIndex::discover(&cfg.search_roots);
        report(
            drain_pass(&cfg, &spool, all_logs, &workspaces),
            &cfg.allow_repos,
            all_logs,
        );
    });
    (tx, handle)
}

fn wait_for_delivery(rx: &mpsc::Receiver<()>, wait: Duration) -> bool {
    match rx.recv_timeout(wait) {
        Ok(()) => {
            while rx.try_recv().is_ok() {}
            true
        }
        Err(mpsc::RecvTimeoutError::Timeout) => true,
        Err(mpsc::RecvTimeoutError::Disconnected) => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_and_report_with(
    cfg: &Config,
    srcs: &[sources::Source],
    offsets: &mut Offsets,
    spool: &Spool,
    all_logs: bool,
    workspaces: &workspace::WorkspaceIndex,
    scan: ScanFiles<'_>,
    queue: CaptureQueue,
) -> bool {
    report(
        scan_with_workspaces(
            cfg, srcs, offsets, spool, all_logs, workspaces, scan, queue, false,
        ),
        &cfg.allow_repos,
        all_logs,
    )
}

/// Outcome of one capture + upload pass.
#[derive(Default)]
struct Pass {
    lines: Vec<log::Activity>,
}

#[derive(Clone, Copy)]
enum ScanFiles<'a> {
    Full,
    Changed(&'a [PathBuf]),
}

enum ScanRequest {
    Full,
    Changed(Vec<PathBuf>),
}

#[derive(Clone, Copy)]
enum CaptureQueue {
    Live,
    Backlog,
}

fn activity_key(label: &str, tool: Option<&str>) -> (String, Option<String>) {
    (label.to_string(), tool.map(|tool| tool.to_string()))
}

fn repo_entry<'a>(
    repos: &'a mut BTreeMap<(String, Option<String>), log::Activity>,
    label: &str,
    tool: Option<&str>,
) -> &'a mut log::Activity {
    repos
        .entry(activity_key(label, tool))
        .or_insert_with(|| match tool {
            Some(tool) => log::Activity::with_tool(label, tool),
            None => log::Activity::new(label),
        })
}

/// Put leftover queue counts and delivery failures on the sole activity
/// line for this repo. Split them out when more than one source printed.
fn attach_repo_status(
    repos: &mut BTreeMap<(String, Option<String>), log::Activity>,
    label: &str,
    queued: usize,
    means: Option<(log::Tone, String)>,
) {
    if queued == 0 && means.is_none() {
        return;
    }
    let keys: Vec<_> = repos
        .keys()
        .filter(|(name, _)| name == label)
        .cloned()
        .collect();
    let entry = match keys.as_slice() {
        [key] => repos.get_mut(key).expect("key came from this map"),
        _ => repo_entry(repos, label, None),
    };
    if queued > 0 {
        entry.queued = queued;
    }
    if let Some((tone, means)) = means {
        entry.set_means(tone, means);
    }
}

/// Print one line per workspace that did something. Returns whether it printed.
fn report(pass: Pass, allow: &[String], all_logs: bool) -> bool {
    let lines = log::for_display(pass.lines, allow, all_logs);
    if lines.is_empty() {
        return false;
    }
    log::activities(&lines);
    true
}

fn scan_and_ship(
    cfg: &Config,
    srcs: &[sources::Source],
    offsets: &mut Offsets,
    spool: &Spool,
    all_logs: bool,
) -> Pass {
    let workspaces = workspace::WorkspaceIndex::discover(&cfg.search_roots);
    scan_with_workspaces(
        cfg,
        srcs,
        offsets,
        spool,
        all_logs,
        &workspaces,
        ScanFiles::Full,
        CaptureQueue::Backlog,
        true,
    )
}

#[allow(clippy::too_many_arguments)]
fn scan_with_workspaces(
    cfg: &Config,
    srcs: &[sources::Source],
    offsets: &mut Offsets,
    spool: &Spool,
    all_logs: bool,
    workspaces: &workspace::WorkspaceIndex,
    scan: ScanFiles<'_>,
    queue: CaptureQueue,
    drain_after: bool,
) -> Pass {
    let mut observer: Vec<log::Activity> = Vec::new();
    if matches!(scan, ScanFiles::Full) {
        match spool.quarantine_legacy() {
            Ok(Some(_)) => {
                let mut line = log::Activity::new("queue");
                line.set_means(log::Tone::Warning, "Old pre-route queue was set aside");
                observer.push(line);
            }
            Ok(None) => {}
            Err(_) => {
                let mut line = log::Activity::new("queue");
                line.set_means(log::Tone::Error, "Old pre-route queue could not be moved");
                observer.push(line);
            }
        }
    }

    let files = match scan {
        ScanFiles::Full => capture::collect_new_bounded(
            srcs,
            offsets,
            workspaces,
            &cfg.allow_repos,
            cfg.throttle.budget().max_read_per_file,
        ),
        ScanFiles::Changed(paths) => capture::collect_changed_bounded(
            srcs,
            paths,
            offsets,
            workspaces,
            &cfg.allow_repos,
            cfg.throttle.budget().max_read_per_file,
        ),
    };
    let mut repos: BTreeMap<(String, Option<String>), log::Activity> = BTreeMap::new();
    let mut offsets_changed = false;
    for file in files {
        match &file.route {
            Some(route) => match match queue {
                CaptureQueue::Live => spool.append_live(route, &file.records),
                CaptureQueue::Backlog => spool.append(route, &file.records),
            } {
                Ok(()) => {
                    repo_entry(&mut repos, &route.label, Some(file.tool)).captured +=
                        file.records.len();
                    health::note_captured(file.tool, file.records.len());
                    if file.truncated > 0 {
                        health::note_truncated(file.truncated);
                    }
                    if file.split > 0 {
                        health::note_split(file.split);
                    }
                    offsets.commit(&file);
                    offsets_changed = true;
                }
                Err(_) => {
                    repo_entry(&mut repos, &route.label, Some(file.tool))
                        .set_means(log::Tone::Error, "Disk write to the spool failed");
                }
            },
            None => {
                if file.hold.is_some() {
                    // Report a held file once, and again only when it grows.
                    if offsets.hold(&file) {
                        if let (Some(warn), Some(hold)) = (&file.route_warning, &file.hold) {
                            let entry = repo_entry(&mut repos, &warn.label, Some(&warn.tool));
                            entry.held_bytes += hold.bytes;
                            entry.set_means(log::Tone::Warning, warn.means.clone());
                        }
                    }
                    offsets_changed = true;
                } else if file.advance_unrouted {
                    offsets.commit(&file);
                    offsets_changed = true;
                }
            }
        }
    }
    if offsets_changed && offsets.save().is_err() {
        let mut line = log::Activity::new("observer");
        line.set_means(log::Tone::Error, "Progress file did not write");
        observer.push(line);
    }
    let drained = if drain_after {
        drain_with_workspaces(cfg, spool, all_logs, workspaces)
    } else {
        BTreeMap::new()
    };
    pass_with_delivery(repos, observer, drained, spool)
}

fn drain_pass(
    cfg: &Config,
    spool: &Spool,
    all_logs: bool,
    workspaces: &workspace::WorkspaceIndex,
) -> Pass {
    pass_with_delivery(
        BTreeMap::new(),
        Vec::new(),
        drain_with_workspaces(cfg, spool, all_logs, workspaces),
        spool,
    )
}

fn pass_with_delivery(
    mut repos: BTreeMap<(String, Option<String>), log::Activity>,
    observer: Vec<log::Activity>,
    drained: BTreeMap<String, DrainResult>,
    spool: &Spool,
) -> Pass {
    for (label, uploaded) in &drained {
        for (tool, count) in &uploaded.by_tool {
            if *count > 0 {
                repo_entry(&mut repos, label, Some(tool)).uploaded += count;
            }
        }
    }
    let mut status: BTreeMap<String, (usize, Option<(log::Tone, String)>)> = BTreeMap::new();
    for (label, uploaded) in drained {
        if let Some(means) = uploaded.means {
            status.entry(label).or_insert((0, None)).1 = Some(means);
        }
    }
    for queued in spool.routes() {
        if queued.pending == 0 {
            continue;
        }
        let has_line = repos.keys().any(|(name, _)| name == &queued.route.label)
            || status.contains_key(&queued.route.label);
        if has_line {
            status
                .entry(queued.route.label.clone())
                .or_insert((0, None))
                .0 = queued.pending;
        }
    }
    for (label, (queued, means)) in status {
        attach_repo_status(&mut repos, &label, queued, means);
    }
    let mut lines: Vec<log::Activity> = repos
        .into_values()
        .filter(|line| !line.is_empty())
        .collect();
    lines = log::fold_skips(lines, log::MAX_SKIP_LINES);
    lines.extend(observer);
    Pass { lines }
}

struct DrainResult {
    by_tool: BTreeMap<String, usize>,
    means: Option<(log::Tone, String)>,
}

/// Smallest budget a size refusal may drive a route down to. Below this it is
/// the front record, not the batch, that the server will not take.
const MIN_PAYLOAD_BUDGET: usize = 32 * 1024;
/// `apps/web/lib/ai-capture/schema.ts` accepts at most 200 records per request.
const SERVER_RECORD_LIMIT: usize = 200;

/// One customer's place in the round robin.
struct Lane {
    route: destination::RouteRef,
    /// Bytes this route may put in one request. Halves on a size refusal.
    budget: usize,
    delivered: BTreeMap<String, usize>,
    means: Option<(log::Tone, String)>,
}

/// What one batch did, so the round robin knows what the lane needs next.
enum Turn {
    Sent(BTreeMap<String, usize>),
    Empty,
    /// The server refused the size. Halve the budget and take another turn.
    Smaller,
    /// One record no batch size can carry. Parked, so the queue can move.
    Parked(String),
    Stop(log::Tone, String),
}

/// Give every customer a turn every cycle until the queues empty or the pass
/// budget runs out. Draining one route to the bottom before starting the next
/// starved every customer whose label sorted later.
#[cfg(test)]
fn drain(cfg: &Config, spool: &Spool, all_logs: bool) -> BTreeMap<String, DrainResult> {
    let workspaces = workspace::WorkspaceIndex::discover(&cfg.search_roots);
    drain_with_workspaces(cfg, spool, all_logs, &workspaces)
}

fn drain_with_workspaces(
    cfg: &Config,
    spool: &Spool,
    all_logs: bool,
    workspaces: &workspace::WorkspaceIndex,
) -> BTreeMap<String, DrainResult> {
    let runtime = cfg.throttle.budget();
    let deadline = std::time::Instant::now() + runtime.drain_duration;
    // Live destinations on the machine, used to re-point a queue whose pinned
    // file died at a sibling checkout carrying the same key. The capture pass
    // already built this index, so reuse it instead of walking every root twice.
    let candidates = destination::discover_routes(workspaces.candidates(), &cfg.allow_repos);
    let _ = spool.refresh_routes(&candidates);
    let mut lanes: Vec<Lane> = spool
        .routes()
        .into_iter()
        .filter(|queued| queued_route_allowed(queued, &cfg.allow_repos))
        .map(|queued| Lane {
            route: queued.route,
            budget: runtime.payload_bytes,
            delivered: BTreeMap::new(),
            means: None,
        })
        .collect();

    let mut done: Vec<Lane> = Vec::new();
    let mut cycle = 0usize;
    while !lanes.is_empty() && std::time::Instant::now() < deadline {
        // One batch per route. Constrained profiles process small groups at a
        // time, but every lane still gets a turn before the next cycle.
        let turns = route_turns(cfg, spool, &candidates, &lanes, runtime);

        let mut progress: Vec<log::Activity> = Vec::new();
        let mut active: Vec<Lane> = Vec::new();
        for (mut lane, turn) in lanes.into_iter().zip(turns) {
            let mut keep = true;
            match turn {
                Turn::Sent(by_tool) => {
                    let sent: usize = by_tool.values().sum();
                    for (tool, count) in by_tool {
                        *lane.delivered.entry(tool).or_default() += count;
                    }
                    if cycle > 0 {
                        // The first cycle already reads as the end-of-pass line.
                        // A drain that runs for minutes should not stay silent
                        // until it is over.
                        progress.push(progress_line(&lane, sent, spool.pending_for(&lane.route)));
                    }
                }
                Turn::Empty => keep = false,
                Turn::Smaller => lane.budget = (lane.budget / 2).max(MIN_PAYLOAD_BUDGET),
                Turn::Parked(reason) => {
                    lane.budget = runtime.payload_bytes;
                    lane.means = Some((log::Tone::Warning, reason));
                }
                Turn::Stop(tone, reason) => {
                    lane.means = Some((tone, reason));
                    keep = false;
                }
            }
            if keep {
                active.push(lane);
            } else {
                done.push(lane);
            }
        }
        if !progress.is_empty() {
            log::activities(&log::for_display(progress, &cfg.allow_repos, all_logs));
        }
        lanes = active;
        cycle += 1;
        if !lanes.is_empty() && !runtime.inter_group_delay.is_zero() {
            std::thread::sleep(runtime.inter_group_delay);
        }
    }
    done.extend(lanes);

    for lane in &done {
        health::note_delivered(&lane.route.id, lane.delivered.values().sum());
        if let Some((log::Tone::Error | log::Tone::Warning, reason)) = &lane.means {
            health::note_route_error(&lane.route.id, reason);
        }
    }

    done.into_iter()
        .filter(|lane| !lane.delivered.is_empty() || lane.means.is_some())
        .map(|lane| {
            (
                lane.route.label.clone(),
                DrainResult {
                    by_tool: lane.delivered,
                    means: lane.means,
                },
            )
        })
        .collect()
}

fn queued_route_allowed(queued: &spool::RouteQueue, allow: &[String]) -> bool {
    queued
        .authorization_workspace
        .as_deref()
        .map(|workspace| destination::workspace_allowed(workspace, allow))
        .unwrap_or_else(|| destination::route_allowed(&queued.route, allow))
}

fn route_turns(
    cfg: &Config,
    spool: &Spool,
    candidates: &[destination::RouteRef],
    lanes: &[Lane],
    runtime: throttle::RuntimeBudget,
) -> Vec<Turn> {
    let concurrency = runtime.max_concurrent_routes.max(1).min(lanes.len().max(1));
    let chunks = lanes.chunks(concurrency);
    let chunk_count = chunks.len();
    let mut turns = Vec::with_capacity(lanes.len());
    for (index, chunk) in chunks.enumerate() {
        let mut group = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|lane| scope.spawn(move || one_batch(cfg, spool, candidates, lane)))
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle.join().unwrap_or(Turn::Stop(
                        log::Tone::Error,
                        "An upload thread died".to_string(),
                    ))
                })
                .collect::<Vec<_>>()
        });
        turns.append(&mut group);
        if index + 1 < chunk_count && !runtime.inter_group_delay.is_zero() {
            std::thread::sleep(runtime.inter_group_delay);
        }
    }
    turns
}

/// The key for a queue, and the path to record if the pinned file was replaced.
/// The pinned file is tried first; only when it stops producing credentials does
/// a discovered destination with the same identity stand in for it.
fn resolve_credentials(
    route: &destination::RouteRef,
    candidates: &[destination::RouteRef],
) -> Result<(String, Option<PathBuf>), String> {
    if let Ok(credentials) = destination::read_credentials(route) {
        return Ok((credentials.api_key, None));
    }
    for candidate in candidates {
        let same_repository = match (
            candidate.credential_path.parent(),
            route.credential_path.parent(),
        ) {
            (Some(candidate), Some(route)) => workspace::same_repository(candidate, route),
            _ => false,
        };
        if same_repository && destination::same_identity(candidate, route) {
            if let Ok(credentials) = destination::read_credentials(candidate) {
                return Ok((credentials.api_key, Some(candidate.credential_path.clone())));
            }
        }
    }
    Err("Dest file gone and no repo with the same key was found".to_string())
}

/// One route's turn: send the front of its queue once.
fn one_batch(
    cfg: &Config,
    spool: &Spool,
    candidates: &[destination::RouteRef],
    lane: &Lane,
) -> Turn {
    // Once the budget is at its floor, send one record per request. The next
    // refusal then names the record itself rather than the batch around it,
    // which is the only way a route with an unsendable line keeps moving.
    let max_records = upload_record_limit(cfg.batch, lane.budget);
    let batch = match spool.peek_delivery_batch(&lane.route, max_records, lane.budget) {
        Ok(batch) => batch,
        Err(_) => return Turn::Stop(log::Tone::Error, "A queued file is unreadable".to_string()),
    };
    if batch.records.is_empty() {
        return Turn::Empty;
    }

    // The key that reaches this queue. If the file it was pinned to no longer
    // produces one, deliver through a sibling checkout that carries the same
    // identity rather than stranding the queue behind a repurposed file.
    let (api_key, repointed) = match resolve_credentials(&lane.route, candidates) {
        Ok(pair) => pair,
        Err(reason) => return Turn::Stop(log::Tone::Error, reason),
    };
    if let Some(path) = &repointed {
        let _ = spool.repoint(&lane.route, path);
    }

    // Establish the organization from the key, enforcing any already bound to
    // the queue, and pin it the first time a queue that carried none resolves.
    let org = match uploader::resolve_org(&lane.route, &api_key) {
        uploader::OrgOutcome::Resolved(org) => org,
        uploader::OrgOutcome::Retry(reason) => return Turn::Stop(log::Tone::Warning, reason),
        uploader::OrgOutcome::Blocked(reason) => return Turn::Stop(log::Tone::Error, reason),
    };
    if lane.route.org_id.is_none() {
        let _ = spool.pin_org(&lane.route, &org);
    }

    match uploader::post_batch(&cfg.device_id, &lane.route, &api_key, &org, &batch.records) {
        uploader::Upload::Ok => {
            if spool
                .drop_delivery_front(&lane.route, batch.kind, batch.records.len())
                .is_err()
            {
                return Turn::Stop(
                    log::Tone::Error,
                    "Send worked, local delete failed".to_string(),
                );
            }
            let mut by_tool: BTreeMap<String, usize> = BTreeMap::new();
            for record in &batch.records {
                *by_tool.entry(record.tool.clone()).or_default() += 1;
            }
            Turn::Sent(by_tool)
        }
        uploader::Upload::TooLarge(reason) => {
            if batch.records.len() > 1 {
                return Turn::Smaller;
            }
            // A single record the server refuses at any size. Park it, or the
            // whole customer queue stops behind one line.
            match spool.quarantine_front(&lane.route, batch.kind) {
                Ok(()) => Turn::Parked(format!("One record was too big to send · {reason}")),
                Err(_) => Turn::Stop(log::Tone::Error, reason),
            }
        }
        uploader::Upload::Backpressure {
            reason,
            retry_after,
        } => {
            if batch.records.len() > 1 && lane.budget > MIN_PAYLOAD_BUDGET {
                // Khotan is reachable but struggling with this request size.
                // A short pause plus the existing binary search on payload
                // size makes progress without hammering the endpoint.
                std::thread::sleep(retry_after.unwrap_or(Duration::from_millis(500)));
                Turn::Smaller
            } else {
                Turn::Stop(log::Tone::Warning, reason)
            }
        }
        uploader::Upload::Retry(reason) => Turn::Stop(log::Tone::Warning, reason),
        uploader::Upload::Blocked(reason) => Turn::Stop(log::Tone::Error, reason),
    }
}

fn upload_record_limit(configured: usize, byte_budget: usize) -> usize {
    if byte_budget <= MIN_PAYLOAD_BUDGET {
        1
    } else {
        configured.min(SERVER_RECORD_LIMIT)
    }
}

/// What one route has delivered so far, printed while the drain is still going.
fn progress_line(lane: &Lane, sent: usize, queued: usize) -> log::Activity {
    let mut line = log::Activity::new(lane.route.label.as_str());
    line.uploaded = sent;
    line.queued = queued;
    line
}

fn docs_cmd(args: &[String]) -> Result<()> {
    match args {
        [] => {
            docs::print();
            Ok(())
        }
        [flag] if flag == "--write" => {
            let path = docs::write()?;
            println!("docs: {}", path.display());
            Ok(())
        }
        _ => anyhow::bail!("usage: khotan-observer docs [--write]"),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct ReceiveArgs {
    bind: String,
    dir: PathBuf,
    token: Option<String>,
}

fn parse_receive_args(args: &[String]) -> Result<ReceiveArgs> {
    let mut bind = None;
    let mut dir = None;
    let mut token = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--bind" => {
                bind = args.get(i + 1).cloned();
                i += 2;
            }
            "--dir" => {
                dir = args.get(i + 1).map(PathBuf::from);
                i += 2;
            }
            "--token" => {
                token = args.get(i + 1).cloned();
                i += 2;
            }
            other => anyhow::bail!("unknown flag: {other}"),
        }
    }
    Ok(ReceiveArgs {
        bind: bind.unwrap_or_else(|| "127.0.0.1:8787".into()),
        dir: dir.unwrap_or_else(receiver::default_inbox),
        token,
    })
}

fn receive_cmd(args: &[String]) -> Result<()> {
    let parsed = parse_receive_args(args)?;
    let token = match parsed.token {
        Some(t) if !t.is_empty() => t,
        _ => Config::load()
            .ok()
            .and_then(|c| c.token)
            .context("token required — pass --token explicitly")?,
    };
    if token.is_empty() {
        anyhow::bail!("token is required");
    }
    receiver::serve(receiver::ReceiveOpts {
        bind: parsed.bind,
        dir: parsed.dir,
        token,
    })
}

#[derive(Debug, PartialEq, Eq)]
struct ReadArgs {
    dir: PathBuf,
    tool: Option<String>,
    project: Option<String>,
    session: Option<String>,
    thread: Option<String>,
    device: Option<String>,
    limit: usize,
    raw: bool,
}

fn parse_read_args(args: &[String]) -> Result<ReadArgs> {
    let mut dir = None;
    let mut tool = None;
    let mut project = None;
    let mut session = None;
    let mut thread = None;
    let mut device = None;
    let mut limit = None;
    let mut raw = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                dir = args.get(i + 1).map(PathBuf::from);
                i += 2;
            }
            "--tool" => {
                tool = args.get(i + 1).cloned();
                i += 2;
            }
            "--project" => {
                project = args.get(i + 1).cloned();
                i += 2;
            }
            "--session" => {
                session = args.get(i + 1).cloned();
                i += 2;
            }
            "--thread" => {
                thread = args.get(i + 1).cloned();
                i += 2;
            }
            "--device" => {
                device = args.get(i + 1).cloned();
                i += 2;
            }
            "--limit" => {
                let raw = args
                    .get(i + 1)
                    .context("--limit requires a positive integer")?;
                limit = Some(
                    raw.parse::<usize>()
                        .context("--limit requires a positive integer")?,
                );
                i += 2;
            }
            "--raw" => {
                raw = true;
                i += 1;
            }
            other => anyhow::bail!("unknown flag: {other}"),
        }
    }
    Ok(ReadArgs {
        dir: dir.unwrap_or_else(receiver::default_inbox),
        tool,
        project,
        session,
        thread,
        device,
        limit: limit.unwrap_or(50),
        raw,
    })
}

fn read_cmd(args: &[String]) -> Result<()> {
    let parsed = parse_read_args(args)?;
    reader::run(reader::ReadOpts {
        dir: parsed.dir,
        filter: store::ReadFilter {
            device_id: parsed.device,
            tool: parsed.tool,
            project: parsed.project,
            session_id: parsed.session,
            thread_id: parsed.thread,
        },
        limit: parsed.limit,
        raw: parsed.raw,
    })
}

/// Permanently discard records that have not yet reached the ingest endpoint.
/// Give up on held chats on purpose. Until this runs, a chat whose repo is not
/// allowed or has no destination file stays recoverable from its transcript.
fn discard_held(args: &[String]) -> Result<()> {
    if args != ["--yes"] {
        anyhow::bail!(
            "refusing to discard held chats; rerun with `khotan-observer discard-held --yes`"
        );
    }
    let _lock = singleton::acquire()?;
    let mut offsets = Offsets::load();
    let (files, bytes) = offsets.discard_held();
    offsets.save()?;
    println!(
        "discarded {files} held file(s), {} that will never be sent",
        log::human_bytes(bytes)
    );
    Ok(())
}

fn clear_queue(args: &[String]) -> Result<()> {
    if args != ["--yes"] {
        anyhow::bail!(
            "refusing to discard queued records; rerun with `khotan-observer clear-queue --yes`"
        );
    }
    let _lock = singleton::acquire()?;
    let count = Spool::open().clear()?;
    println!("cleared {count} queued record(s)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn s(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    fn stamp() -> u128 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    }

    /// A customer endpoint that answers the identity check once, then accepts
    /// `ingests` batches, writing the label of every batch it takes into the
    /// shared arrival order.
    fn spawn_customer(
        label: &'static str,
        org_id: String,
        ingests: usize,
        order: Arc<Mutex<Vec<&'static str>>>,
    ) -> (String, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            for _ in 0..ingests + 1 {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut data = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let Ok(count) = stream.read(&mut chunk) else {
                        return;
                    };
                    if count == 0 {
                        break;
                    }
                    data.extend_from_slice(&chunk[..count]);
                    if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&data[..end + 4]);
                        let length = headers
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        if data.len() >= end + 4 + length {
                            break;
                        }
                    }
                }
                let request = String::from_utf8_lossy(&data).to_string();
                if request.starts_with("POST /ingest") {
                    order.lock().unwrap().push(label);
                    let _ = write!(
                        stream,
                        "HTTP/1.1 204 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                } else {
                    let body = format!("{{\"organizationId\":\"{org_id}\"}}");
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            }
        });
        (origin, handle)
    }

    fn customer_route(root: &Path, label: &'static str, origin: &str) -> destination::RouteRef {
        let repo = root.join(label);
        std::fs::create_dir_all(&repo).unwrap();
        let env_path = repo.join("env.khotan.local");
        std::fs::write(
            &env_path,
            format!(
                "KHOTAN_API_URL='{origin}'\nKHOTAN_API_KEY='test-secret-key'\nKHOTAN_ORG_ID='org-{label}'\n"
            ),
        )
        .unwrap();
        destination::RouteRef {
            id: format!("route-{label}"),
            org_id: Some(format!("org-{label}")),
            api_url: origin.to_string(),
            key_fingerprint: Some(destination::key_fingerprint("test-secret-key")),
            credential_path: env_path,
            label: label.to_string(),
        }
    }

    fn queued(line: &str) -> record::Record {
        record::Record {
            schema: "v1".into(),
            tool: "cursor".into(),
            project: "customer".into(),
            session_id: "session".into(),
            thread_id: None,
            agent_role: None,
            seq: None,
            captured_at_ms: 1,
            line: line.into(),
            ..Default::default()
        }
    }

    /// Records every request body by path. Answers the identity check with
    /// `org_id` and everything else with 202.
    type Requests = Arc<Mutex<Vec<(String, String)>>>;

    fn spawn_recorder(org_id: &'static str) -> (String, Requests) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut data = Vec::new();
                let mut chunk = [0u8; 65536];
                let (head_end, length) = loop {
                    let Ok(count) = stream.read(&mut chunk) else {
                        return;
                    };
                    if count == 0 {
                        return;
                    }
                    data.extend_from_slice(&chunk[..count]);
                    if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&data[..end]).to_lowercase();
                        let length = headers
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        break (end + 4, length);
                    }
                };
                while data.len() < head_end + length {
                    let Ok(count) = stream.read(&mut chunk) else {
                        return;
                    };
                    if count == 0 {
                        break;
                    }
                    data.extend_from_slice(&chunk[..count]);
                }
                let head = String::from_utf8_lossy(&data[..head_end]).to_string();
                let path = head.split_whitespace().nth(1).unwrap_or("").to_string();
                let body = String::from_utf8_lossy(&data[head_end..]).to_string();
                log.lock().unwrap().push((path.clone(), body));
                let reply = if path == "/api/v1/me" {
                    format!("{{\"organizationId\":\"{org_id}\"}}")
                } else {
                    "{\"accepted\":1,\"duplicates\":0}".to_string()
                };
                let status = if path == "/api/v1/me" {
                    "200 OK"
                } else {
                    "202 Accepted"
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        (origin, seen)
    }

    /// End to end: one customer checkout, a session from each supported
    /// harness, through capture, the spool, upload, and the heartbeat. This is
    /// the check behind the capture matrix in README.md.
    #[test]
    fn every_harness_arrives_with_git_context_lineage_and_a_heartbeat() {
        let temp = std::env::temp_dir().join(format!("hmc-e2e-{}", stamp()));
        let (origin, seen) = spawn_recorder("org-e2e");
        let workspace = temp.join("customer");
        let sha = "0123456789abcdef0123456789abcdef01234567";
        std::fs::create_dir_all(workspace.join(".git/refs/heads")).unwrap();
        std::fs::write(workspace.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(workspace.join(".git/refs/heads/main"), format!("{sha}\n")).unwrap();
        std::fs::write(
            workspace.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:acme/customer.git\n",
        )
        .unwrap();
        std::fs::write(
            workspace.join("env.khotan.local"),
            format!(
                "KHOTAN_API_URL='{origin}'\nKHOTAN_API_KEY='e2e-key'\nKHOTAN_ORG_ID='org-e2e'\n"
            ),
        )
        .unwrap();
        let ws = workspace.display().to_string();

        // Claude Code from T3 Code, plus a subagent.
        let claude = temp.join("claude/projects");
        let claude_dir = claude.join(workspace::encoded_path(&workspace, "claude"));
        std::fs::create_dir_all(claude_dir.join("c-root/subagents")).unwrap();
        let claude_line = |entry: &str| {
            format!("{{\"type\":\"user\",\"entrypoint\":\"{entry}\",\"cwd\":\"{ws}\",\"gitBranch\":\"main\",\"sessionId\":\"c-root\"}}\n")
        };
        std::fs::write(claude_dir.join("c-root.jsonl"), claude_line("t3-code")).unwrap();
        std::fs::write(
            claude_dir.join("c-root/subagents/agent-1.jsonl"),
            claude_line("t3-code"),
        )
        .unwrap();
        // Codex CLI, plus a spawned subagent.
        let codex = temp.join("codex/sessions");
        std::fs::create_dir_all(codex.join("2026/12/25")).unwrap();
        let meta = |id: &str, source: &str| {
            format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"cwd\":\"{ws}\",\"originator\":\"codex_cli_rs\",\"source\":{source},\"git\":{{\"branch\":\"main\",\"commit_hash\":\"{sha}\"}}}}}}\n")
        };
        std::fs::write(
            codex.join("2026/12/25/rollout-a-x-root.jsonl"),
            meta("x-root", "\"cli\""),
        )
        .unwrap();
        std::fs::write(
            codex.join("2026/12/25/rollout-b-x-kid.jsonl"),
            meta(
                "x-kid",
                "{\"subagent\":{\"thread_spawn\":{\"parent_thread_id\":\"x-root\"}}}",
            ),
        )
        .unwrap();
        // Cursor.
        let cursor = temp.join("cursor/projects");
        let cursor_file = cursor
            .join(workspace::encoded_path(&workspace, "cursor"))
            .join("agent-transcripts/k/k.jsonl");
        std::fs::create_dir_all(cursor_file.parent().unwrap()).unwrap();
        std::fs::write(&cursor_file, "{\"role\":\"user\"}\n").unwrap();

        let srcs = vec![
            sources::Source {
                tool: "claude",
                root: claude,
            },
            sources::Source {
                tool: "codex",
                root: codex,
            },
            sources::Source {
                tool: "cursor",
                root: cursor,
            },
        ];
        let mut cfg = Config::fresh("device-e2e".into());
        cfg.allow_repos = vec!["customer".into()];
        cfg.search_roots = vec![temp.clone()];
        let workspaces = workspace::WorkspaceIndex::from_candidates(vec![workspace.clone()]);
        let spool = Spool::at(temp.join("state"));
        let mut offsets = Offsets::empty_at(&temp.join("state"));
        scan_with_workspaces(
            &cfg,
            &srcs,
            &mut offsets,
            &spool,
            false,
            &workspaces,
            ScanFiles::Full,
            CaptureQueue::Backlog,
            true,
        );
        assert_eq!(spool.pending(), 0, "everything was delivered");
        let failures = health::maybe_send(&cfg, &srcs, &offsets, &spool, &workspaces, true, true);
        assert!(failures.is_empty(), "{failures:?}");

        let seen = seen.lock().unwrap().clone();
        let mut records: Vec<serde_json::Value> = Vec::new();
        for (path, body) in seen.iter().filter(|(path, _)| path == "/ingest") {
            let batch: serde_json::Value = serde_json::from_str(body).unwrap();
            assert_eq!(batch["organization_id"], "org-e2e", "{path}");
            records.extend(batch["records"].as_array().unwrap().iter().cloned());
        }
        assert_eq!(records.len(), 5);
        for record in &records {
            assert_eq!(record["schema"], "v4");
            assert_eq!(record["branch"], "main", "{record}");
            assert_eq!(record["commit"], sha, "{record}");
            assert_eq!(
                record["remote"], "git@github.com:acme/customer.git",
                "{record}"
            );
        }
        let by_session = |id: &str| {
            records
                .iter()
                .find(|r| r["session_id"] == id)
                .unwrap_or_else(|| panic!("no record for {id}"))
                .clone()
        };
        assert_eq!(by_session("c-root")["harness"], "t3-code");
        assert_eq!(by_session("agent-1")["parent_session_id"], "c-root");
        assert_eq!(by_session("agent-1")["agent_role"], "subagent");
        assert_eq!(by_session("rollout-a-x-root")["harness"], "codex-cli");
        let kid = by_session("rollout-b-x-kid");
        assert_eq!(kid["agent_role"], "subagent");
        assert_eq!(kid["parent_session_id"], "rollout-a-x-root");
        assert_eq!(kid["thread_id"], "rollout-a-x-root");
        assert_eq!(by_session("k")["harness"], "cursor");

        let (_, heartbeat) = seen
            .iter()
            .find(|(path, _)| path == "/api/v1/observer/heartbeat")
            .expect("a heartbeat was sent");
        let heartbeat: serde_json::Value = serde_json::from_str(heartbeat).unwrap();
        assert_eq!(heartbeat["device_id"], "device-e2e");
        assert_eq!(heartbeat["organization_id"], "org-e2e");
        assert_eq!(heartbeat["route"]["pending"], 0);
        assert!(heartbeat["last_delivery_ms"].as_u64().is_some());
        let tools: Vec<&str> = heartbeat["sources"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["tool"].as_str())
            .collect();
        assert!(
            ["claude", "codex", "cursor"]
                .iter()
                .all(|t| tools.contains(t)),
            "{tools:?}"
        );
        let text = heartbeat.to_string();
        assert!(!text.contains("customer"), "no repository names: {text}");
        assert!(!text.contains("e2e-key"), "no key");
        let _ = std::fs::remove_dir_all(temp);
    }

    #[test]
    fn delivery_wakeup_does_not_wait_for_the_retry_timer() {
        let (tx, rx) = mpsc::channel();
        tx.send(()).unwrap();
        let started = std::time::Instant::now();
        assert!(wait_for_delivery(&rx, Duration::from_secs(30)));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn upload_record_count_never_exceeds_the_ingest_contract() {
        assert_eq!(upload_record_limit(2_000, 900 * 1024), 200);
        assert_eq!(upload_record_limit(50, 900 * 1024), 50);
        assert_eq!(upload_record_limit(2_000, MIN_PAYLOAD_BUDGET), 1);
    }

    #[test]
    fn refreshed_credentials_do_not_replace_queue_authorization() {
        let queued = spool::RouteQueue {
            route: destination::RouteRef {
                id: "route".into(),
                org_id: Some("org".into()),
                api_url: "https://example.com".into(),
                key_fingerprint: Some(1),
                credential_path: PathBuf::from("/tmp/allowed/env.khotan.local"),
                label: "allowed".into(),
            },
            pending: 1,
            authorization_workspace: Some(PathBuf::from("/tmp/revoked")),
        };
        assert!(!queued_route_allowed(&queued, &["allowed".into()]));
        assert!(queued_route_allowed(&queued, &["revoked".into()]));
    }

    /// The bug this replaced: routes were drained one at a time in label order,
    /// so a customer that never emptied kept every later customer at zero.
    #[test]
    fn every_route_gets_a_turn_before_the_first_one_finishes() {
        let root = std::env::temp_dir().join(format!("hmc-drain-{}", stamp()));
        std::fs::create_dir_all(&root).unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let (first_origin, first_server) = spawn_customer(
            "aaa-sorts-first",
            "org-aaa-sorts-first".into(),
            3,
            Arc::clone(&order),
        );
        let (last_origin, last_server) = spawn_customer(
            "zzz-sorts-last",
            "org-zzz-sorts-last".into(),
            1,
            Arc::clone(&order),
        );
        let first = customer_route(&root, "aaa-sorts-first", &first_origin);
        let last = customer_route(&root, "zzz-sorts-last", &last_origin);

        let spool = Spool::at(root.join("state"));
        spool
            .append(
                &first,
                &[
                    queued("a"),
                    queued("b"),
                    queued("c"),
                    queued("d"),
                    queued("e"),
                    queued("f"),
                ],
            )
            .unwrap();
        spool.append(&last, &[queued("z"), queued("y")]).unwrap();

        let cfg = Config {
            endpoint: None,
            token: None,
            device_id: "device".into(),
            poll_secs: 45,
            batch: 2,
            paused: false,
            throttle: throttle::ThrottleProfile::Fast,
            search_roots: vec![root.clone()],
            allow_repos: vec!["aaa-sorts-first".into(), "zzz-sorts-last".into()],
            claude_config_dirs: Vec::new(),
            codex_homes: Vec::new(),
        };
        let drained = drain(&cfg, &spool, false);

        first_server.join().unwrap();
        last_server.join().unwrap();
        let order = order.lock().unwrap().clone();
        let last_batch_of_first = order
            .iter()
            .rposition(|label| *label == "aaa-sorts-first")
            .unwrap();
        let only_batch_of_last = order
            .iter()
            .position(|label| *label == "zzz-sorts-last")
            .unwrap();
        assert!(
            only_batch_of_last < last_batch_of_first,
            "the later label waited for the earlier one to empty: {order:?}"
        );
        assert_eq!(drained["aaa-sorts-first"].by_tool["cursor"], 6);
        assert_eq!(drained["zzz-sorts-last"].by_tool["cursor"], 2);
        assert_eq!(spool.pending(), 0);
        let _ = std::fs::remove_dir_all(root);
    }

    fn read_meta(state: &Path, id: &str) -> serde_json::Value {
        let raw = std::fs::read_to_string(state.join("spool").join(id).join("route.json")).unwrap();
        serde_json::from_str(&raw).unwrap()
    }

    #[test]
    fn a_route_with_no_declared_org_pins_the_one_the_key_resolves_to() {
        let root = std::env::temp_dir().join(format!("hmc-pin-{}", stamp()));
        std::fs::create_dir_all(&root).unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let (origin, server) = spawn_customer("pin-me", "org-resolved".into(), 1, order);
        let mut route = customer_route(&root, "pin-me", &origin);
        // The destination declared no organization when the queue was created.
        route.org_id = None;

        let state = root.join("state");
        let spool = Spool::at(state.clone());
        spool.append(&route, &[queued("a")]).unwrap();

        let cfg = Config {
            endpoint: None,
            token: None,
            device_id: "device".into(),
            poll_secs: 45,
            batch: 200,
            paused: false,
            throttle: throttle::ThrottleProfile::Fast,
            search_roots: vec![root.clone()],
            allow_repos: vec!["pin-me".into()],
            claude_config_dirs: Vec::new(),
            codex_homes: Vec::new(),
        };
        let drained = drain(&cfg, &spool, false);

        server.join().unwrap();
        assert_eq!(drained["pin-me"].by_tool["cursor"], 1);
        assert_eq!(spool.pending(), 0);
        // The endpoint's organization was pinned into the queue's metadata.
        let meta = read_meta(&state, "route-pin-me");
        assert_eq!(meta["route"]["org_id"].as_str(), Some("org-resolved"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_declared_org_that_the_key_contradicts_blocks_and_keeps_the_records() {
        let root = std::env::temp_dir().join(format!("hmc-declared-{}", stamp()));
        std::fs::create_dir_all(&root).unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        // customer_route declares org-declared-mismatch; the key resolves to another.
        let (origin, server) = spawn_customer("declared-mismatch", "org-other".into(), 0, order);
        let route = customer_route(&root, "declared-mismatch", &origin);

        let state = root.join("state");
        let spool = Spool::at(state.clone());
        spool.append(&route, &[queued("a")]).unwrap();

        let cfg = Config {
            endpoint: None,
            token: None,
            device_id: "device".into(),
            poll_secs: 45,
            batch: 200,
            paused: false,
            throttle: throttle::ThrottleProfile::Fast,
            search_roots: vec![root.clone()],
            allow_repos: vec!["declared-mismatch".into()],
            claude_config_dirs: Vec::new(),
            codex_homes: Vec::new(),
        };
        let drained = drain(&cfg, &spool, false);

        server.join().unwrap();
        assert!(drained["declared-mismatch"].means.is_some());
        assert!(drained["declared-mismatch"].by_tool.is_empty());
        assert_eq!(spool.pending(), 1, "the records stay queued");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_key_swapped_after_pinning_blocks_rather_than_delivering_to_the_new_org() {
        let root = std::env::temp_dir().join(format!("hmc-pinned-{}", stamp()));
        std::fs::create_dir_all(&root).unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let (origin, server) = spawn_customer("pinned", "org-endpoint".into(), 0, order);
        let mut route = customer_route(&root, "pinned", &origin);
        route.org_id = None;

        let state = root.join("state");
        let spool = Spool::at(state.clone());
        spool.append(&route, &[queued("a")]).unwrap();
        // An earlier pass pinned a different organization to this queue.
        spool.pin_org(&route, "org-was-pinned").unwrap();

        let cfg = Config {
            endpoint: None,
            token: None,
            device_id: "device".into(),
            poll_secs: 45,
            batch: 200,
            paused: false,
            throttle: throttle::ThrottleProfile::Fast,
            search_roots: vec![root.clone()],
            allow_repos: vec!["pinned".into()],
            claude_config_dirs: Vec::new(),
            codex_homes: Vec::new(),
        };
        let drained = drain(&cfg, &spool, false);

        server.join().unwrap();
        assert!(drained["pinned"].means.is_some());
        assert_eq!(spool.pending(), 1, "records stay behind the mismatch");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_repurposed_file_delivers_through_a_sibling_that_holds_the_same_key() {
        let root = std::env::temp_dir().join(format!("hmc-repoint-{}", stamp()));
        std::fs::create_dir_all(&root).unwrap();
        let order = Arc::new(Mutex::new(Vec::new()));
        let (origin, server) = spawn_customer("acme", "org-acme".into(), 1, Arc::clone(&order));

        // The file the queue was pinned to, now repurposed: no Khotan keys left.
        let dead_repo = root
            .join("conductor")
            .join("workspaces")
            .join("acme")
            .join("dead");
        std::fs::create_dir_all(&dead_repo).unwrap();
        let dead_env = dead_repo.join("env.khotan.local");
        std::fs::write(&dead_env, "SOME_OTHER_TOOL=1\n").unwrap();

        // A sibling checkout that still carries the same origin and key.
        let live_repo = root.join("acme");
        std::fs::create_dir_all(live_repo.join(".git")).unwrap();
        std::fs::write(
            dead_repo.join(".git"),
            format!("gitdir: {}/.git/worktrees/dead\n", live_repo.display()),
        )
        .unwrap();
        let live_env = live_repo.join("env.khotan.local");
        std::fs::write(
            &live_env,
            format!(
                "KHOTAN_API_URL='{origin}'\nKHOTAN_API_KEY='shared-key'\nKHOTAN_ORG_ID='org-acme'\n"
            ),
        )
        .unwrap();

        // A queue pinned to the dead file, identified by the shared key.
        let queue_route = destination::RouteRef {
            id: "acme-queue".into(),
            org_id: Some("org-acme".into()),
            api_url: origin.clone(),
            key_fingerprint: Some(destination::key_fingerprint("shared-key")),
            credential_path: dead_env.clone(),
            label: "acme-dead".into(),
        };
        let state = root.join("state");
        let spool = Spool::at(state.clone());
        spool.append(&queue_route, &[queued("stranded")]).unwrap();

        let cfg = Config {
            endpoint: None,
            token: None,
            device_id: "device".into(),
            poll_secs: 45,
            batch: 200,
            paused: false,
            throttle: throttle::ThrottleProfile::Fast,
            search_roots: vec![root.clone()],
            allow_repos: vec!["acme".into()],
            claude_config_dirs: Vec::new(),
            codex_homes: Vec::new(),
        };
        let drained = drain(&cfg, &spool, false);

        server.join().unwrap();
        assert_eq!(drained["acme"].by_tool["cursor"], 1);
        assert_eq!(spool.pending(), 0, "the stranded record was delivered");
        // The queue now points at the live sibling's file.
        let meta = read_meta(&state, "acme-queue");
        assert_eq!(meta["route"]["credential_path"].as_str(), live_env.to_str());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_queue_with_no_working_file_reports_a_reason_and_keeps_its_records() {
        let dead = destination::RouteRef {
            id: "q".into(),
            org_id: Some("org".into()),
            api_url: "https://acme.example".into(),
            key_fingerprint: Some(destination::key_fingerprint("shared-key")),
            credential_path: PathBuf::from("/nonexistent/dead.env"),
            label: "acme".into(),
        };
        // A candidate at the same origin, but a different key: not a match.
        let stranger = destination::RouteRef {
            id: "other".into(),
            org_id: Some("org".into()),
            api_url: "https://acme.example".into(),
            key_fingerprint: Some(destination::key_fingerprint("different-key")),
            credential_path: PathBuf::from("/nonexistent/other.env"),
            label: "other".into(),
        };
        let outcome = resolve_credentials(&dead, &[stranger]);
        assert!(outcome.is_err(), "nothing matches, so the queue is blocked");
    }

    #[test]
    fn parse_configure_defaults() {
        let parsed = parse_configure_args(&s(&[])).unwrap();
        assert_eq!(parsed.allow_repos, None);
    }

    #[test]
    fn parse_configure_allow_repos() {
        let parsed = parse_configure_args(&s(&[
            "--allow-repo",
            "podium-automation",
            "--allow-repo",
            "chief-nutrition",
        ]))
        .unwrap();
        assert_eq!(
            parsed.allow_repos,
            Some(vec![
                "podium-automation".to_string(),
                "chief-nutrition".to_string()
            ])
        );
    }

    #[test]
    fn parse_configure_add_and_remove() {
        let parsed = parse_configure_args(&s(&[
            "--add-repo",
            "alpha",
            "--remove-repo",
            "beta",
            "--add-repo",
            "gamma",
        ]))
        .unwrap();
        assert_eq!(parsed.allow_repos, None);
        assert_eq!(parsed.add_repos, vec!["alpha", "gamma"]);
        assert_eq!(parsed.remove_repos, vec!["beta"]);
    }

    #[test]
    fn parse_configure_rejects_replace_mixed_with_adjust() {
        let err =
            parse_configure_args(&s(&["--allow-repo", "alpha", "--add-repo", "beta"])).unwrap_err();
        assert!(err.to_string().contains("--allow-repo"), "{err}");
    }

    #[test]
    fn adjusting_the_list_adds_removes_and_no_ops_without_disturbing_the_rest() {
        let existing = vec!["one".to_string(), "two".to_string(), "three".to_string()];
        // Add one to a list of three: four entries, the original three intact.
        let added = next_allow_repos(
            &existing,
            &ConfigureArgs {
                add_repos: vec!["four".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(added, vec!["one", "two", "three", "four"]);
        // Remove one: only that entry is gone.
        let removed = next_allow_repos(
            &existing,
            &ConfigureArgs {
                remove_repos: vec!["two".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(removed, vec!["one", "three"]);
        // Both in one command.
        let both = next_allow_repos(
            &existing,
            &ConfigureArgs {
                add_repos: vec!["four".into()],
                remove_repos: vec!["one".into()],
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(both, vec!["two", "three", "four"]);
        // A duplicate add and an absent remove each change nothing.
        assert_eq!(merge_allow(&existing, &["TWO".into()], &[]), existing);
        assert_eq!(merge_allow(&existing, &[], &["absent".into()]), existing);
    }

    #[test]
    fn the_replace_form_still_replaces() {
        let existing = vec!["one".to_string(), "two".to_string()];
        let replaced = next_allow_repos(
            &existing,
            &ConfigureArgs {
                allow_repos: Some(vec!["only".into()]),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(replaced, vec!["only"]);
        // No list flags: the picker decides, so nothing is returned here.
        assert_eq!(next_allow_repos(&existing, &ConfigureArgs::default()), None);
    }

    #[test]
    fn parse_configure_rejects_preset_flags() {
        let err = parse_configure_args(&s(&["--poll", "30"])).unwrap_err();
        assert!(err.to_string().contains("presets"));
    }

    #[test]
    fn parse_configure_rejects_unknown_flag() {
        let err = parse_configure_args(&s(&["--nope"])).unwrap_err();
        assert!(err.to_string().contains("unknown flag"));
    }

    #[test]
    fn parse_run_defaults_to_allowed_repos_only() {
        assert_eq!(
            parse_run_args(&s(&[])).unwrap(),
            RunArgs { all_logs: false }
        );
    }

    #[test]
    fn parse_run_all_logs() {
        assert_eq!(
            parse_run_args(&s(&["--all-logs"])).unwrap(),
            RunArgs { all_logs: true }
        );
    }

    #[test]
    fn parse_run_rejects_unknown_flag() {
        let err = parse_run_args(&s(&["--verbose"])).unwrap_err();
        assert!(err.to_string().contains("unknown flag"));
    }

    fn repos(paths: &[&str]) -> Vec<Found> {
        paths
            .iter()
            .map(|path| Found {
                path: PathBuf::from(path),
                blocked: None,
            })
            .collect()
    }

    fn blocked(path: &str, reason: &str) -> Found {
        Found {
            path: PathBuf::from(path),
            blocked: Some(reason.to_string()),
        }
    }

    #[test]
    fn discovered_repos_start_checked_when_they_are_already_allowed() {
        let found = repos(&["/Users/a/Developer/podium", "/Users/a/Developer/chief"]);
        let rows = build_choices(&found, &["podium".into()]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].label, "podium");
        assert!(rows[0].selected);
        assert!(!rows[1].selected);
        assert_eq!(picker::selected_entries(&rows), vec!["podium"]);
    }

    #[test]
    fn saving_never_drops_an_allowed_repo_the_scan_missed() {
        let found = repos(&["/Users/a/Developer/podium"]);
        let rows = build_choices(&found, &["podium".into(), "retired-repo".into()]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].label, "retired-repo");
        assert!(rows[1].selected);
        assert_eq!(rows[1].detail, "selected, but no destination found");
        assert_eq!(
            picker::selected_entries(&rows),
            vec!["podium", "retired-repo"]
        );
    }

    #[test]
    fn a_shared_folder_name_is_written_as_a_full_path() {
        let found = repos(&["/Users/a/Developer/api", "/Users/a/code/api"]);
        let rows = build_choices(&found, &[]);
        assert_eq!(rows[0].entry, "/Users/a/Developer/api");
        assert_eq!(rows[1].entry, "/Users/a/code/api");
    }

    #[test]
    fn a_unique_folder_name_is_written_as_a_bare_name() {
        let found = repos(&["/Users/a/Developer/podium"]);
        assert_eq!(build_choices(&found, &[])[0].entry, "podium");
    }

    #[test]
    fn an_existing_absolute_entry_keeps_its_exact_text() {
        let found = repos(&["/Users/a/Developer/podium"]);
        let rows = build_choices(&found, &["/Users/a/Developer/podium".into()]);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].selected);
        assert_eq!(rows[0].entry, "/Users/a/Developer/podium");
    }

    #[test]
    fn a_broken_destination_file_shows_its_reason_instead_of_vanishing() {
        let mut found = repos(&["/Users/a/Developer/podium"]);
        found.push(blocked("/Users/a/Developer/typo", "missing KHOTAN_ORG_ID"));
        let rows = build_choices(&found, &[]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].label, "typo");
        assert_eq!(rows[1].detail, "missing KHOTAN_ORG_ID");
        assert!(rows[1].disabled);
        assert!(!rows[1].selected);
    }

    #[test]
    fn a_selected_repo_stays_tickable_after_its_destination_breaks() {
        let found = vec![blocked(
            "/Users/a/Developer/podium",
            "missing KHOTAN_API_KEY",
        )];
        let rows = build_choices(&found, &["podium".into()]);
        assert!(rows[0].selected);
        assert!(!rows[0].disabled);
        assert_eq!(rows[0].detail, "missing KHOTAN_API_KEY");
        assert_eq!(picker::selected_entries(&rows), vec!["podium"]);
    }

    #[test]
    fn blank_allowlist_entries_do_not_become_rows() {
        let rows = build_choices(&repos(&["/Users/a/Developer/podium"]), &["".into()]);
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].selected);
    }

    #[test]
    fn parse_receive_defaults() {
        let parsed = parse_receive_args(&s(&[])).unwrap();
        assert_eq!(parsed.bind, "127.0.0.1:8787");
        assert!(parsed.token.is_none());
        assert!(parsed.dir.ends_with("inbox"));
    }

    #[test]
    fn parse_receive_flags() {
        let parsed = parse_receive_args(&s(&[
            "--bind",
            "127.0.0.1:9000",
            "--dir",
            "/tmp/inbox",
            "--token",
            "t",
        ]))
        .unwrap();
        assert_eq!(parsed.bind, "127.0.0.1:9000");
        assert_eq!(parsed.dir, PathBuf::from("/tmp/inbox"));
        assert_eq!(parsed.token.as_deref(), Some("t"));
    }

    #[test]
    fn parse_read_flags() {
        let parsed = parse_read_args(&s(&[
            "--tool",
            "cursor",
            "--session",
            "abc",
            "--thread",
            "thr",
            "--limit",
            "10",
            "--raw",
        ]))
        .unwrap();
        assert_eq!(parsed.tool.as_deref(), Some("cursor"));
        assert_eq!(parsed.session.as_deref(), Some("abc"));
        assert_eq!(parsed.thread.as_deref(), Some("thr"));
        assert_eq!(parsed.limit, 10);
        assert!(parsed.raw);
    }

    #[test]
    fn clear_queue_requires_explicit_confirmation() {
        let err = clear_queue(&s(&[])).unwrap_err();
        assert!(err.to_string().contains("--yes"));
    }

    #[test]
    fn attach_status_joins_a_single_source_line() {
        let mut repos = BTreeMap::new();
        repo_entry(&mut repos, "dev-serve-robotics", Some("cursor")).captured = 5;
        attach_repo_status(
            &mut repos,
            "dev-serve-robotics",
            3,
            Some((
                log::Tone::Warning,
                "Host is up in DNS, port is closed".into(),
            )),
        );
        assert_eq!(repos.len(), 1);
        let line = repos.values().next().unwrap();
        assert_eq!(line.tool.as_deref(), Some("cursor"));
        assert_eq!(line.queued, 3);
        assert_eq!(
            line.means.as_deref(),
            Some("Host is up in DNS, port is closed")
        );
    }

    #[test]
    fn attach_status_splits_when_two_sources_print() {
        let mut repos = BTreeMap::new();
        repo_entry(&mut repos, "dev-serve-robotics", Some("cursor")).captured = 5;
        repo_entry(&mut repos, "dev-serve-robotics", Some("claude")).captured = 2;
        attach_repo_status(
            &mut repos,
            "dev-serve-robotics",
            10,
            Some((
                log::Tone::Warning,
                "Host is up in DNS, port is closed".into(),
            )),
        );
        assert_eq!(repos.len(), 3);
        let shared = repos
            .get(&activity_key("dev-serve-robotics", None))
            .unwrap();
        assert!(shared.tool.is_none());
        assert_eq!(shared.queued, 10);
        assert_eq!(
            shared.means.as_deref(),
            Some("Host is up in DNS, port is closed")
        );
    }
}
