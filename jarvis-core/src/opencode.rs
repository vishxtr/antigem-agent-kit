use crate::proto::ensure_msg_id;
use crate::redact::redact_str;
use base64::Engine;
use once_cell::sync::Lazy;
use serde_json::{json, Value};
use std::fs;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const FALLBACK_PORT: u16 = 42965;
static CREDS_CACHE: Lazy<Mutex<Option<(Instant, u16, String)>>> = Lazy::new(|| Mutex::new(None));
static HTTP: Lazy<reqwest::Client> = Lazy::new(|| {
    reqwest::Client::builder()
        .pool_max_idle_per_host(2)
        .timeout(Duration::from_secs(20))
        .build()
        .expect("reqwest client")
});

fn valid_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn parse_port_from_cmdline(cmd: &str) -> Option<u16> {
    let parts: Vec<&str> = cmd.split('\0').collect();
    for (i, p) in parts.iter().enumerate() {
        if *p == "--port" {
            if let Some(next) = parts.get(i + 1) {
                if let Ok(port) = next.parse::<u16>() { return Some(port); }
            }
        } else if let Some(rest) = p.strip_prefix("--port=") {
            if let Ok(port) = rest.parse::<u16>() { return Some(port); }
        }
    }
    None
}

/// Discovers live `(port, password)` strictly in-memory from `opencode serve /proc/<pid>/{cmdline,environ}`.
fn discover_server() -> Option<(u16, String)> {
    let env_pw = std::env::var("OPENCODE_SERVER_PASSWORD").ok().filter(|s| !s.is_empty());
    let rd = fs::read_dir("/proc").ok()?;
    let mut found_port: Option<u16> = None;
    let mut found_pw: Option<String> = env_pw;
    for e in rd.flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let Ok(cmd_b) = fs::read(format!("/proc/{}/cmdline", pid)) else { continue };
        let cmd = String::from_utf8_lossy(&cmd_b);
        if cmd.contains("opencode") && cmd.contains("serve") {
            if found_port.is_none() {
                found_port = parse_port_from_cmdline(&cmd);
            }
            if found_pw.is_none() {
                if let Ok(env_b) = fs::read(format!("/proc/{}/environ", pid)) {
                    for part in env_b.split(|b| *b == 0) {
                        let s = String::from_utf8_lossy(part);
                        if let Some(pw) = s.strip_prefix("OPENCODE_SERVER_PASSWORD=") {
                            if !pw.is_empty() {
                                found_pw = Some(pw.to_string());
                                break;
                            }
                        }
                    }
                }
            }
            if found_port.is_some() && found_pw.is_some() {
                break;
            }
        }
    }
    let pw = found_pw?;
    let port = found_port.unwrap_or(FALLBACK_PORT);
    Some((port, pw))
}

fn server_creds() -> Result<(u16, String), String> {
    if let Ok(g) = CREDS_CACHE.lock() {
        if let Some((ref at, port, ref pw)) = *g {
            if at.elapsed() < Duration::from_secs(30) && crate::router::tcp_open("127.0.0.1", port, 30) {
                return Ok((port, pw.clone()));
            }
        }
    }
    let (port, pw) = discover_server().ok_or_else(|| "opencode serve not found in /proc".to_string())?;
    if let Ok(mut g) = CREDS_CACHE.lock() {
        *g = Some((Instant::now(), port, pw.clone()));
    }
    Ok((port, pw))
}

pub fn live_port() -> Option<u16> {
    if let Ok((port, _)) = server_creds() {
        if crate::router::tcp_open("127.0.0.1", port, 35) {
            return Some(port);
        }
    }
    if crate::router::tcp_open("127.0.0.1", FALLBACK_PORT, 35) {
        return Some(FALLBACK_PORT);
    }
    None
}

fn auth_header_for(pw: &str) -> String {
    let tok = base64::engine::general_purpose::STANDARD.encode(format!("opencode:{}", pw));
    format!("Basic {}", tok)
}

fn clear_cache() {
    if let Ok(mut g) = CREDS_CACHE.lock() {
        *g = None;
    }
}

pub async fn get_session(session_id: &str) -> Result<Value, String> {
    if !valid_session_id(session_id) { return Err("invalid session_id".into()); }
    let (port, pw) = server_creds()?;
    let resp = HTTP
        .get(format!("http://127.0.0.1:{}/api/session/{}", port, session_id))
        .timeout(Duration::from_secs(10))
        .header("Authorization", auth_header_for(&pw))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if resp.status().as_u16() == 401 { clear_cache(); }
    if !resp.status().is_success() { return Err(format!("opencode HTTP {}", resp.status())); }
    resp.json().await.map_err(|e| e.to_string())
}

pub async fn read_messages(session_id: &str, limit: usize) -> Result<Value, String> {
    if !valid_session_id(session_id) { return Err("invalid session_id".into()); }
    let (port, pw) = server_creds()?;
    let resp = HTTP
        .get(format!("http://127.0.0.1:{}/api/session/{}/message?limit={}", port, session_id, limit.clamp(1, 100)))
        .timeout(Duration::from_secs(15))
        .header("Authorization", auth_header_for(&pw))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if resp.status().as_u16() == 401 { clear_cache(); }
    if !resp.status().is_success() { return Err(format!("opencode HTTP {}", resp.status())); }
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    Ok(crate::redact::redact_json(&v))
}

/// Idempotent prompt send (always enforces `msg_` prefix, discovers live dynamic port).
pub async fn send_prompt(session_id: &str, text: &str, msg_id: Option<&str>) -> Result<Value, String> {
    if !valid_session_id(session_id) { return Err("invalid session_id".into()); }
    let (port, pw) = server_creds()?;
    let id = ensure_msg_id(msg_id);
    let safe_text = redact_str(text);
    let resp = HTTP
        .post(format!("http://127.0.0.1:{}/api/session/{}/prompt", port, session_id))
        .timeout(Duration::from_secs(20))
        .header("Authorization", auth_header_for(&pw))
        .json(&json!({ "id": id, "text": safe_text }))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let code = resp.status();
    if code.as_u16() == 401 { clear_cache(); }
    let txt = resp.text().await.unwrap_or_default();
    if !code.is_success() {
        return Err(format!("opencode HTTP {}: {}", code, redact_str(&txt.chars().take(240).collect::<String>())));
    }
    Ok(json!({ "id": id, "port": port, "status": code.as_u16(), "body": crate::redact::redact_str(&txt.chars().take(800).collect::<String>()) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dynamic_opencode_port() {
        assert_eq!(parse_port_from_cmdline("opencode\0serve\0--port\045945\0"), Some(45945));
        assert_eq!(parse_port_from_cmdline("opencode\0serve\0--port=42965\0"), Some(42965));
        assert_eq!(parse_port_from_cmdline("opencode\0serve\0"), None);
    }
}
