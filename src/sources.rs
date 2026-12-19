use crate::config::home;
use crate::devin;
use std::collections::BTreeSet;
use std::path::PathBuf;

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
pub fn discover() -> Vec<Source> {
    let h = home();
    let candidates = [
        ("claude", h.join(".claude").join("projects")),
        ("codex", h.join(".codex").join("sessions")),
        ("cursor", h.join(".cursor").join("projects")),
        (
            "devin",
            h.join(".local").join("share").join("devin").join("cli"),
        ),
    ];
    candidates
        .into_iter()
        .filter(|(_, p)| p.is_dir())
        .map(|(tool, root)| Source { tool, root })
        .collect()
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
