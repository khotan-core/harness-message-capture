//! Devin CLI keeps every session in `~/.local/share/devin/cli/sessions.db`.
//! Its `transcripts/*.json` files exist only for sessions run with `--export`,
//! so the database is the one complete source.
//!
//! `message_nodes` is a tree per session. Devin writes a draft of each reply,
//! then a committed copy, and system context appears in several branches. The
//! conversation itself is the chain from `sessions.main_chain_id` up through
//! `parent_node_id`, so only that chain is read. `node_id` grows along it, which
//! makes the highest shipped `node_id` a per-session cursor.
//!
//! Reads go through the system `sqlite3` in read-only mode rather than a SQLite
//! crate, which keeps the binary small. Every Mac ships `/usr/bin/sqlite3`.

use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const DB_NAME: &str = "sessions.db";
const SQLITE: &str = "/usr/bin/sqlite3";

/// Bound one pass, so a first scan of a long history stays small. The rest is
/// read on the next pass, because the head is still past the cursor.
const MAX_NODES_PER_PASS: u64 = 500;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub id: String,
    pub working_directory: Option<PathBuf>,
    pub head: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub node_id: u64,
    /// Devin's own `chat_message` JSON, unchanged.
    pub message: String,
}

/// Every session with a conversation head.
pub fn sessions(db: &Path) -> Result<Vec<Session>> {
    let rows = query(
        db,
        "SELECT id, working_directory, main_chain_id FROM sessions \
         WHERE main_chain_id IS NOT NULL",
    )?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let id = row.get("id")?.as_str()?;
            let head = row.get("main_chain_id")?.as_u64()?;
            let working_directory = row
                .get("working_directory")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .filter(|path| path.is_absolute());
            Some(Session {
                id: id.to_string(),
                working_directory,
                head,
            })
        })
        .collect())
}

/// Chain nodes from `from` on, oldest first, without system context. `from` is
/// the next `node_id` to read, like a JSONL byte offset, so 0 is a new session.
/// Devin's system nodes hold its prompt, rules, and skill list, which Cursor
/// and Claude Code transcripts do not carry either.
pub fn chain_from(db: &Path, session: &Session, from: u64) -> Result<Vec<Node>> {
    if !is_safe_id(&session.id) {
        bail!("unexpected Devin session id");
    }
    let rows = query(db, &chain_sql(&session.id, session.head, from))?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            Some(Node {
                node_id: row.get("node_id")?.as_u64()?,
                message: row.get("chat_message")?.as_str()?.to_string(),
            })
        })
        .collect())
}

/// Resuming or compacting a session rebuilds its chain from copies of earlier
/// messages, with new `node_id`s and the same `message_id`. A copy of a message
/// below the cursor was already read, so it is left out.
///
/// The sqlite3 shell has no bound parameters, so the id is checked by
/// `is_safe_id` and the numbers are integers before they reach the SQL.
fn chain_sql(session: &str, head: u64, from: u64) -> String {
    format!(
        "WITH RECURSIVE chain(node_id, parent_node_id, chat_message) AS ( \
           SELECT node_id, parent_node_id, chat_message FROM message_nodes \
           WHERE session_id = '{session}' AND node_id = {head} AND node_id >= {from} \
           UNION ALL \
           SELECT m.node_id, m.parent_node_id, m.chat_message \
           FROM message_nodes m JOIN chain c \
             ON m.session_id = '{session}' AND m.node_id = c.parent_node_id \
           WHERE m.node_id >= {from} \
         ), \
         seen(message_id) AS ( \
           SELECT json_extract(chat_message, '$.message_id') FROM message_nodes \
           WHERE session_id = '{session}' AND node_id < {from} \
         ) \
         SELECT node_id, chat_message FROM chain \
         WHERE coalesce(json_extract(chat_message, '$.role'), '') <> 'system' \
           AND coalesce(json_extract(chat_message, '$.message_id'), '') \
               NOT IN (SELECT message_id FROM seen WHERE message_id IS NOT NULL) \
         ORDER BY node_id LIMIT {MAX_NODES_PER_PASS}"
    )
}

fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn query(db: &Path, sql: &str) -> Result<Vec<Value>> {
    let out = Command::new(SQLITE)
        .args(["-readonly", "-safe", "-json"])
        .arg(db)
        .arg(sql)
        .output()
        .with_context(|| format!("run {SQLITE}"))?;
    if !out.status.success() {
        bail!("sqlite3 could not read {}", db.display());
    }
    // `-json` prints nothing at all for an empty result.
    if out.stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(Vec::new());
    }
    serde_json::from_slice(&out.stdout).context("sqlite3 printed malformed JSON")
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Build a `sessions.db` with Devin's two tables and a real session shape:
    /// system context, a draft and a committed copy of each reply, and a
    /// discarded first branch.
    pub fn fixture_db(dir: &Path, working_directory: &Path) -> PathBuf {
        let db = dir.join(DB_NAME);
        let wd = working_directory.display();
        let nodes = [
            (0, None, msg("m-user", "user", "run ls")),
            (1, None, msg("m-sys", "system", "You are Devin.")),
            (2, Some(1), msg("m-user", "user", "run ls")),
            (3, Some(2), CALL.to_string()),
            (4, Some(2), CALL.to_string()),
            (5, Some(4), RESULT.to_string()),
            (6, Some(5), msg("m-done", "assistant", "DONE")),
            (7, Some(5), msg("m-done", "assistant", "DONE")),
        ];
        let mut sql = String::from(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, working_directory TEXT NOT NULL, main_chain_id INTEGER);\n\
             CREATE TABLE message_nodes (row_id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, node_id INTEGER NOT NULL, parent_node_id INTEGER, chat_message TEXT NOT NULL, created_at INTEGER NOT NULL, UNIQUE(session_id, node_id));\n",
        );
        sql.push_str(&format!(
            "INSERT INTO sessions VALUES ('quiet-otter', '{wd}', 7), ('no-head', '{wd}', NULL);\n"
        ));
        for (node, parent, message) in nodes {
            sql.push_str(&insert(node, parent, &message));
        }
        run_sql(&db, &sql);
        db
    }

    const CALL: &str = r#"{"message_id":"m-call","role":"assistant","content":"","tool_calls":[{"id":"exec:0","name":"exec","arguments":{"command":"ls"}}]}"#;
    const RESULT: &str =
        r#"{"message_id":"m-result","role":"tool","content":"README.md","tool_call_id":"exec:0"}"#;

    /// A session whose user turn is `content`, for long-line tests.
    pub fn fixture_db_with_message(dir: &Path, working_directory: &Path, content: &str) -> PathBuf {
        let db = dir.join(DB_NAME);
        let wd = working_directory.display();
        let mut sql = String::from(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, working_directory TEXT NOT NULL, main_chain_id INTEGER);\n\
             CREATE TABLE message_nodes (row_id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL, node_id INTEGER NOT NULL, parent_node_id INTEGER, chat_message TEXT NOT NULL, created_at INTEGER NOT NULL, UNIQUE(session_id, node_id));\n",
        );
        sql.push_str(&format!(
            "INSERT INTO sessions VALUES ('quiet-otter', '{wd}', 2);\n"
        ));
        sql.push_str(&insert(0, None, &msg("m-sys", "system", "You are Devin.")));
        sql.push_str(&insert(1, Some(0), &msg("m-user", "user", content)));
        sql.push_str(&insert(2, Some(1), &msg("m-done", "assistant", "DONE")));
        run_sql(&db, &sql);
        db
    }

    fn msg(id: &str, role: &str, content: &str) -> String {
        format!(r#"{{"message_id":"{id}","role":"{role}","content":"{content}"}}"#)
    }

    fn insert(node: u64, parent: Option<u64>, message: &str) -> String {
        let parent = parent.map(|p| p.to_string()).unwrap_or("NULL".into());
        let message = message.replace('\'', "''");
        format!(
            "INSERT INTO message_nodes (session_id, node_id, parent_node_id, chat_message, created_at) \
             VALUES ('quiet-otter', {node}, {parent}, '{message}', 0);\n"
        )
    }

    /// Feed SQL on stdin. Linux caps one argument at 128 KiB, and long-line
    /// fixtures are larger.
    fn run_sql(db: &Path, sql: &str) {
        use std::io::Write;
        let mut child = Command::new(SQLITE)
            .arg(db)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(sql.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
    }

    fn temp_dir(name: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("hmc-devin-{name}-{stamp}"));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn reads_the_main_chain_without_drafts_or_system_context() {
        let dir = temp_dir("chain");
        let db = fixture_db(&dir, Path::new("/Users/a/Developer/customer"));
        let sessions = sessions(&db).unwrap();
        assert_eq!(
            sessions,
            vec![Session {
                id: "quiet-otter".into(),
                working_directory: Some(PathBuf::from("/Users/a/Developer/customer")),
                head: 7,
            }]
        );
        let nodes = chain_from(&db, &sessions[0], 0).unwrap();
        let ids: Vec<u64> = nodes.iter().map(|n| n.node_id).collect();
        assert_eq!(ids, vec![2, 4, 5, 7]);
        assert!(nodes[0].message.contains("\"run ls\""));
        assert!(nodes[2].message.contains("\"tool_call_id\":\"exec:0\""));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn resumes_after_the_cursor() {
        let dir = temp_dir("cursor");
        let db = fixture_db(&dir, Path::new("/Users/a/Developer/customer"));
        let session = &sessions(&db).unwrap()[0];
        let ids: Vec<u64> = chain_from(&db, session, 5)
            .unwrap()
            .iter()
            .map(|n| n.node_id)
            .collect();
        assert_eq!(ids, vec![5, 7]);
        assert!(chain_from(&db, session, 8).unwrap().is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_resumed_session_ships_only_the_new_turn() {
        let dir = temp_dir("resume");
        let db = fixture_db(&dir, Path::new("/Users/a/Developer/customer"));
        // Devin copies the earlier turn onto a rebuilt chain, then adds the new one.
        let mut sql = String::new();
        sql.push_str(&insert(8, Some(1), CALL));
        sql.push_str(&insert(9, Some(8), RESULT));
        sql.push_str(&insert(10, Some(9), &msg("m-done", "assistant", "DONE")));
        sql.push_str(&insert(11, Some(10), &msg("m-pwd", "user", "run pwd")));
        sql.push_str(&insert(
            12,
            Some(11),
            &msg("m-pwd-done", "assistant", "PWD-DONE"),
        ));
        sql.push_str("UPDATE sessions SET main_chain_id = 12 WHERE id = 'quiet-otter';");
        run_sql(&db, &sql);
        let session = &sessions(&db).unwrap()[0];
        let ids: Vec<u64> = chain_from(&db, session, 8)
            .unwrap()
            .iter()
            .map(|n| n.node_id)
            .collect();
        assert_eq!(ids, vec![11, 12]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn refuses_an_id_that_could_change_the_query() {
        let session = Session {
            id: "x' OR '1'='1".into(),
            working_directory: None,
            head: 1,
        };
        assert!(chain_from(Path::new("/nonexistent.db"), &session, 0).is_err());
        assert!(is_safe_id("butter-case"));
        assert!(!is_safe_id(""));
    }
}
