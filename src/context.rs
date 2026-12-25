//! Session context the server cannot derive from one line: the git branch,
//! commit and remote, the harness that started the session, and the parent of
//! a subagent. Read from the transcript where the source records it, and from
//! the checkout's `.git` files otherwise. No `git` process runs, so a machine
//! without the command line tools still reports context.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// What one transcript has told us so far. Persisted per file, because Codex
/// writes its git block only on the first line and a later pass starts mid-file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Session id of the parent, in the same form as its own `session_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// Root chat of a Codex subagent. Claude subagents get theirs from the path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Raw parent id from a Codex `session_meta`, kept until its file is found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_ref: Option<String>,
    /// Set once a Codex parent and root are both found on disk.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lineage_resolved: bool,
    /// Set once the first line of a Codex file has been read.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bootstrapped: bool,
}

#[derive(Deserialize)]
struct ClaudeLine {
    entrypoint: Option<String>,
    #[serde(rename = "gitBranch")]
    git_branch: Option<String>,
    cwd: Option<String>,
}

#[derive(Deserialize)]
struct CodexLine {
    #[serde(rename = "type")]
    kind: Option<String>,
    payload: Option<serde_json::Value>,
}

impl SessionContext {
    /// Learn from one raw transcript line. Cheap substring checks keep the
    /// JSON parse off lines that cannot carry context.
    pub fn observe(&mut self, tool: &str, line: &str) {
        match tool {
            "claude" => {
                if !line.contains("\"gitBranch\"")
                    && !line.contains("\"entrypoint\"")
                    && !line.contains("\"cwd\"")
                {
                    return;
                }
                let Ok(parsed) = serde_json::from_str::<ClaudeLine>(line) else {
                    return;
                };
                if let Some(entry) = clean(parsed.entrypoint) {
                    self.harness = Some(entry);
                }
                if let Some(branch) = clean(parsed.git_branch).filter(|b| b != "HEAD") {
                    self.branch = Some(branch);
                }
                if let Some(cwd) = clean(parsed.cwd) {
                    self.cwd = Some(cwd);
                }
            }
            "codex" => {
                if !line.contains("\"session_meta\"") {
                    return;
                }
                let Ok(parsed) = serde_json::from_str::<CodexLine>(line) else {
                    return;
                };
                if parsed.kind.as_deref() != Some("session_meta") {
                    return;
                }
                let Some(meta) = parsed.payload else {
                    return;
                };
                self.observe_codex_meta(&meta);
            }
            _ => {}
        }
    }

    fn observe_codex_meta(&mut self, meta: &serde_json::Value) {
        let text = |value: Option<&serde_json::Value>| {
            clean(value.and_then(|v| v.as_str()).map(str::to_string))
        };
        if let Some(originator) = text(meta.get("originator")) {
            self.harness = Some(originator);
        }
        if let Some(cwd) = text(meta.get("cwd")) {
            self.cwd = Some(cwd);
        }
        if let Some(git) = meta.get("git") {
            if let Some(branch) = text(git.get("branch")) {
                self.branch = Some(branch);
            }
            if let Some(commit) = text(git.get("commit_hash")) {
                self.commit = Some(commit);
            }
            if let Some(remote) = text(git.get("repository_url")) {
                self.remote = Some(sanitize_remote(&remote));
            }
        }
        if let Some(parent) = meta.get("source").and_then(find_parent_thread) {
            self.parent_ref = Some(parent);
        }
    }

    /// The harness name sent to Khotan.
    pub fn harness_name(&self, tool: &str) -> Option<String> {
        harness_name(tool, self.harness.as_deref(), self.cwd.as_deref())
    }
}

/// `source.subagent.thread_spawn.parent_thread_id`, wherever a Codex version
/// nests it under `source`.
fn find_parent_thread(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Object(map) => {
            if let Some(parent) = map.get("parent_thread_id").and_then(|v| v.as_str()) {
                let parent = parent.trim();
                if !parent.is_empty() {
                    return Some(parent.to_string());
                }
            }
            map.values().find_map(find_parent_thread)
        }
        _ => None,
    }
}

fn clean(value: Option<String>) -> Option<String> {
    value
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty() && v.len() <= 512)
}

/// Normalize what started a session into one short name per harness.
pub fn harness_name(tool: &str, raw: Option<&str>, cwd: Option<&str>) -> Option<String> {
    if cwd.is_some_and(|cwd| cwd.contains("/conductor/workspaces/")) {
        return Some("conductor".into());
    }
    let raw = raw.map(str::trim).filter(|raw| !raw.is_empty());
    let name = match (tool, raw) {
        ("cursor", _) => "cursor".to_string(),
        ("devin", _) => "devin-cli".to_string(),
        ("claude", Some("cli")) => "claude-code-cli".to_string(),
        ("claude", Some("claude-vscode")) => "claude-code-vscode".to_string(),
        ("claude", Some("claude-desktop")) => "claude-desktop".to_string(),
        ("claude", Some(raw)) if raw.starts_with("sdk-") => "claude-agent-sdk".to_string(),
        ("codex", Some("codex_cli_rs")) => "codex-cli".to_string(),
        ("codex", Some("codex_vscode")) => "codex-vscode".to_string(),
        ("codex", Some("codex_exec")) => "codex-exec".to_string(),
        (_, Some(raw)) => slug(raw)?,
        (_, None) => return None,
    };
    Some(name)
}

fn slug(raw: &str) -> Option<String> {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 64 {
            break;
        }
    }
    let out = out.trim_end_matches('-').to_string();
    (!out.is_empty()).then_some(out)
}

/// Drop credentials from an HTTPS remote. An `scp`-style SSH remote has none.
pub fn sanitize_remote(remote: &str) -> String {
    let remote = remote.trim();
    if let Some((scheme, rest)) = remote.split_once("://") {
        // Userinfo ends at the last `@`, so a password holding a `/` cannot
        // pass for the path. A path holding an `@` loses more than it should,
        // which is the safe way to be wrong.
        let (userinfo, after) = match rest.rfind('@') {
            Some(at) => (Some(&rest[..at]), &rest[at + 1..]),
            None => (None, rest),
        };
        // Keep an SSH user (`ssh://git@host`); drop any HTTP user and token.
        let keep_user = scheme.starts_with("ssh")
            && userinfo.is_some_and(|user| !user.contains(':') && !user.contains('/'));
        return match (keep_user, userinfo) {
            (true, Some(user)) => format!("{scheme}://{user}@{after}"),
            _ => format!("{scheme}://{after}"),
        };
    }
    remote.to_string()
}

/// Branch, commit and origin remote of a checkout, read from its `.git` files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitInfo {
    pub branch: Option<String>,
    pub commit: Option<String>,
    pub remote: Option<String>,
}

pub fn git_info(workspace: &Path) -> GitInfo {
    let Some(git_dir) = git_dir(workspace) else {
        return GitInfo::default();
    };
    let common = fs::read_to_string(git_dir.join("commondir"))
        .ok()
        .map(|rel| resolve(&git_dir, rel.trim()))
        .unwrap_or_else(|| git_dir.clone());
    let head = fs::read_to_string(git_dir.join("HEAD")).unwrap_or_default();
    let head = head.trim();
    let (branch, commit) = if let Some(reference) = head.strip_prefix("ref:") {
        let reference = reference.trim();
        let branch = reference
            .strip_prefix("refs/heads/")
            .map(str::to_string)
            .filter(|branch| !branch.is_empty());
        (branch, read_ref(&git_dir, &common, reference))
    } else if is_sha(head) {
        (None, Some(head.to_string()))
    } else {
        (None, None)
    };
    GitInfo {
        branch,
        commit,
        remote: origin_remote(&common).map(|remote| sanitize_remote(&remote)),
    }
}

/// The git directory of the checkout holding `path`, which may be any folder
/// inside it: a session can start in, or move to, a subdirectory.
fn git_dir(path: &Path) -> Option<PathBuf> {
    path.ancestors().find_map(|dir| {
        let dot = dir.join(".git");
        if dot.is_dir() {
            return Some(dot);
        }
        let pointer = fs::read_to_string(&dot).ok()?;
        let target = pointer.trim().strip_prefix("gitdir:")?.trim();
        Some(resolve(dir, target))
    })
}

fn resolve(base: &Path, rel: &str) -> PathBuf {
    let path = Path::new(rel);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

fn read_ref(git_dir: &Path, common: &Path, reference: &str) -> Option<String> {
    for dir in [git_dir, common] {
        if let Ok(value) = fs::read_to_string(dir.join(reference)) {
            let value = value.trim();
            if is_sha(value) {
                return Some(value.to_string());
            }
        }
    }
    let packed = fs::read_to_string(common.join("packed-refs")).ok()?;
    packed.lines().find_map(|line| {
        let (sha, name) = line.split_once(' ')?;
        (name.trim() == reference && is_sha(sha)).then(|| sha.to_string())
    })
}

fn is_sha(value: &str) -> bool {
    (value.len() == 40 || value.len() == 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `remote.origin.url`, else the first remote with a URL.
fn origin_remote(common: &Path) -> Option<String> {
    let config = fs::read_to_string(common.join("config")).ok()?;
    let mut section = String::new();
    let mut first = None;
    for line in config.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            section = line.to_string();
            continue;
        }
        if !section.starts_with("[remote ") {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != "url" {
            continue;
        }
        let value = value.trim().to_string();
        if section == "[remote \"origin\"]" {
            return Some(value);
        }
        first.get_or_insert(value);
    }
    first
}

/// Fill the gaps the transcript left from the checkout. The checkout commit is
/// used only when it is on the branch the transcript names, so a session that
/// ran on another branch never gets a commit it did not see.
pub fn merge_git(
    context: &SessionContext,
    git: &GitInfo,
) -> (Option<String>, Option<String>, Option<String>) {
    let branch = context.branch.clone().or_else(|| git.branch.clone());
    let commit = context.commit.clone().or_else(|| {
        let same_branch = match (&context.branch, &git.branch) {
            (Some(seen), Some(head)) => seen == head,
            (None, _) => true,
            _ => false,
        };
        same_branch.then(|| git.commit.clone()).flatten()
    });
    let remote = context.remote.clone().or_else(|| git.remote.clone());
    (branch, commit, remote)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_subdirectory_reads_its_checkout() {
        let dir = std::env::temp_dir().join(format!("hmc-subdir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".git/refs/heads")).unwrap();
        fs::create_dir_all(dir.join("apps/web")).unwrap();
        fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(
            dir.join(".git/refs/heads/main"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();
        let info = super::git_info(&dir.join("apps/web"));
        assert_eq!(info.branch.as_deref(), Some("main"));
        assert_eq!(
            info.commit.as_deref(),
            Some("0123456789abcdef0123456789abcdef01234567")
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_password_with_a_slash_is_still_stripped() {
        let remote = super::sanitize_remote("https://bot:pa/ss@github.com/acme/repo.git");
        assert_eq!(remote, "https://github.com/acme/repo.git");
        assert_eq!(
            super::sanitize_remote("ssh://git@github.com/acme/repo.git"),
            "ssh://git@github.com/acme/repo.git"
        );
    }

    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hmc-context-{name}-{stamp}"));
        fs::create_dir_all(&path).unwrap();
        path
    }

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn claude_lines_carry_branch_and_entrypoint() {
        let mut context = SessionContext::default();
        context.observe(
            "claude",
            r#"{"type":"user","entrypoint":"t3-code","cwd":"/Users/a/p","gitBranch":"feat/x","sessionId":"s"}"#,
        );
        assert_eq!(context.branch.as_deref(), Some("feat/x"));
        assert_eq!(context.harness_name("claude").as_deref(), Some("t3-code"));
        context.observe("claude", r#"{"type":"user","gitBranch":"HEAD"}"#);
        assert_eq!(
            context.branch.as_deref(),
            Some("feat/x"),
            "HEAD is detached, not a branch"
        );
    }

    #[test]
    fn codex_session_meta_carries_git_harness_and_parent() {
        let mut context = SessionContext::default();
        let line = format!(
            r#"{{"type":"session_meta","payload":{{"id":"child","originator":"codex_cli_rs","cwd":"/w","source":{{"subagent":{{"thread_spawn":{{"parent_thread_id":"parent-uuid","depth":1}}}}}},"git":{{"commit_hash":"{SHA}","branch":"main","repository_url":"https://user:tok@github.com/o/r.git"}}}}}}"#
        );
        context.observe("codex", &line);
        assert_eq!(context.branch.as_deref(), Some("main"));
        assert_eq!(context.commit.as_deref(), Some(SHA));
        assert_eq!(
            context.remote.as_deref(),
            Some("https://github.com/o/r.git")
        );
        assert_eq!(context.parent_ref.as_deref(), Some("parent-uuid"));
        assert_eq!(context.harness_name("codex").as_deref(), Some("codex-cli"));
    }

    #[test]
    fn harness_names_are_normalized() {
        assert_eq!(
            harness_name("codex", Some("T3 Code"), None).as_deref(),
            Some("t3-code")
        );
        assert_eq!(
            harness_name("claude", Some("cli"), None).as_deref(),
            Some("claude-code-cli")
        );
        assert_eq!(
            harness_name("claude", Some("claude-vscode"), None).as_deref(),
            Some("claude-code-vscode")
        );
        assert_eq!(
            harness_name("codex", Some("codex_vscode"), None).as_deref(),
            Some("codex-vscode")
        );
        assert_eq!(
            harness_name("claude", Some("sdk-ts"), None).as_deref(),
            Some("claude-agent-sdk")
        );
        assert_eq!(
            harness_name(
                "claude",
                Some("sdk-ts"),
                Some("/Users/a/conductor/workspaces/k/x")
            )
            .as_deref(),
            Some("conductor")
        );
        assert_eq!(
            harness_name("cursor", None, None).as_deref(),
            Some("cursor")
        );
        assert_eq!(harness_name("claude", None, None), None);
    }

    #[test]
    fn remotes_lose_credentials_but_keep_ssh_users() {
        assert_eq!(
            sanitize_remote("https://x-access-token:ghp_abc@github.com/o/r"),
            "https://github.com/o/r"
        );
        assert_eq!(
            sanitize_remote("ssh://git@github.com/o/r.git"),
            "ssh://git@github.com/o/r.git"
        );
        assert_eq!(
            sanitize_remote("git@github.com:o/r.git"),
            "git@github.com:o/r.git"
        );
    }

    #[test]
    fn reads_a_checkout_and_a_linked_worktree() {
        let repo = temp_dir("repo");
        let git = repo.join(".git");
        fs::create_dir_all(git.join("refs/heads")).unwrap();
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(git.join("refs/heads/main"), format!("{SHA}\n")).unwrap();
        fs::write(
            git.join("config"),
            "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = https://u:p@github.com/o/r.git\n",
        )
        .unwrap();
        let info = git_info(&repo);
        assert_eq!(info.branch.as_deref(), Some("main"));
        assert_eq!(info.commit.as_deref(), Some(SHA));
        assert_eq!(info.remote.as_deref(), Some("https://github.com/o/r.git"));

        // A linked worktree on a packed branch.
        let wt_git = git.join("worktrees/feature");
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(wt_git.join("HEAD"), "ref: refs/heads/feature\n").unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        let other = "fedcba9876543210fedcba9876543210fedcba98";
        fs::write(
            git.join("packed-refs"),
            format!("# pack-refs\n{other} refs/heads/feature\n"),
        )
        .unwrap();
        let worktree = temp_dir("worktree");
        fs::write(
            worktree.join(".git"),
            format!("gitdir: {}\n", wt_git.display()),
        )
        .unwrap();
        let info = git_info(&worktree);
        assert_eq!(info.branch.as_deref(), Some("feature"));
        assert_eq!(info.commit.as_deref(), Some(other));
        assert_eq!(info.remote.as_deref(), Some("https://github.com/o/r.git"));
        let _ = fs::remove_dir_all(repo);
        let _ = fs::remove_dir_all(worktree);
    }

    #[test]
    fn checkout_commit_only_fills_the_branch_the_transcript_names() {
        let git = GitInfo {
            branch: Some("main".into()),
            commit: Some(SHA.into()),
            remote: Some("r".into()),
        };
        let on_other = SessionContext {
            branch: Some("feature".into()),
            ..Default::default()
        };
        assert_eq!(
            merge_git(&on_other, &git),
            (Some("feature".into()), None, Some("r".into()))
        );
        let on_main = SessionContext {
            branch: Some("main".into()),
            ..Default::default()
        };
        assert_eq!(merge_git(&on_main, &git).1.as_deref(), Some(SHA));
    }
}
