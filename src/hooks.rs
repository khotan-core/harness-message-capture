//! Remove hook entries that still call the retired Bun recorder.
//!
//! The Bun `agent-message-capture` recorder installed hooks into Claude Code
//! and Cursor that run `bun ".../Khotan/Agent Message Capture/releases/<v>/bin/
//! agent-message-capture" record`. Its install folder is gone on machines that
//! moved to `khotan-observer`, so every hook exits 1 and Claude Code, Cursor,
//! and Devin (which imports Claude hooks) warn around each tool call. This
//! observer reads transcripts and needs no hooks, so a dead entry is removed.
//! An entry whose executable still exists is left alone.

use crate::config::home;
use anyhow::{Context, Result};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const RETIRED_RECORDER: &str = "/Khotan/Agent Message Capture/";

/// User-level files where the retired recorder or an agent reads hooks.
pub fn hook_files() -> Vec<PathBuf> {
    let h = home();
    vec![
        h.join(".claude").join("settings.json"),
        h.join(".claude").join("settings.local.json"),
        h.join(".cursor").join("hooks.json"),
        h.join(".config").join("devin").join("config.json"),
    ]
}

#[derive(Debug)]
pub struct Repaired {
    pub path: PathBuf,
    pub removed: usize,
    pub backup: PathBuf,
}

/// Count dead recorder hooks per file without changing anything.
pub fn dead_hooks() -> Vec<(PathBuf, usize)> {
    hook_files()
        .into_iter()
        .filter_map(|path| {
            let mut doc = read_json(&path).ok()??;
            let dead = prune(&mut doc, &|p| p.exists());
            (dead > 0).then_some((path, dead))
        })
        .collect()
}

/// Remove dead recorder hooks. Each changed file keeps its key order and mode,
/// and the original is copied next to it first.
pub fn repair() -> Result<Vec<Repaired>> {
    let mut repaired = Vec::new();
    for path in hook_files() {
        if let Some(done) = repair_file(&path, &|p| p.exists())? {
            repaired.push(done);
        }
    }
    Ok(repaired)
}

fn repair_file(path: &Path, exists: &dyn Fn(&Path) -> bool) -> Result<Option<Repaired>> {
    let Some(mut doc) = read_json(path)? else {
        return Ok(None);
    };
    let removed = prune(&mut doc, exists);
    if removed == 0 {
        return Ok(None);
    }
    // Write through a symlink to its target, so a dotfiles link stays a link.
    let target = fs::canonicalize(path).with_context(|| format!("resolve {}", path.display()))?;
    let original = fs::read(&target).with_context(|| format!("read {}", target.display()))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let backup = sibling(&target, &format!("khotan-backup-{stamp}"));
    fs::copy(&target, &backup).with_context(|| format!("back up {}", target.display()))?;

    let mut text = serde_json::to_string_pretty(&doc)?;
    if original.ends_with(b"\n") {
        text.push('\n');
    }
    let temp = sibling(&target, "khotan-tmp");
    fs::write(&temp, text).with_context(|| format!("write {}", temp.display()))?;
    let permissions = fs::metadata(&target)?.permissions();
    fs::set_permissions(&temp, permissions)?;
    fs::rename(&temp, &target).with_context(|| format!("replace {}", target.display()))?;
    Ok(Some(Repaired {
        path: path.to_path_buf(),
        removed,
        backup,
    }))
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{suffix}"));
    path.with_file_name(name)
}

/// A missing file is not an error. An unreadable one is left alone.
fn read_json(path: &Path) -> Result<Option<Value>> {
    let Ok(bytes) = fs::read(path) else {
        return Ok(None);
    };
    Ok(serde_json::from_slice(&bytes).ok())
}

/// Drop dead recorder entries from `doc["hooks"]`. Handles both shapes:
/// Claude Code and Devin nest `{"hooks": [{"command"}]}` under a matcher, and
/// Cursor lists `{"command"}` directly. A matcher or event left empty by the
/// removal goes too. Returns the number of commands removed.
fn prune(doc: &mut Value, exists: &dyn Fn(&Path) -> bool) -> usize {
    let Some(events) = doc.get_mut("hooks").and_then(Value::as_object_mut) else {
        return 0;
    };
    let mut removed = 0;
    for entries in events.values_mut() {
        let Some(list) = entries.as_array_mut() else {
            continue;
        };
        let before = removed;
        list.retain_mut(|entry| {
            if is_dead(entry, exists) {
                removed += 1;
                return false;
            }
            let Some(inner) = entry.get_mut("hooks").and_then(Value::as_array_mut) else {
                return true;
            };
            let count = inner.len();
            inner.retain(|hook| !is_dead(hook, exists));
            removed += count - inner.len();
            !(inner.is_empty() && count > 0)
        });
        if removed > before && list.is_empty() {
            *entries = Value::Null;
        }
    }
    events.retain(|_, entries| !entries.is_null());
    removed
}

fn is_dead(hook: &Value, exists: &dyn Fn(&Path) -> bool) -> bool {
    let Some(command) = hook.get("command").and_then(Value::as_str) else {
        return false;
    };
    shell_words(command)
        .iter()
        .find(|word| word.contains(RETIRED_RECORDER))
        .is_some_and(|recorder| !exists(Path::new(recorder)))
}

/// Split a hook command into words, honouring single and double quotes. The
/// recorder path contains spaces, so a plain split would cut it apart.
fn shell_words(command: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    let mut in_word = false;
    for c in command.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.push(c),
            (None, '"' | '\'') => {
                quote = Some(c);
                in_word = true;
            }
            (None, c) if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            (None, c) => {
                word.push(c);
                in_word = true;
            }
        }
    }
    if in_word {
        words.push(word);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DEAD: &str = "\"/Users/a/.bun/bin/bun\" \"/Users/a/Library/Application Support/Khotan/Agent Message Capture/releases/v0.1.0/bin/agent-message-capture\" record";

    fn missing(_: &Path) -> bool {
        false
    }

    fn temp_dir(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hmc-hooks-{name}-{stamp}"));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn splits_quoted_paths_with_spaces() {
        assert_eq!(
            shell_words(DEAD)[1],
            "/Users/a/Library/Application Support/Khotan/Agent Message Capture/releases/v0.1.0/bin/agent-message-capture"
        );
        assert_eq!(shell_words("echo 'a b' c"), vec!["echo", "a b", "c"]);
    }

    #[test]
    fn removes_dead_claude_hooks_and_keeps_the_rest() {
        let mut doc = json!({
            "permissions": {"allow": ["Bash(*)"]},
            "hooks": {
                "PreToolUse": [
                    {"hooks": [{"type": "command", "command": DEAD, "timeout": 5}]},
                    {"matcher": "exec", "hooks": [
                        {"type": "command", "command": DEAD},
                        {"type": "command", "command": "./scripts/check.sh"}
                    ]}
                ],
                "Stop": [{"hooks": [{"type": "command", "command": DEAD}]}]
            },
            "enabledPlugins": {"figma@claude-plugins-official": true}
        });
        assert_eq!(prune(&mut doc, &missing), 3);
        assert_eq!(
            doc,
            json!({
                "permissions": {"allow": ["Bash(*)"]},
                "hooks": {
                    "PreToolUse": [
                        {"matcher": "exec", "hooks": [{"type": "command", "command": "./scripts/check.sh"}]}
                    ]
                },
                "enabledPlugins": {"figma@claude-plugins-official": true}
            })
        );
        let keys: Vec<_> = doc.as_object().unwrap().keys().cloned().collect();
        assert_eq!(keys, vec!["permissions", "hooks", "enabledPlugins"]);
    }

    #[test]
    fn removes_dead_cursor_hooks() {
        let mut doc = json!({
            "version": 1,
            "hooks": {
                "sessionStart": [{"command": DEAD, "timeout": 5}],
                "afterFileEdit": [{"command": "./format.sh"}]
            }
        });
        assert_eq!(prune(&mut doc, &missing), 1);
        assert_eq!(
            doc,
            json!({"version": 1, "hooks": {"afterFileEdit": [{"command": "./format.sh"}]}})
        );
    }

    #[test]
    fn keeps_a_recorder_hook_whose_executable_exists() {
        let mut doc = json!({"hooks": {"Stop": [{"hooks": [{"command": DEAD}]}]}});
        let before = doc.clone();
        assert_eq!(prune(&mut doc, &|_| true), 0);
        assert_eq!(doc, before);
    }

    #[test]
    fn keeps_events_that_were_already_empty() {
        let mut doc = json!({"hooks": {"Stop": [], "PreToolUse": [{"hooks": []}]}});
        let before = doc.clone();
        assert_eq!(prune(&mut doc, &missing), 0);
        assert_eq!(doc, before);
    }

    #[test]
    fn repair_writes_a_backup_and_keeps_the_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("repair");
        let path = dir.join("settings.json");
        let original = serde_json::to_string_pretty(&json!({
            "theme": "dark",
            "hooks": {"Stop": [{"hooks": [{"type": "command", "command": DEAD}]}]}
        }))
        .unwrap()
            + "\n";
        fs::write(&path, &original).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let done = repair_file(&path, &missing).unwrap().unwrap();
        assert_eq!(done.removed, 1);
        assert_eq!(fs::read_to_string(&done.backup).unwrap(), original);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "{\n  \"theme\": \"dark\",\n  \"hooks\": {}\n}\n"
        );
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert!(repair_file(&path, &missing).unwrap().is_none());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_or_malformed_file_is_left_alone() {
        let dir = temp_dir("malformed");
        assert!(repair_file(&dir.join("absent.json"), &missing)
            .unwrap()
            .is_none());
        let bad = dir.join("bad.json");
        fs::write(&bad, "{ not json").unwrap();
        assert!(repair_file(&bad, &missing).unwrap().is_none());
        assert_eq!(fs::read_to_string(&bad).unwrap(), "{ not json");
        let _ = fs::remove_dir_all(dir);
    }
}
