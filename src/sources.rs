use crate::config::home;
use crate::devin;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// A watched transcript root for a specific coding agent.
#[derive(Debug, Clone)]
pub struct Source {
    pub tool: &'static str,
    pub root: PathBuf,
}

impl Source {
    /// Transcript files under this root. Devin CLI keeps every session in one
    /// SQLite database; every other tool writes `*.jsonl`.
    pub fn files(&self) -> Vec<PathBuf> {
        if self.tool == "devin" {
            let db = self.root.join(devin::DB_NAME);
            if db.is_file() {
                vec![db]
            } else {
                Vec::new()
            }
        } else {
            jsonl_files(&self.root)
        }
    }

    /// Reading Devin's database touches its `-shm` file, so a file watch on
    /// that folder would wake the observer on its own reads. It is polled.
    pub fn watchable(&self) -> bool {
        self.tool != "devin"
    }

    /// JSONL files named by one coalesced filesystem event burst. A directory
    /// event scans only that new subtree, never every transcript root.
    pub fn changed_files(&self, paths: &[PathBuf]) -> Vec<PathBuf> {
        if !self.watchable() {
            return Vec::new();
        }
        let mut files = BTreeSet::new();
        for path in paths.iter().filter(|path| path.starts_with(&self.root)) {
            if path
                .extension()
                .is_some_and(|extension| extension == "jsonl")
            {
                files.insert(path.clone());
            } else if path.is_dir() {
                files.extend(jsonl_files(path));
            }
        }
        files.into_iter().collect()
    }
}

/// Known local transcript locations. Only roots that exist are returned, so an
/// employee who doesn't use a given tool simply contributes nothing for it.
/// Claude and Codex also run from custom folders (`CLAUDE_CONFIG_DIR`,
/// `CODEX_HOME`): those come from the environment, from the config, and from
/// any `~/.claude*` or `~/.codex*` folder that holds transcripts.
pub fn discover() -> Vec<Source> {
    let cfg = crate::config::Config::load().ok();
    let (claude_dirs, codex_homes) = cfg
        .map(|cfg| (cfg.claude_config_dirs, cfg.codex_homes))
        .unwrap_or_default();
    discover_in(
        &home(),
        &env_dir("CLAUDE_CONFIG_DIR"),
        &env_dir("CODEX_HOME"),
        &claude_dirs,
        &codex_homes,
    )
}

fn env_dir(var: &str) -> Vec<PathBuf> {
    std::env::var_os(var)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .into_iter()
        .collect()
}

fn discover_in(
    h: &Path,
    env_claude: &[PathBuf],
    env_codex: &[PathBuf],
    cfg_claude: &[PathBuf],
    cfg_codex: &[PathBuf],
) -> Vec<Source> {
    let mut candidates: Vec<(&'static str, PathBuf)> = Vec::new();
    let claude_homes = std::iter::once(h.join(".claude"))
        .chain(dot_dirs(h, ".claude"))
        .chain(env_claude.iter().cloned())
        .chain(cfg_claude.iter().cloned());
    candidates.extend(claude_homes.map(|dir| ("claude", dir.join("projects"))));
    let codex_homes = std::iter::once(h.join(".codex"))
        .chain(dot_dirs(h, ".codex"))
        .chain(env_codex.iter().cloned())
        .chain(cfg_codex.iter().cloned());
    candidates.extend(codex_homes.map(|dir| ("codex", dir.join("sessions"))));
    candidates.push(("cursor", h.join(".cursor").join("projects")));
    candidates.push((
        "devin",
        h.join(".local").join("share").join("devin").join("cli"),
    ));

    let mut seen = BTreeSet::new();
    candidates
        .into_iter()
        .filter(|(_, p)| p.is_dir())
        .filter(|(_, p)| seen.insert(fs::canonicalize(p).unwrap_or_else(|_| p.clone())))
        .map(|(tool, root)| Source { tool, root })
        .collect()
}

/// `~/.claude-work`, `~/.codex-personal`: sibling folders an alternate
/// profile created. The exact name is the default home and is added apart.
fn dot_dirs(h: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(h) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.len() > prefix.len()
                && name.starts_with(prefix)
                && matches!(name.as_bytes()[prefix.len()], b'-' | b'_' | b'.')
        })
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    dirs.sort();
    dirs
}

/// Recursively collect `*.jsonl` files under a root, depth-limited and without
/// pulling in a directory-walking crate.
pub fn jsonl_files(root: &PathBuf) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk(root, 0, &mut out);
    out
}

fn walk(dir: &PathBuf, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 8 {
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(ft) if ft.is_dir() => walk(&path, depth + 1, out),
            Ok(ft) if ft.is_file() && path.extension().map(|e| e == "jsonl").unwrap_or(false) => {
                out.push(path);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root() -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("hmc-source-events-{stamp}"));
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn finds_custom_claude_and_codex_homes() {
        let h = temp_root();
        for dir in [
            ".claude/projects",
            ".claude-work/projects",
            ".claudex/projects",
            ".codex/sessions",
            "elsewhere/codex/sessions",
            "cfg-claude/projects",
        ] {
            fs::create_dir_all(h.join(dir)).unwrap();
        }
        let found = discover_in(
            &h,
            &[],
            &[h.join("elsewhere/codex")],
            &[h.join("cfg-claude"), h.join(".claude")],
            &[],
        );
        let roots: Vec<(&str, PathBuf)> = found
            .iter()
            .map(|s| (s.tool, s.root.strip_prefix(&h).unwrap().to_path_buf()))
            .collect();
        assert_eq!(
            roots,
            vec![
                ("claude", PathBuf::from(".claude/projects")),
                ("claude", PathBuf::from(".claude-work/projects")),
                ("claude", PathBuf::from("cfg-claude/projects")),
                ("codex", PathBuf::from(".codex/sessions")),
                ("codex", PathBuf::from("elsewhere/codex/sessions")),
            ],
            "a duplicate and `.claudex` are not added"
        );
        let _ = fs::remove_dir_all(h);
    }

    #[test]
    fn event_paths_do_not_enumerate_unrelated_transcripts() {
        let root = temp_root();
        let active = root.join("active.jsonl");
        let unrelated = root.join("old").join("unrelated.jsonl");
        fs::create_dir_all(unrelated.parent().unwrap()).unwrap();
        fs::write(&active, "active\n").unwrap();
        fs::write(&unrelated, "old\n").unwrap();
        let source = Source {
            tool: "codex",
            root: root.clone(),
        };

        assert_eq!(
            source.changed_files(std::slice::from_ref(&active)),
            [active]
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_new_directory_event_scans_only_that_subtree() {
        let root = temp_root();
        let created = root.join("new-session");
        let file = created.join("turns.jsonl");
        fs::create_dir_all(&created).unwrap();
        fs::write(&file, "turn\n").unwrap();
        fs::write(root.join("unrelated.jsonl"), "old\n").unwrap();
        let source = Source {
            tool: "claude",
            root: root.clone(),
        };

        assert_eq!(source.changed_files(&[created]), [file]);
        let _ = fs::remove_dir_all(root);
    }
}
