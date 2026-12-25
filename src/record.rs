use serde::{Deserialize, Serialize};

/// Wire schema for newly captured records. Pending spool rows may still be `v1`.
/// v4 adds `line_part`.
pub const SCHEMA: &str = "v4";

/// One part of a long line sent in ordered parts. Every part of one line
/// shares `seq` and `captured_at_ms`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinePart {
    /// Lowercase hex SHA-256 of the whole redacted line.
    pub id: String,
    /// This part's position, from 0.
    pub index: u32,
    /// How many parts the line has.
    pub count: u32,
}

/// One captured, redacted transcript line plus provenance. Deliberately generic:
/// the client stays dumb and ships redacted raw JSONL lines; the server parses
/// per-tool semantics later.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Record {
    pub schema: String,
    pub tool: String,
    pub project: String,
    pub session_id: String,
    /// Root chat. Equals `session_id` for a root transcript. `None` only on a
    /// v1 row that was queued before this field existed.
    #[serde(default)]
    pub thread_id: Option<String>,
    /// `"root"` or `"subagent"`. `None` only on a queued v1 row.
    #[serde(default)]
    pub agent_role: Option<String>,
    /// Byte offset of this line in the source file. `None` only on a queued v1
    /// row. Serialized as JSON `null` so the server hash treats it as absent.
    #[serde(default)]
    pub seq: Option<u64>,
    pub captured_at_ms: u128,
    /// Redacted JSONL line content.
    pub line: String,
    /// Git remote of the checkout, with any credentials removed. v3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<String>,
    /// Branch the session ran on, from the transcript or the checkout. v3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Commit at capture time, when the source or checkout records one. v3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// What started the session, such as `t3-code` or `claude-code-cli`. v3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    /// Session that spawned this one, for a subagent. v3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// True when the observer cut `line` to fit one upload. v3.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub line_truncated: bool,
    /// Size of the source line in bytes, set only when it was cut. v3.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_bytes: Option<u64>,
    /// Set when `line` is one part of a long line. The server joins the parts. v4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_part: Option<LinePart>,
}

pub fn now_ms() -> u128 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_record_deserializes_and_reserializes_null_fields() {
        let json = r#"{"schema":"v1","tool":"cursor","project":"p","session_id":"s","captured_at_ms":1,"line":"{}"}"#;
        let record: Record = serde_json::from_str(json).unwrap();
        assert!(record.thread_id.is_none());
        assert!(record.agent_role.is_none());
        assert!(record.seq.is_none());
        let out = serde_json::to_value(&record).unwrap();
        assert_eq!(out["seq"], serde_json::Value::Null);
        assert_eq!(out["thread_id"], serde_json::Value::Null);
        assert_eq!(out["agent_role"], serde_json::Value::Null);
        assert_ne!(out["seq"], serde_json::json!(0));
    }

    #[test]
    fn line_part_is_left_out_when_absent_and_round_trips_when_set() {
        let record = Record {
            schema: SCHEMA.to_string(),
            line: "{}".to_string(),
            ..Record::default()
        };
        let out = serde_json::to_value(&record).unwrap();
        assert!(out.get("line_part").is_none());

        let part = LinePart {
            id: "ab".repeat(32),
            index: 1,
            count: 3,
        };
        let record = Record {
            line_part: Some(part.clone()),
            ..record
        };
        let json = serde_json::to_string(&record).unwrap();
        let back: Record = serde_json::from_str(&json).unwrap();
        assert_eq!(back.line_part, Some(part));
        assert_eq!(
            serde_json::to_value(&record).unwrap()["line_part"],
            serde_json::json!({ "id": "ab".repeat(32), "index": 1, "count": 3 })
        );
    }
}
