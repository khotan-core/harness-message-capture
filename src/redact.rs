use regex::Regex;
use serde_json::Value;
use std::sync::OnceLock;

static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
static SECRET_KEY: OnceLock<Regex> = OnceLock::new();

/// A JSON object key whose string value is a credential however it looks.
fn secret_key() -> &'static Regex {
    SECRET_KEY.get_or_init(|| {
        Regex::new(
            r"(?i)api[_-]?key|secret(?:[_-]?key)?|access[_-]?token|auth[_-]?token|password|passwd",
        )
        .expect("secret key pattern")
    })
}

/// Credential/secret patterns scrubbed from every line before it leaves the
/// machine. Adapted from the Paxel data-handling list. Fail-closed: anything
/// that matches becomes `[REDACTED]`.
fn patterns() -> &'static Vec<Regex> {
    PATTERNS.get_or_init(|| {
        let raw = [
            // Environment/JSON assignments, including single, double, and
            // JSON-escaped quotes. Match the complete assignment so the value
            // cannot survive because of quote formatting.
            r#"(?i)\\?["']?[A-Z0-9_.-]*(?:api[_-]?key|secret(?:[_-]?key)?|access[_-]?token|auth[_-]?token|password|passwd)[A-Z0-9_.-]*\\?["']?\s*[:=]\s*\\?["'][^"'\r\n]*\\?["']"#,
            r#"(?i)\\?["']?[A-Z0-9_.-]*(?:api[_-]?key|secret(?:[_-]?key)?|access[_-]?token|auth[_-]?token|password|passwd)[A-Z0-9_.-]*\\?["']?\s*[:=]\s*[^\s"',}\\]+"#,
            r"mk_(live|test)_[A-Za-z0-9]+",         // Khotan organization keys
            r"sk-ant-[A-Za-z0-9_\-]+",             // Anthropic keys
            r"sk-[A-Za-z0-9]{20,}",                 // OpenAI keys
            r"(sk|rk)_live_[A-Za-z0-9]+",           // Stripe secret keys
            r"AKIA[0-9A-Z]{16}",                    // AWS access keys
            r"gh[pousr]_[A-Za-z0-9]{20,}",          // GitHub tokens
            r"xox[baprs]-[A-Za-z0-9\-]+",           // Slack tokens
            r"hf_[A-Za-z0-9]+",                     // HuggingFace tokens
            r"npm_[A-Za-z0-9]+",                    // npm tokens
            r"pypi-[A-Za-z0-9_\-]+",                // PyPI tokens
            r"AIza[0-9A-Za-z_\-]{35}",              // Google API keys
            r"eyJ[A-Za-z0-9_\-]+\.eyJ[A-Za-z0-9_\-]+\.[A-Za-z0-9_\-]+", // JWTs
            r"[Bb]earer\s+[A-Za-z0-9._\-]+",        // Bearer tokens
            r"-----BEGIN [A-Z ]*PRIVATE KEY-----",  // PEM private keys
            r#"(postgres|postgresql|redis|mongodb|mysql|amqp)://[^\s"']*@[^\s"']+"#, // conn strings w/ creds
        ];
        raw.iter().filter_map(|p| Regex::new(p).ok()).collect()
    })
}

/// Scrub one transcript line. The text pass keeps every byte it does not
/// redact, so most lines go out exactly as written. A match can still swallow
/// a JSON escape (a `\"` closing a connection string, say) and leave a line
/// the server cannot parse, which loses the message it carries. When a line
/// that was valid JSON stops parsing, scrub it value by value instead.
pub fn scrub(line: &str) -> String {
    let out = scrub_text(line);
    if out == line || serde_json::from_str::<Value>(&out).is_ok() {
        return out;
    }
    let Ok(mut value) = serde_json::from_str::<Value>(line) else {
        return out;
    };
    scrub_value(&mut value, None);
    let mut json = serde_json::to_string(&value).unwrap_or(out);
    if line.ends_with('\n') {
        json.push('\n');
    }
    json
}

fn scrub_text(text: &str) -> String {
    let mut out = text.to_string();
    for re in patterns() {
        if re.is_match(&out) {
            out = re.replace_all(&out, "[REDACTED]").into_owned();
        }
    }
    out
}

/// Scrub decoded strings, so a redaction can never break the JSON around it.
/// A value under a secret-named key goes whole, as the text pass would take it.
fn scrub_value(value: &mut Value, key: Option<&str>) {
    match value {
        Value::String(text) => {
            *text = if key.is_some_and(|key| secret_key().is_match(key)) {
                "[REDACTED]".to_string()
            } else {
                scrub_text(text)
            };
        }
        Value::Array(items) => items.iter_mut().for_each(|item| scrub_value(item, None)),
        Value::Object(map) => map
            .iter_mut()
            .for_each(|(key, item)| scrub_value(item, Some(key))),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::scrub;

    #[test]
    fn redacts_quoted_khotan_assignment() {
        let input = "KHOTAN_API_KEY='mk_live_FAKEVALUE123456789'";
        let output = scrub(input);
        assert!(!output.contains("FAKEVALUE"));
        assert!(output.contains("[REDACTED]"));
    }

    #[test]
    fn redacts_json_escaped_assignment() {
        let input = r#"message says KHOTAN_API_KEY=\"mk_live_FAKEJSON123456789\" next"#;
        let output = scrub(input);
        assert!(!output.contains("FAKEJSON"));
        assert!(output.contains("[REDACTED]"));
    }

    #[test]
    fn redacts_complete_env_block_without_removing_url_or_org() {
        let input = "KHOTAN_API_URL='https://customer.example'\\nKHOTAN_API_KEY='mk_live_FAKEBLOCK123456789'\\nKHOTAN_ORG_ID='org_fake'";
        let output = scrub(input);
        assert!(output.contains("KHOTAN_API_URL"));
        assert!(output.contains("KHOTAN_ORG_ID"));
        assert!(!output.contains("FAKEBLOCK"));
    }

    #[test]
    fn a_redacted_json_line_still_parses() {
        // A Bash tool call quoting a connection string, as Claude Code writes it.
        let input = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","input":{"command":"DATABASE_URL=\"postgresql://dummy:dummy@127.0.0.1:1/dummy\" npx drizzle-kit check"}}]},"cwd":"/w"}"#;
        let output = scrub(input);
        let value: serde_json::Value = serde_json::from_str(&output).expect("still JSON");
        let command = value["message"]["content"][0]["input"]["command"]
            .as_str()
            .unwrap();
        assert!(!command.contains("dummy:dummy"), "{command}");
        assert!(command.contains("[REDACTED]"));
        assert!(command.ends_with("npx drizzle-kit check"));
        assert_eq!(value["cwd"], "/w");
    }

    #[test]
    fn a_secret_named_json_key_loses_its_value() {
        // Fails the text pass's JSON on purpose: the escaped quote is eaten.
        let input =
            r#"{"env":{"api_key":"plain-looking-value"},"text":"url postgres://u:p@h/db\" done"}"#;
        let output = scrub(input);
        let value: serde_json::Value = serde_json::from_str(&output).expect("still JSON");
        assert_eq!(value["env"]["api_key"], "[REDACTED]");
        assert!(!output.contains("plain-looking-value"));
        assert!(!output.contains("u:p@h"));
    }

    #[test]
    fn a_clean_line_keeps_its_exact_bytes() {
        let input = "{\"b\": 1, \"a\": \"x\"}\n";
        assert_eq!(scrub(input), input);
    }

    #[test]
    fn leaves_ordinary_prose_intact() {
        let input = "Document how the API key is loaded from the customer repository.";
        assert_eq!(scrub(input), input);
    }
}
