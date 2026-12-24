use chrono::Utc;
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::Mutex;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgUiEvent {
    pub id: String,
    pub ts: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub source: String,
    pub payload: Value,
}

static EVENTS: Lazy<Mutex<Vec<AgUiEvent>>> = Lazy::new(|| Mutex::new(Vec::new()));

pub fn emit(event_type: &str, source: &str, payload: Value) {
    let ev = AgUiEvent {
        id: format!("ev_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]),
        ts: Utc::now().to_rfc3339(),
        event_type: event_type.to_string(),
        source: source.to_string(),
        payload: crate::redact::redact_json(&payload),
    };
    if let Ok(mut g) = EVENTS.lock() {
        g.push(ev);
        if g.len() > 64 {
            let drop_n = g.len() - 64;
            g.drain(0..drop_n);
        }
    }
}

pub fn recent(limit: usize) -> Vec<AgUiEvent> {
    let lim = limit.clamp(1, 64);
    EVENTS
        .lock()
        .map(|g| g.iter().rev().take(lim).cloned().collect())
        .unwrap_or_default()
}

/// Rust-native pre/post-tool Guardrail check (zero Python/transformer RAM overhead).
pub fn check_guardrail(kind: &str, input: &str) -> Value {
    let (redacted, secrets_masked) = crate::redact::redact(input);
    let low = input.to_ascii_lowercase();
    let mut reasons = Vec::new();
    let mut risk = "LOW";

    match kind {
        "command" | "shell" => {
            for (pat, msg) in [
                ("rm -rf /", "destructive root delete"),
                ("mkfs", "filesystem format command"),
                ("dd if=", "raw disk write command"),
                (":(){ :|:& };:", "fork bomb pattern"),
                ("chmod -r 777 /", "recursive world-writable root chmod"),
                ("curl ", "network shell download (review source)"),
            ] {
                if low.contains(pat) {
                    reasons.push(msg.to_string());
                    risk = if pat == "curl " { "MED" } else { "CRITICAL" };
                }
            }
        }
        "url" | "webhook" => {
            let (ok, why) = crate::nod::NodStore::open(":memory:")
                .map(|n| n.check_firewall(input))
                .unwrap_or((false, "firewall init failed".into()));
            if !ok {
                reasons.push(why);
                risk = "HIGH";
            }
        }
        "path" => {
            if input.contains("..") {
                reasons.push("path contains parent traversal '..'".into());
                risk = "HIGH";
            }
            if low.starts_with("/system") || low.starts_with("/proc/") || low.starts_with("/dev/") {
                reasons.push("protected Android system path".into());
                risk = "CRITICAL";
            }
        }
        _ => {}
    }

    if secrets_masked > 0 && risk == "LOW" {
        risk = "MED";
        reasons.push(format!("{} secret pattern(s) redacted", secrets_masked));
    }

    let allowed = risk != "CRITICAL" && !(kind == "url" || kind == "webhook" && risk == "HIGH");
    let blocked = risk == "CRITICAL" || ((kind == "url" || kind == "webhook") && risk == "HIGH");
    json!({
        "allowed": !blocked && allowed || (risk != "CRITICAL" && risk != "HIGH"),
        "blocked": blocked,
        "risk": risk,
        "secrets_masked": secrets_masked,
        "reasons": reasons,
        "redacted": redacted
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guardrails_block_destructive_and_ssrf_and_redact_secrets() {
        let cmd = check_guardrail("command", "rm -rf /");
        assert_eq!(cmd["blocked"], true);
        assert_eq!(cmd["risk"], "CRITICAL");

        let url = check_guardrail("url", "https://127.0.0.1:8795/v1/kill");
        assert_eq!(url["blocked"], true);

        let sec = check_guardrail("text", "Bearer ya29.testtoken12345678901234");
        assert_eq!(sec["secrets_masked"].as_u64().unwrap() >= 1, true);
        assert!(!sec["redacted"].as_str().unwrap().contains("ya29."));

        let ok = check_guardrail("command", "ls -la");
        assert_eq!(ok["blocked"], false);
        assert_eq!(ok["risk"], "LOW");
    }

    #[test]
    fn agui_event_ring_redacts_secrets() {
        emit("TEST_EV", "unit", json!({ "tok": "Bearer ya29.secret99999999999999" }));
        let evs = recent(5);
        assert!(!evs.is_empty());
        assert!(!evs[0].payload.to_string().contains("ya29."));
    }
}
