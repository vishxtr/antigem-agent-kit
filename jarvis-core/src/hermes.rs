use crate::proto::home_dir;
use crate::redact::redact_str;
use futures_util::{SinkExt, StreamExt};
use once_cell::sync::Lazy;
use serde_json::{json, Value};
use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

const BRIDGE_BASE: &str = "http://127.0.0.1:9121";
const DASH_WS: &str = "ws://127.0.0.1:9119/api/ws";
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static HTTP: Lazy<reqwest::Client> = Lazy::new(|| {
    reqwest::Client::builder()
        .pool_max_idle_per_host(2)
        .timeout(Duration::from_secs(60))
        .build()
        .expect("reqwest client")
});

fn hermes_dir() -> String {
    format!("{}/.local/share/hermes", home_dir())
}

fn read_trimmed(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

pub fn bridge_token() -> Option<String> {
    read_trimmed(&format!("{}/bridge-token", hermes_dir()))
}

pub fn is_held() -> Option<i64> {
    let hold: i64 = read_trimmed(&format!("{}/hold-until", hermes_dir()))?.parse().ok()?;
    let now = chrono::Utc::now().timestamp();
    if now < hold { Some(hold) } else { None }
}

pub fn is_enabled() -> bool {
    std::path::Path::new(&format!("{}/enabled", hermes_dir())).exists()
}

/// Fixed native pair (re-pairs once on HTTP 401 across ALL routes, unlike old HermesClient.kt).
pub async fn pair() -> Result<(Option<String>, Option<String>), String> {
    let code = read_trimmed(&format!("{}/bridge-pairing-code", hermes_dir()))
        .ok_or_else(|| "missing Hermes bridge-pairing-code".to_string())?;
    let resp = HTTP
        .post(format!("{}/pair", BRIDGE_BASE))
        .timeout(Duration::from_secs(10))
        .json(&json!({ "code": code }))
        .send()
        .await
        .map_err(|e| format!("pair request failed: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("pair HTTP {}", resp.status()));
    }
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    let bt = v["bridge_token"].as_str().map(String::from);
    let dt = v["dashboard_token"].as_str().map(String::from);
    if let Some(ref d) = dt {
        let _ = fs::write(format!("{}/dashboard-token.cache", hermes_dir()), d);
    }
    Ok((bt, dt))
}

async fn bridge_request(method: reqwest::Method, path: &str, body: Option<Value>, timeout_s: u64) -> Result<Value, String> {
    // FIX 1: real per-call timeout on shared HTTP pool (zero per-call TLS rebuild!)
    let mut tok = bridge_token().ok_or_else(|| "missing Hermes bridge-token".to_string())?;

    for attempt in 0..2 {
        let mut req = HTTP.request(method.clone(), format!("{}{}", BRIDGE_BASE, path))
            .timeout(Duration::from_secs(timeout_s.clamp(5, 600)))
            .bearer_auth(&tok);
        if let Some(ref b) = body {
            req = req.json(b);
        }
        let resp = req.send().await.map_err(|e| format!("hermes bridge error: {}", e))?;
        // FIX 2: auto-re-pair on 401 across ALL bridge routes (status/exec/control/logs), not just RPC.
        if resp.status().as_u16() == 401 && attempt == 0 {
            if let Ok((Some(new_bt), _)) = pair().await {
                tok = new_bt;
                continue;
            }
        }
        let code = resp.status();
        let txt = resp.text().await.unwrap_or_default();
        if !code.is_success() {
            return Err(format!("hermes HTTP {}: {}", code.as_u16(), redact_str(&txt.chars().take(240).collect::<String>())));
        }
        return Ok(serde_json::from_str(&txt).unwrap_or_else(|_| json!({ "raw": redact_str(&txt.chars().take(2000).collect::<String>()) })));
    }
    Err("hermes bridge unauthorized after re-pair".into())
}

pub async fn status() -> Result<Value, String> {
    let mut v = bridge_request(reqwest::Method::GET, "/status", None, 10).await?;
    if let Some(obj) = v.as_object_mut() {
        obj.remove("gateway_api_8642");
        obj.insert("ok".into(), json!(true));
        obj.insert("note".into(), json!("gateway serves through dashboard :9119 (/api/ws); no separate 8642 listener"));
    }
    Ok(v)
}

pub async fn exec(argv: Vec<String>, timeout_s: u64) -> Result<Value, String> {
    if argv.is_empty() { return Err("argv is empty".into()); }
    bridge_request(
        reqwest::Method::POST,
        "/exec",
        Some(json!({ "argv": argv, "timeout": timeout_s.clamp(5, 600) })),
        timeout_s.clamp(5, 600) + 15,
    ).await
}

/// FIX 3: validates control action inside client itself.
pub async fn control(action: &str) -> Result<Value, String> {
    let act = action.trim().to_lowercase();
    if !matches!(act.as_str(), "start" | "stop" | "restart") {
        return Err("action must be start, stop, or restart".into());
    }
    bridge_request(reqwest::Method::POST, &format!("/{}", act), Some(json!({})), 60).await
}

fn should_repair_rpc_error(err: &str) -> bool {
    let low = err.to_lowercase();
    err.contains("401")
        || err.contains("403")
        || low.contains("unauthorized")
        || low.contains("forbidden")
        || low.contains("ws closed before reply")
}

/// FIX 4: pure async tokio WebSocket RPC (zero dangling OS Threads!).
pub async fn rpc(method: &str, params: Value, timeout_ms: u64) -> Result<Value, String> {
    let mut token = read_trimmed(&format!("{}/dashboard-token.cache", hermes_dir()));
    if token.is_none() {
        token = pair().await?.1;
    }
    let mut tok = token.ok_or_else(|| "no Hermes dashboard token available".to_string())?;
    for attempt in 0..2 {
        match rpc_once(&tok, method, &params, timeout_ms).await {
            Ok(v) => return Ok(v),
            Err(e) if attempt == 0 && should_repair_rpc_error(&e) => {
                if let Ok((_, Some(new_dt))) = pair().await {
                    tok = new_dt;
                    continue;
                }
                return Err(e);
            }
            Err(e) => return Err(e),
        }
    }
    Err("hermes rpc unauthorized after re-pair".into())
}

async fn rpc_once(token: &str, method: &str, params: &Value, timeout_ms: u64) -> Result<Value, String> {
    let url = format!("{}?token={}", DASH_WS, token);
    let (mut ws, _) = tokio::time::timeout(
        Duration::from_millis(timeout_ms.min(10_000)),
        tokio_tungstenite::connect_async(&url),
    )
    .await
    .map_err(|_| format!("ws connect timeout for {}", method))?
    .map_err(|e| format!("ws connect failed: {}", crate::redact::redact_str(&e.to_string())))?;

    let hello_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let call_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);

    let hello = json!({
        "jsonrpc": "2.0",
        "id": hello_id,
        "method": "client.hello",
        "params": {
            "capabilities": {
                "server_requests": true,
                "client": { "name": "jarvis-core", "version": "0.1", "kind": "daemon" }
            }
        }
    });
    ws.send(Message::Text(hello.to_string())).await.map_err(|e| e.to_string())?;

    let mut call_sent = false;
    let call_msg = json!({
        "jsonrpc": "2.0",
        "id": call_id,
        "method": method,
        "params": params
    });

    let fut = async {
        let fallback_timer = tokio::time::sleep(Duration::from_millis(1500));
        tokio::pin!(fallback_timer);
        loop {
            tokio::select! {
                _ = &mut fallback_timer, if !call_sent => {
                    call_sent = true;
                    let _ = ws.send(Message::Text(call_msg.to_string())).await;
                }
                msg = ws.next() => {
                    match msg {
                        Some(Ok(Message::Text(txt))) => {
                            let Ok(frame) = serde_json::from_str::<Value>(&txt) else { continue };
                            let f_method = frame["method"].as_str().unwrap_or("");
                            if !f_method.is_empty() && f_method != "event" && frame.get("id").is_some() {
                                let reply = json!({
                                    "jsonrpc": "2.0",
                                    "id": frame["id"],
                                    "error": { "code": -32601, "message": format!("unsupported server request {}", f_method) }
                                });
                                let _ = ws.send(Message::Text(reply.to_string())).await;
                                continue;
                            }
                            let id_val = frame.get("id").map(|v| v.to_string());
                            if id_val.as_deref() == Some(&call_id.to_string()) {
                                let _ = ws.close(None).await;
                                if let Some(err) = frame.get("error") {
                                    return Err(redact_str(&err.to_string()));
                                }
                                return Ok(frame.get("result").cloned().unwrap_or(Value::Null));
                            }
                            if id_val.as_deref() == Some(&hello_id.to_string()) && !call_sent {
                                call_sent = true;
                                ws.send(Message::Text(call_msg.to_string())).await.map_err(|e| e.to_string())?;
                            }
                        }
                        Some(Ok(Message::Close(_))) | None => return Err("ws closed before reply".into()),
                        Some(Err(e)) => return Err(format!("ws error: {}", e)),
                        _ => {}
                    }
                }
            }
        }
    };

    tokio::time::timeout(Duration::from_millis(timeout_ms.clamp(2000, 60_000)), fut)
        .await
        .map_err(|_| format!("hermes rpc {} timed out after {} ms", method, timeout_ms))?
}

#[cfg(test)]
mod tests {
    use super::should_repair_rpc_error;

    #[test]
    fn repair_triggers_on_stale_token_errors() {
        assert!(should_repair_rpc_error("ws connect failed: HTTP error: 403 Forbidden"));
        assert!(should_repair_rpc_error("ws connect failed: HTTP error: 401 Unauthorized"));
        assert!(should_repair_rpc_error("ws closed before reply"));
        assert!(!should_repair_rpc_error("hermes rpc display.status timed out after 5000 ms"));
        assert!(!should_repair_rpc_error("method not found"));
    }
}
