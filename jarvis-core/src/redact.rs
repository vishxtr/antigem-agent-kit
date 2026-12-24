use once_cell::sync::Lazy;
use regex::Regex;

struct Rule {
    name: &'static str,
    re: Regex,
    repl: &'static str,
}

static RULES: Lazy<Vec<Rule>> = Lazy::new(|| {
    vec![
        // Google OAuth access tokens (ya29.* — catch even short/truncated leaks)
        Rule { name: "google_oauth", re: Regex::new(r"ya29\.[A-Za-z0-9._\-]{6,}").unwrap(), repl: "[redacted:google_oauth]" },
        // JWT tokens (eyJ*.*.signature — also catches short/truncated signatures)
        Rule { name: "jwt", re: Regex::new(r"eyJ[A-Za-z0-9_\-]{6,}\.eyJ[A-Za-z0-9_\-]{6,}\.[A-Za-z0-9_\-]{3,}").unwrap(), repl: "[redacted:jwt]" },
        // Authorization: Bearer / Basic headers
        Rule { name: "auth_header", re: Regex::new(r#"(?i)(authorization['"]?\s*[:=]\s*['"]?(?:bearer|basic)\s+)[^\s'"\\,}]+"#).unwrap(), repl: "${1}[redacted]" },
        // JSON/query key-value secrets
        Rule { name: "kv_secret", re: Regex::new(r#"(?i)(['"]?(?:access_token|refresh_token|id_token|bridge_token|dashboard_token|OPENCODE_SERVER_PASSWORD|api_key|apikey|client_secret|pairing_code|password)['"]?\s*[:=]\s*['"]?)([^'"\s,&}]+)"#).unwrap(), repl: "${1}[redacted]" },
        // Provider API keys (OpenAI/Anthropic/GitHub/etc.)
        Rule { name: "sk_key", re: Regex::new(r"\bsk-[A-Za-z0-9_\-]{16,}\b").unwrap(), repl: "[redacted:api_key]" },
        Rule { name: "ghp_key", re: Regex::new(r"\b(?:ghp|gho|ghu|ghs|github_pat)_[A-Za-z0-9_]{16,}\b").unwrap(), repl: "[redacted:github_token]" },
        // Telegram bot tokens
        Rule { name: "tg_bot", re: Regex::new(r"\b\d{8,12}:[A-Za-z0-9_\-]{30,}\b").unwrap(), repl: "[redacted:tg_token]" },
        // InstaBox SSH credentials (token as username in ssh target)
        Rule { name: "ssh_cred", re: Regex::new(r"\b([A-Za-z0-9_\-]{24,})@([A-Za-z0-9.\-]+\.(?:instabox|ssh|cloud|dev)[A-Za-z0-9.\-]*)").unwrap(), repl: "[redacted:ssh_user]@$2" },
    ]
});

/// Redacts secrets from outbound text before logs, capsules, lessons, or cross-session prompts.
/// Returns `(redacted_text, count_of_matches)`.
pub fn redact(input: &str) -> (String, usize) {
    let mut out = input.to_string();
    let mut hits = 0usize;
    for r in RULES.iter() {
        let mut local = 0usize;
        let replaced = r.re.replace_all(&out, |caps: &regex::Captures| {
            local += 1;
            let mut dst = String::new();
            caps.expand(r.repl, &mut dst);
            dst
        });
        if local > 0 {
            hits += local;
            out = replaced.into_owned();
        }
    }
    let _ = RULES.iter().map(|r| r.name).count();
    (out, hits)
}

pub fn redact_str(input: &str) -> String {
    redact(input).0
}

pub fn is_secret_key(key: &str) -> bool {
    let k = key.to_lowercase();
    ["token", "password", "secret", "api_key", "apikey", "pairing", "credential", "authorization", "cookie", "private_key"]
        .iter()
        .any(|pat| k.contains(pat))
}

/// Recursively masks JSON values whose keys look sensitive.
pub fn redact_json(val: &serde_json::Value) -> serde_json::Value {
    match val {
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if is_secret_key(k) {
                    out.insert(k.clone(), serde_json::Value::String("[redacted]".to_string()));
                } else {
                    out.insert(k.clone(), redact_json(v));
                }
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(arr) => serde_json::Value::Array(arr.iter().map(redact_json).collect()),
        serde_json::Value::String(s) => serde_json::Value::String(redact_str(s)),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn masks_oauth_jwt_bearer_and_kv() {
        let raw = "Authorization: Bearer ya29.a0AUAcZiZViGwLLNG1tnHWgXE5LQQd and jwt eyJhbGciOiJSUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abcDEF123456789 and password=supersecret";
        let (out, n) = redact(raw);
        assert!(n >= 3, "expected >=3 hits, got {}", n);
        assert!(!out.contains("ya29."));
        assert!(!out.contains("eyJhbGci"));
        assert!(!out.contains("supersecret"));
        // Also catch truncated 3-char JWT signatures
        let (short_out, short_n) = redact("jwt=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig");
        assert!(short_n >= 1 && !short_out.contains("eyJhbGci"), "short jwt leaked: {}", short_out);
    }
}
