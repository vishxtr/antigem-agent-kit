use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct BridgeConfig {
    pub url: String,
    pub token: String,
}

fn home_dir() -> PathBuf {
    std::env::var("HOME").map(PathBuf::from).unwrap_or_else(|_| PathBuf::from("."))
}

/// Reads `PORT=` and `TOKEN=` from `~/.config/antigem/device-access` (or env overrides).
/// Never logs or prints the token.
pub fn load_config(url_override: Option<&str>) -> BridgeConfig {
    let mut port = std::env::var("ANTIGEM_BRIDGE_PORT").unwrap_or_else(|_| "8767".into());
    let mut token = std::env::var("ANTIGEM_DEVICE_ID").unwrap_or_default();

    let path = home_dir().join(".config/antigem/device-access");
    if let Ok(content) = fs::read_to_string(&path) {
        for raw in content.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(v) = line.strip_prefix("PORT=") {
                if std::env::var("ANTIGEM_BRIDGE_PORT").is_err() {
                    let clean = v.trim().trim_matches('"').trim_matches('\'');
                    if !clean.is_empty() {
                        port = clean.to_string();
                    }
                }
            } else if let Some(v) = line.strip_prefix("TOKEN=") {
                if token.is_empty() {
                    token = v.trim().trim_matches('"').trim_matches('\'').to_string();
                }
            }
        }
    }

    let url = if let Some(u) = url_override {
        if !u.trim().is_empty() {
            u.trim().to_string()
        } else {
            std::env::var("ANTIGEM_BRIDGE_URL")
                .unwrap_or_else(|_| format!("http://127.0.0.1:{}/jarvis", port))
        }
    } else {
        std::env::var("ANTIGEM_BRIDGE_URL")
            .unwrap_or_else(|_| format!("http://127.0.0.1:{}/jarvis", port))
    };

    BridgeConfig { url, token }
}

fn parse_rpc_body(raw: &str) -> Result<Value, String> {
    let trimmed = raw.trim();
    let json_str = if trimmed.starts_with("event:") || trimmed.starts_with("data:") {
        trimmed
            .lines()
            .filter_map(|l| l.strip_prefix("data:").map(|s| s.trim()))
            .last()
            .ok_or_else(|| "empty SSE payload from AntiGem bridge".to_string())?
    } else {
        trimmed
    };
    let val: Value = serde_json::from_str(json_str)
        .map_err(|e| format!("invalid JSON from AntiGem bridge: {}", e))?;
    if let Some(err) = val.get("error").filter(|v| !v.is_null()) {
        return Err(format!("RPC error: {}", err));
    }
    Ok(val.get("result").cloned().unwrap_or(Value::Null))
}

pub async fn mcp_request(cfg: &BridgeConfig, method: &str, params: Value) -> Result<Value, String> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;

    let payload = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params
    });

    let mut last_err = String::new();
    for attempt in 0..3u64 {
        let mut req = client
            .post(&cfg.url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .json(&payload);
        if !cfg.token.is_empty() {
            req = req.header("X-Device-Id", &cfg.token);
        }
        match req.send().await {
            Ok(resp) => {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                if !status.is_success() {
                    last_err = format!("HTTP {}: {}", status.as_u16(), body);
                } else {
                    return parse_rpc_body(&body);
                }
            }
            Err(e) => {
                last_err = format!("bridge unreachable ({}): {}", cfg.url, e);
            }
        }
        if attempt < 2 {
            tokio::time::sleep(Duration::from_millis(300 * (attempt + 1))).await;
        }
    }
    Err(last_err)
}

pub async fn list_tools(cfg: &BridgeConfig) -> Result<Vec<String>, String> {
    let res = mcp_request(cfg, "tools/list", json!({})).await?;
    let arr = res
        .get("tools")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    Ok(arr
        .into_iter()
        .filter_map(|t| t.get("name").and_then(|n| n.as_str()).map(|s| s.to_string()))
        .collect())
}

pub async fn call_tool(cfg: &BridgeConfig, name: &str, args: Value) -> Result<String, String> {
    let res = mcp_request(
        cfg,
        "tools/call",
        json!({ "name": name, "arguments": args }),
    )
    .await?;
    let is_err = res.get("isError").and_then(|v| v.as_bool()).unwrap_or(false);
    let text = res
        .get("content")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    if c.get("type").and_then(|t| t.as_str()) == Some("text") {
                        c.get("text").and_then(|t| t.as_str())
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    if is_err {
        return Err(if text.is_empty() {
            format!("tool {} failed", name)
        } else {
            text
        });
    }
    Ok(text)
}

pub async fn status(cfg: &BridgeConfig) -> Result<Value, String> {
    let tools = list_tools(cfg).await?;
    let needed = [
        "jarvis_teams_list",
        "jarvis_teams_create_member",
        "jarvis_teams_update_member",
        "jarvis_teams_delete_member",
        "jarvis_teams_create_team",
        "jarvis_teams_delete_team",
        "jarvis_teams_create_group",
        "jarvis_teams_routines",
        "jarvis_teams_routine_create",
        "jarvis_teams_routine_do",
        "jarvis_teams_held",
        "jarvis_teams_held_do",
        "jarvis_teams_company",
    ];
    let missing: Vec<&str> = needed
        .iter()
        .copied()
        .filter(|n| !tools.iter().any(|t| t == n))
        .collect();
    Ok(json!({
        "url": cfg.url,
        "ok": missing.is_empty(),
        "total_tools": tools.len(),
        "missing": missing
    }))
}

pub async fn send(
    cfg: &BridgeConfig,
    to: &str,
    text: &str,
    as_kind: &str,
    title: Option<&str>,
) -> Result<String, String> {
    let mut args = json!({
        "to": to,
        "text": text,
        "as": if as_kind == "message" { "message" } else { "task" }
    });
    if let Some(t) = title.filter(|s| !s.trim().is_empty()) {
        args["title"] = Value::String(t.trim().to_string());
    }
    call_tool(cfg, "jarvis_teams_send", args).await
}

pub async fn apply_blueprint(cfg: &BridgeConfig, path: &str) -> Result<Value, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("read {}: {}", path, e))?;
    let spec: Value = serde_json::from_str(&raw).map_err(|e| format!("parse {}: {}", path, e))?;

    let list_raw = call_tool(cfg, "jarvis_teams_list", json!({})).await?;
    let existing: Value = serde_json::from_str(&list_raw)
        .map_err(|e| format!("parse jarvis_teams_list: {}", e))?;
    if !existing.get("attached").and_then(|v| v.as_bool()).unwrap_or(false) {
        return Err(existing
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("Teams is not ready yet")
            .to_string());
    }

    let mut existing_members = std::collections::HashSet::new();
    if let Some(arr) = existing.get("members").and_then(|v| v.as_array()) {
        for m in arr {
            if let Some(n) = m.get("name").and_then(|v| v.as_str()) {
                existing_members.insert(n.to_lowercase());
            }
        }
    }
    let mut existing_teams = std::collections::HashSet::new();
    if let Some(arr) = existing.get("teams").and_then(|v| v.as_array()) {
        for t in arr {
            if let Some(n) = t.get("name").and_then(|v| v.as_str()) {
                existing_teams.insert(n.to_lowercase());
            }
        }
    }

    let mut actions = Vec::<String>::new();

    if let Some(members) = spec.get("members").and_then(|v| v.as_array()) {
        for m in members {
            let name = m.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
            if name.is_empty() {
                continue;
            }
            if existing_members.contains(&name.to_lowercase()) {
                let mut upd = m.clone();
                if let Some(obj) = upd.as_object_mut() {
                    obj.insert("member".into(), Value::String(name.to_string()));
                }
                call_tool(cfg, "jarvis_teams_update_member", upd).await?;
                actions.push(format!("updated member {}", name));
            } else {
                call_tool(cfg, "jarvis_teams_create_member", m.clone()).await?;
                actions.push(format!("created member {}", name));
            }
        }
    }

    if let Some(teams) = spec.get("teams").and_then(|v| v.as_array()) {
        for t in teams {
            let tname = t.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
            if tname.is_empty() {
                continue;
            }
            if existing_teams.contains(&tname.to_lowercase()) {
                actions.push(format!("exists team {}", tname));
                continue;
            }
            call_tool(cfg, "jarvis_teams_create_team", t.clone()).await?;
            actions.push(format!("created team {}", tname));
        }
    }

    if let Some(company) = spec.get("company") {
        if company.is_object() {
            call_tool(cfg, "jarvis_teams_company", company.clone()).await?;
            actions.push("updated company autonomy settings".into());
        }
    }

    if let Some(routines) = spec.get("routines").and_then(|v| v.as_array()) {
        for r in routines {
            call_tool(cfg, "jarvis_teams_routine_create", r.clone()).await?;
            let title = r.get("title").and_then(|v| v.as_str()).unwrap_or("routine");
            actions.push(format!("created routine {}", title));
        }
    }

    Ok(json!({ "ok": true, "actions": actions }))
}

pub async fn run_cli(args: &[String]) -> Result<Value, String> {
    let mut url_override: Option<String> = None;
    let mut rest: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--url" {
            if let Some(u) = args.get(i + 1) {
                url_override = Some(u.clone());
                i += 2;
                continue;
            }
        }
        rest.push(args[i].as_str());
        i += 1;
    }

    let cfg = load_config(url_override.as_deref());
    let sub = rest.first().copied().unwrap_or("status");

    match sub {
        "status" => status(&cfg).await,
        "list" => {
            let s = call_tool(&cfg, "jarvis_teams_list", json!({})).await?;
            serde_json::from_str(&s).map_err(|e| format!("{}: {}", e, s))
        }
        "routines" => {
            let s = call_tool(&cfg, "jarvis_teams_routines", json!({})).await?;
            serde_json::from_str(&s).map_err(|e| format!("{}: {}", e, s))
        }
        "held" => {
            let s = call_tool(&cfg, "jarvis_teams_held", json!({})).await?;
            serde_json::from_str(&s).map_err(|e| format!("{}: {}", e, s))
        }
        "company" => {
            let s = call_tool(&cfg, "jarvis_teams_company", json!({})).await?;
            serde_json::from_str(&s).map_err(|e| format!("{}: {}", e, s))
        }
        "send" => {
            let to = rest.get(1).copied().ok_or("usage: jarvis-core teams send <to> <text> [--as task|message]")?;
            let text = rest.get(2).copied().ok_or("usage: jarvis-core teams send <to> <text> [--as task|message]")?;
            let as_kind = if rest.windows(2).any(|w| w[0] == "--as" && w[1] == "message") {
                "message"
            } else {
                "task"
            };
            let out = send(&cfg, to, text, as_kind, None).await?;
            Ok(json!({ "ok": true, "message": out }))
        }
        "apply" => {
            let path = rest.get(1).copied().ok_or("usage: jarvis-core teams apply <file.json>")?;
            apply_blueprint(&cfg, path).await
        }
        other => Err(format!(
            "unknown teams subcommand '{}'; use: status|list|routines|held|company|send|apply",
            other
        )),
    }
}
