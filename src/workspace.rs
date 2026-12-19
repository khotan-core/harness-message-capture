use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_SCAN_DEPTH: usize = 8;
const MAX_METADATA_BYTES: u64 = 256 * 1024;

/// Local repository/worktree paths used to reverse harness-specific path
/// encodings without guessing where hyphens were originally path separators.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceIndex {
    candidates: Vec<PathBuf>,
    search_roots: Vec<PathBuf>,
}

impl WorkspaceIndex {
    pub fn discover(search_roots: &[PathBuf]) -> WorkspaceIndex {
        let mut candidates = BTreeSet::new();
        for root in search_roots.iter().filter(|root| root.is_dir()) {
            scan_candidates(root, 0, &mut candidates);
        }
        WorkspaceIndex {
            candidates: candidates.into_iter().collect(),
            search_roots: search_roots.to_vec(),
        }
    }

    #[cfg(test)]
    pub fn from_candidates(candidates: Vec<PathBuf>) -> WorkspaceIndex {
        WorkspaceIndex {
            candidates,
            search_roots: Vec::new(),
        }
    }

    pub fn candidates(&self) -> &[PathBuf] {
        &self.candidates
    }

    #[cfg(test)]
    pub fn resolve(&self, tool: &str, transcript: &Path, source_root: &Path) -> Option<PathBuf> {
        self.resolve_checked(tool, transcript, source_root)
            .ok()
            .flatten()
    }

    pub fn resolve_checked(
        &self,
        tool: &str,
        transcript: &Path,
        source_root: &Path,
    ) -> Result<Option<PathBuf>, &'static str> {
        if matches!(tool, "claude" | "codex") {
            if let Some(cwd) = transcript_cwd(transcript) {
                if let Some(repo_name) = worktree_repo_name(&cwd) {
                    let mut matches = self
                        .candidates
                        .iter()
                        .filter(|candidate| candidate.file_name() == Some(repo_name));
                    if let Some(first) = matches.next().cloned() {
                        if matches.next().is_some() {
                            return Err(
                                "worktree repository name matched multiple local directories",
                            );
                        }
                        return Ok(Some(first));
                    }
                }
                return Ok(Some(cwd));
            }
        }

        let slug = transcript
            .strip_prefix(source_root)
            .ok()
            .and_then(|path| path.components().next())
            .map(|component| component.as_os_str().to_string_lossy());
        let Some(slug) = slug else {
            return Ok(None);
        };

        let mut matches: BTreeSet<PathBuf> = self
            .candidates
            .iter()
            .filter(|candidate| encoded_path(candidate, tool) == slug)
            .cloned()
            .collect();
        if tool == "cursor" {
            for root in &self.search_roots {
                cursor_slug_matches(root, &slug, 0, &mut matches);
            }
        }
        let mut matches = matches.into_iter();
        let Some(first) = matches.next() else {
            return Ok(None);
        };
        if matches.next().is_some() {
            return Err("workspace path encoding matched multiple local directories");
        }
        Ok(Some(first))
    }
}

/// Follow only filesystem branches whose lossy Cursor encoding can still equal
/// the transcript slug. This retains nested repository identities for the
/// ambiguity check without walking every file under every checkout.
fn cursor_slug_matches(dir: &Path, slug: &str, depth: usize, out: &mut BTreeSet<PathBuf>) {
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let encoded = encoded_path(dir, "cursor");
    if encoded == slug {
        let has_env =
            dir.join("env.khotan.local").is_file() || dir.join(".env.khotan.local").is_file();
        if has_env || dir.join(".git").exists() {
            out.insert(dir.to_path_buf());
        }
        return;
    }
    if !slug.starts_with(&format!("{encoded}-")) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if matches!(
            name.as_ref(),
            ".git" | "node_modules" | "target" | ".next" | "dist" | "build"
        ) {
            continue;
        }
        cursor_slug_matches(&entry.path(), slug, depth + 1, out);
    }
}

/// Repository group from known worktree layouts. The group survives after an
/// individual workspace is archived, so historical transcripts can still
/// route through the primary checkout.
fn worktree_repo_name(path: &Path) -> Option<&OsStr> {
    let components: Vec<_> = path.components().map(|part| part.as_os_str()).collect();
    components
        .windows(3)
        .find_map(|parts| {
            ((parts[0] == OsStr::new("conductor") && parts[1] == OsStr::new("workspaces"))
                || (parts[0] == OsStr::new(".cursor") && parts[1] == OsStr::new("worktrees")))
            .then_some(parts[2])
        })
        .or_else(|| {
            components
                .windows(2)
                .find_map(|parts| (parts[0] == OsStr::new(".worktrees")).then_some(parts[1]))
        })
}

fn scan_candidates(dir: &Path, depth: usize, out: &mut BTreeSet<PathBuf>) {
    if depth > MAX_SCAN_DEPTH {
        return;
    }
    let has_env = dir.join("env.khotan.local").is_file() || dir.join(".env.khotan.local").is_file();
    let has_git = dir.join(".git").exists();
    if has_env || has_git {
        out.insert(dir.to_path_buf());
    }
    // A Git checkout is already the candidate we need. Walking through its
    // source tree turns every observer pass into a scan of node_modules,
    // generated assets, and nested caches, while never producing a more useful
    // workspace. Worktree containers do not have their own `.git`, so they are
    // still traversed until each concrete worktree is found.
    if has_git && depth > 0 {
        return;
    }

    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if matches!(
            name.as_ref(),
            ".git" | "node_modules" | "target" | ".next" | "dist" | "build"
        ) {
            continue;
        }
        scan_candidates(&entry.path(), depth + 1, out);
    }
}

/// Cursor drops the leading slash; Claude preserves it as a leading dash.
pub fn encoded_path(path: &Path, tool: &str) -> String {
    let raw = path.to_string_lossy().replace('/', "-");
    if tool == "cursor" {
        raw.trim_start_matches('-').to_string()
    } else {
        raw
    }
}

/// Read only the beginning of a transcript and recursively locate a `cwd`
/// metadata field. Claude and Codex both put it in their initial events.
fn transcript_cwd(path: &Path) -> Option<PathBuf> {
    let mut file = fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_METADATA_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    for line in bytes
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if let Some(cwd) = find_string_key(&value, "cwd") {
            let path = PathBuf::from(cwd);
            if path.is_absolute() {
                return Some(path);
            }
        }
    }
    None
}

fn find_string_key<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(value)) = map.get(key) {
                return Some(value);
            }
            map.values().find_map(|value| find_string_key(value, key))
        }
        Value::Array(values) => values.iter().find_map(|value| find_string_key(value, key)),
        _ => None,
    }
}

/// Resolve the primary checkout for a linked git worktree by parsing its `.git`
/// pointer. This is deliberately filesystem-only: the observer must not depend
/// on a globally installed git executable.
pub fn primary_repo_for_worktree(workspace: &Path) -> Result<Option<PathBuf>> {
    let marker = workspace.join(".git");
    if marker.is_dir() {
        return Ok(Some(workspace.to_path_buf()));
    }
    if !marker.is_file() {
        return Ok(None);
    }
    let contents =
        fs::read_to_string(&marker).with_context(|| format!("read {}", marker.display()))?;
    let raw = contents
        .trim()
        .strip_prefix("gitdir:")
        .map(str::trim)
        .context("worktree .git file is malformed")?;
    let gitdir = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        workspace.join(raw)
    };
    let components: Vec<_> = gitdir.components().collect();
    let marker_index = components
        .windows(2)
        .position(|pair| pair[0].as_os_str() == ".git" && pair[1].as_os_str() == "worktrees");
    let Some(index) = marker_index else {
        return Ok(None);
    };
    let mut root = PathBuf::new();
    for component in &components[..index] {
        root.push(component.as_os_str());
    }
    Ok(Some(root))
}

/// Whether two workspace paths are checkouts of the same repository. Known
/// worktree layouts keep their repository name even after one checkout is
/// archived, which lets queue metadata move within a repository but never to a
/// different repository that happens to share the same destination key.
pub fn same_repository(left: &Path, right: &Path) -> bool {
    let primary = |path: &Path| {
        primary_repo_for_worktree(path)
            .ok()
            .flatten()
            .unwrap_or_else(|| path.to_path_buf())
    };
    let left_primary = primary(left);
    let right_primary = primary(right);
    if left_primary == right_primary {
        return true;
    }
    worktree_repo_name(left).is_some_and(|name| right_primary.file_name() == Some(name))
        || worktree_repo_name(right).is_some_and(|name| left_primary.file_name() == Some(name))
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
        let path = std::env::temp_dir().join(format!("hmc-workspace-{name}-{stamp}"));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn cursor_encoding_drops_only_the_leading_separator() {
        assert_eq!(
            encoded_path(Path::new("/Users/a/Developer/chief-nutrition"), "cursor"),
            "Users-a-Developer-chief-nutrition"
        );
        assert_eq!(
            encoded_path(Path::new("/Users/a/Developer/chief-nutrition"), "claude"),
            "-Users-a-Developer-chief-nutrition"
        );
    }

    #[test]
    fn resolves_cursor_slug_against_real_candidates() {
        let workspace = PathBuf::from("/Users/a/Developer/chief-nutrition");
        let root = PathBuf::from("/Users/a/.cursor/projects");
        let transcript = root
            .join("Users-a-Developer-chief-nutrition")
            .join("agent-transcripts")
            .join("session.jsonl");
        let index = WorkspaceIndex::from_candidates(vec![workspace.clone()]);
        assert_eq!(index.resolve("cursor", &transcript, &root), Some(workspace));
    }

    #[test]
    fn ambiguous_cursor_encoding_fails_closed() {
        let root = PathBuf::from("/Users/a/.cursor/projects");
        let transcript = root
            .join("Users-a-foo-bar")
            .join("agent-transcripts")
            .join("session.jsonl");
        let index = WorkspaceIndex::from_candidates(vec![
            PathBuf::from("/Users/a/foo-bar"),
            PathBuf::from("/Users/a/foo/bar"),
        ]);
        assert_eq!(index.resolve("cursor", &transcript, &root), None);
        assert!(index.resolve_checked("cursor", &transcript, &root).is_err());
    }

    #[test]
    fn malformed_metadata_line_does_not_hide_later_cwd() {
        let dir = temp_dir("metadata");
        let transcript = dir.join("session.jsonl");
        fs::write(
            &transcript,
            "not-json\n{\"payload\":{\"cwd\":\"/tmp/customer\"}}\n",
        )
        .unwrap();
        assert_eq!(
            WorkspaceIndex::default().resolve("codex", &transcript, &dir),
            Some(PathBuf::from("/tmp/customer"))
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn archived_conductor_workspace_resolves_through_the_primary_repo() {
        let dir = temp_dir("conductor-archive");
        let transcript = dir.join("session.jsonl");
        fs::write(
            &transcript,
            "{\"cwd\":\"/Users/a/conductor/workspaces/flowstate-logistics/archived-city\"}\n",
        )
        .unwrap();
        let primary = PathBuf::from("/Users/a/Projects/flowstate-logistics");
        let index = WorkspaceIndex::from_candidates(vec![primary.clone()]);

        assert_eq!(index.resolve("claude", &transcript, &dir), Some(primary));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn archived_hidden_worktree_resolves_through_the_primary_repo() {
        let dir = temp_dir("hidden-worktree-archive");
        let transcript = dir.join("session.jsonl");
        fs::write(
            &transcript,
            "{\"cwd\":\"/Users/a/Projects/.worktrees/green-endeavour/archived-branch\"}\n",
        )
        .unwrap();
        let primary = PathBuf::from("/Users/a/Projects/green-endeavour");
        let index = WorkspaceIndex::from_candidates(vec![primary.clone()]);

        assert_eq!(index.resolve("codex", &transcript, &dir), Some(primary));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn codex_uses_session_meta_cwd() {
        let dir = temp_dir("codex");
        let transcript = dir.join("rollout.jsonl");
        fs::write(
            &transcript,
            r#"{"type":"session_meta","payload":{"cwd":"/tmp/customer"}}"#,
        )
        .unwrap();
        let index = WorkspaceIndex::default();
        assert_eq!(
            index.resolve("codex", &transcript, &dir),
            Some(PathBuf::from("/tmp/customer"))
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn resolves_primary_repo_from_worktree_pointer() {
        let dir = temp_dir("worktree");
        let repo = dir.join("customer");
        let worktree = dir.join("worktrees").join("branch");
        fs::create_dir_all(repo.join(".git").join("worktrees").join("branch")).unwrap();
        fs::create_dir_all(&worktree).unwrap();
        fs::write(
            worktree.join(".git"),
            format!(
                "gitdir: {}\n",
                repo.join(".git").join("worktrees").join("branch").display()
            ),
        )
        .unwrap();
        assert_eq!(
            primary_repo_for_worktree(&worktree).unwrap(),
            Some(repo.clone())
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn candidate_scan_stops_at_a_repository_boundary() {
        let dir = temp_dir("scan-boundary");
        let repo = dir.join("customer");
        let nested = repo.join("generated").join("nested-repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(nested.join(".git")).unwrap();

        let index = WorkspaceIndex::discover(std::slice::from_ref(&dir));
        assert_eq!(index.candidates(), &[repo]);

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cursor_resolution_still_detects_a_nested_repository_collision() {
        let dir = temp_dir("nested-cursor-collision");
        let parent_repo = dir.join("group");
        let hidden_nested = parent_repo.join("repo");
        let sibling = dir.join("group-repo");
        fs::create_dir_all(parent_repo.join(".git")).unwrap();
        fs::create_dir_all(hidden_nested.join(".git")).unwrap();
        fs::create_dir_all(sibling.join(".git")).unwrap();
        let source_root = dir.join("cursor");
        let transcript = source_root
            .join(encoded_path(&sibling, "cursor"))
            .join("session.jsonl");

        let index = WorkspaceIndex::discover(std::slice::from_ref(&dir));
        assert!(!index.candidates().contains(&hidden_nested));
        assert!(index
            .resolve_checked("cursor", &transcript, &source_root)
            .is_err());

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn repository_equivalence_accepts_worktrees_but_not_shared_keys() {
        let primary = PathBuf::from("/Users/a/Projects/flowstate-logistics");
        let conductor = PathBuf::from("/Users/a/conductor/workspaces/flowstate-logistics/kingston");
        assert!(same_repository(&primary, &conductor));
        assert!(!same_repository(
            &primary,
            Path::new("/Users/a/Projects/another-customer")
        ));
    }

    #[test]
    fn a_search_root_that_is_itself_a_repo_still_exposes_child_repos() {
        let dir = temp_dir("meta-repo-root");
        let child = dir.join("customer");
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::create_dir_all(child.join(".git")).unwrap();

        let index = WorkspaceIndex::discover(std::slice::from_ref(&dir));
        assert_eq!(index.candidates(), &[dir.clone(), child]);

        let _ = fs::remove_dir_all(dir);
    }
}
