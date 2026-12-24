use crate::proto::home_dir;
use crate::redact::redact_str;
use crate::resmgr;
use axum::extract::Query;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use once_cell::sync::Lazy;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;

pub const DEFAULT_BRIDGE_PORT: u16 = 9121;
const MAX_PAIR_ATTEMPTS: usize = 5;
const PAIR_WINDOW_SECS: u64 = 120;
const LOG_TAIL_BYTES: u64 = 262_144;

static EMBED_BRIDGE: AtomicBool = AtomicBool::new(false);
static PAIR_ATTEMPTS: Lazy<Mutex<Vec<Instant>>> = Lazy::new(|| Mutex::new(Vec::new()));

const BLOCKED: &[(&[&str], &str)] = &[
    (&["setup"], "`hermes setup` needs a full terminal - run it in Termux"),
    (&["gateway"], "`hermes gateway` is long-running - use start/stop here or the dashboard"),
    (&["sessions", "browse"], "`hermes sessions browse` is interactive - use Sessions in the app"),
    (&["config", "edit"], "`hermes config edit` needs $EDITOR - use Config raw editor in the app"),
    (&["uninstall"], "`hermes uninstall` is refused by the bridge - run it in Termux if you really mean it"),
];

fn prefix_dir() -> String {
    std::env::var("PREFIX").unwrap_or_else(|_| "/data/user/0/ai.antigem/files/usr".into())
}

fn hermes_dir() -> String {
    format!("{}/.local/share/hermes", home_dir())
}

fn rootfs_dir() -> String {
    format!("{}/var/lib/proot-distro/containers/ubuntu/rootfs", prefix_dir())
}

fn pair_file() -> String {
    format!("{}/bridge-pairing-code", hermes_dir())
}

fn bridge_token_file() -> String {
    format!("{}/bridge-token", hermes_dir())
}

fn dash_token_file() -> String {
    format!("{}/root/.hermes/dashboard-session-token", rootfs_dir())
}

fn log_file() -> String {
    format!("{}/bridge.log", hermes_dir())
}

fn log_line(msg: &str) {
    let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
    let safe = redact_str(msg);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(log_file()) {
        let _ = writeln!(f, "[{}] {}", ts, safe);
    }
}

fn write_secret_file(path: &str, value: &str) -> Result<(), String> {
    if let Some(parent) = std::path::Path::new(path).parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = format!("{}.jc-tmp", path);
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    writeln!(f, "{}", value).map_err(|e| e.to_string())?;
    drop(f);
    fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    Ok(())
}

fn read_trimmed(path: &str) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn random_8_digits() -> String {
    let v = uuid::Uuid::new_v4().as_u128();
    format!("{:08}", (v % 100_000_000u128))
}

fn random_url_token() -> String {
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

fn ensure_pair_code() -> String {
    if let Some(v) = read_trimmed(&pair_file()) {
        return v;
    }
    let v = random_8_digits();
    let _ = write_secret_file(&pair_file(), &v);
    v
}

fn rotate_pair_code() -> String {
    let v = random_8_digits();
    let _ = write_secret_file(&pair_file(), &v);
    v
}

fn ensure_bridge_token() -> String {
    if let Some(v) = read_trimmed(&bridge_token_file()) {
        return v;
    }
    let v = random_url_token();
    let _ = write_secret_file(&bridge_token_file(), &v);
    v
}

fn ct_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_authed(headers: &HeaderMap) -> bool {
    let tok = ensure_bridge_token();
    let given = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.strip_prefix("Bearer ").unwrap_or(s).trim())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            headers
                .get("x-bridge-token")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
        });
    match given {
        Some(g) => ct_eq(g, &tok),
        None => false,
    }
}

fn supervisor_pids() -> Vec<String> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir("/proc") else { return out };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let path = format!("/proc/{}/cmdline", name);
        let Ok(raw) = fs::read(&path) else { continue };
        let cmd = String::from_utf8_lossy(&raw).replace('\0', " ");
        if cmd.trim() == "bash /root/hermes-run.sh" {
            out.push(name);
        }
    }
    out
}

fn watchdog_alive() -> bool {
    let Some(s) = read_trimmed(&format!("{}/watchdog.pid", hermes_dir())) else {
        return false;
    };
    let Ok(pid) = s.parse::<i32>() else { return false };
    if pid <= 0 {
        return false;
    }
    unsafe { libc::kill(pid, 0) == 0 }
}

fn battery_json() -> Value {
    let (pct, temp_c, charging) = resmgr::read_battery();
    if pct < 0 {
        json!({ "status": "UNKNOWN", "source": "jarvis-core-cache" })
    } else {
        json!({
            "percentage": pct,
            "temperature": temp_c,
            "status": if charging { "CHARGING" } else { "DISCHARGING" },
            "plugged": if charging { "PLUGGED_AC" } else { "UNPLUGGED" },
            "source": "jarvis-core-cache"
        })
    }
}

fn tail_log(kind: &str, lines: usize) -> String {
    let path = match kind {
        "gateway" => format!("{}/root/.hermes/logs/gateway-stdout.log", rootfs_dir()),
        "dashboard" => format!("{}/root/.hermes/logs/dashboard-stdout.log", rootfs_dir()),
        "supervisor" => format!("{}/root/.hermes/logs/supervisor.log", rootfs_dir()),
        "watchdog" => format!("{}/watchdog.log", hermes_dir()),
        "bridge" => log_file(),
        _ => return String::new(),
    };
    let Ok(mut f) = fs::File::open(&path) else { return String::new() };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(LOG_TAIL_BYTES);
    let _ = f.seek(SeekFrom::Start(start));
    let mut buf = Vec::with_capacity((len - start).min(LOG_TAIL_BYTES) as usize);
    let _ = f.read_to_end(&mut buf);
    let text = String::from_utf8_lossy(&buf);
    let all_lines: Vec<&str> = text.lines().collect();
    let keep = lines.clamp(1, 2000);
    let skip = all_lines.len().saturating_sub(keep);
    all_lines[skip..].join("\n")
}

fn shell_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".into();
    }
    if s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./:=@,+".contains(&b)) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

fn check_blocked(argv: &[String]) -> Option<&'static str> {
    if argv.is_empty() {
        return Some("empty argv");
    }
    let h0 = argv[0].to_ascii_lowercase();
    let h1 = argv.get(1).map(|s| s.to_ascii_lowercase());
    for (prefix, hint) in BLOCKED {
        if prefix.len() == 1 && h0 == prefix[0] {
            return Some(*hint);
        }
        if prefix.len() == 2 && h0 == prefix[0] && h1.as_deref() == Some(prefix[1]) {
            return Some(*hint);
        }
    }
    None
}

fn tail_chars(s: &str, max_chars: usize) -> String {
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_string();
    }
    s.chars().skip(total - max_chars).collect()
}

fn child_path_env() -> String {
    let cur = std::env::var("PATH").unwrap_or_default();
    format!("{}/bin:{}/.local/bin:{}", prefix_dir(), home_dir(), cur)
}

async fn run_ctl(action: &str) -> Result<(bool, String), String> {
    let bin = format!("{}/.local/bin/hermes-ctl", home_dir());
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.arg(action).env("PATH", child_path_env()).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(60), cmd.output())
        .await
        .map_err(|_| "timed out".to_string())?
        .map_err(|e| e.to_string())?;
    let mut combined = String::from_utf8_lossy(&out.stdout).to_string();
    combined.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok((out.status.success(), tail_chars(combined.trim(), 4000)))
}

async fn run_hermes(argv: &[String], timeout_s: u64) -> Result<(i32, String), String> {
    let mut parts = Vec::with_capacity(argv.len() + 1);
    parts.push("hermes".to_string());
    for a in argv {
        parts.push(shell_quote(a));
    }
    let inner = parts.join(" ");
    let bin = format!("{}/.local/bin/hermes-proot", home_dir());
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.arg(inner).env("PATH", child_path_env()).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(timeout_s.clamp(5, 600)), cmd.output())
        .await
        .map_err(|_| "timed out".to_string())?
        .map_err(|e| e.to_string())?;
    let mut combined = String::from_utf8_lossy(&out.stdout).to_string();
    combined.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok((out.status.code().unwrap_or(-1), tail_chars(&combined, 200_000)))
}

async fn health_ep() -> Json<Value> {
    Json(json!({ "ok": true, "service": "hermes-bridge", "version": 1, "engine": "jarvis-core" }))
}

async fn pair_ep(body: axum::body::Bytes) -> (StatusCode, Json<Value>) {
    {
        let mut guard = PAIR_ATTEMPTS.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        guard.retain(|t| now.duration_since(*t).as_secs() < PAIR_WINDOW_SECS);
        if guard.len() >= MAX_PAIR_ATTEMPTS {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                Json(json!({ "error": "too many pairing attempts - wait a minute" })),
            );
        }
    }
    let parsed: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let code = parsed.get("code").and_then(|v| v.as_str()).unwrap_or("").trim();
    let expected = ensure_pair_code();
    if code.is_empty() || !ct_eq(code, &expected) {
        if let Ok(mut guard) = PAIR_ATTEMPTS.lock() {
            guard.push(Instant::now());
        }
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "wrong pairing code" })));
    }
    rotate_pair_code();
    log_line("paired a client (rust bridge)");
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "dashboard_url": "http://127.0.0.1:9119",
            "dashboard_ws": "ws://127.0.0.1:9119/api/ws",
            "dashboard_token": read_trimmed(&dash_token_file()).unwrap_or_default(),
            "bridge_token": ensure_bridge_token(),
            "bridge_url": format!("http://127.0.0.1:{}", DEFAULT_BRIDGE_PORT),
        })),
    )
}

async fn status_ep(headers: HeaderMap) -> (StatusCode, Json<Value>) {
    if !is_authed(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized - pair first (POST /pair)" })),
        );
    }
    let (wd, pids, d9119, g8642, dt_set) = tokio::join!(
        tokio::task::spawn_blocking(watchdog_alive),
        tokio::task::spawn_blocking(supervisor_pids),
        crate::router::tcp_open_async("127.0.0.1", 9119, 150),
        crate::router::tcp_open_async("127.0.0.1", 8642, 150),
        tokio::task::spawn_blocking(|| read_trimmed(&dash_token_file()).is_some()),
    );
    (
        StatusCode::OK,
        Json(json!({
            "watchdog": wd.unwrap_or(false),
            "supervisor_pids": pids.unwrap_or_default(),
            "dashboard_9119": d9119,
            "gateway_api_8642": g8642,
            "battery": battery_json(),
            "dashboard_token_set": dt_set.unwrap_or(false),
            "engine": "jarvis-core"
        })),
    )
}

async fn logs_ep(headers: HeaderMap, Query(q): Query<HashMap<String, String>>) -> (StatusCode, Json<Value>) {
    if !is_authed(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized - pair first (POST /pair)" })),
        );
    }
    let kind = q.get("kind").cloned().unwrap_or_else(|| "gateway".into());
    let lines = q.get("lines").and_then(|s| s.parse::<usize>().ok()).unwrap_or(300);
    let k2 = kind.clone();
    let log = tokio::task::spawn_blocking(move || tail_log(&k2, lines))
        .await
        .unwrap_or_default();
    (StatusCode::OK, Json(json!({ "kind": kind, "log": log })))
}

async fn ctrl_handler(action: &'static str, headers: HeaderMap) -> (StatusCode, Json<Value>) {
    if !is_authed(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized - pair first (POST /pair)" })),
        );
    }
    match run_ctl(action).await {
        Ok((ok, output)) => (StatusCode::OK, Json(json!({ "ok": ok, "output": output }))),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))),
    }
}

async fn exec_ep(headers: HeaderMap, body: axum::body::Bytes) -> (StatusCode, Json<Value>) {
    if !is_authed(&headers) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "unauthorized - pair first (POST /pair)" })),
        );
    }
    let parsed: Value = serde_json::from_slice(&body).unwrap_or_else(|_| json!({}));
    let argv: Vec<String> = parsed
        .get("argv")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .take(32)
                .map(|x| match x {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some(hint) = check_blocked(&argv) {
        return (
            StatusCode::OK,
            Json(json!({ "blocked": true, "code": 2, "output": "", "hint": hint })),
        );
    }
    let timeout_s = parsed.get("timeout").and_then(|v| v.as_u64()).unwrap_or(120).clamp(5, 600);
    match run_hermes(&argv, timeout_s).await {
        Ok((code, output)) => (
            StatusCode::OK,
            Json(json!({ "blocked": false, "code": code, "output": output })),
        ),
        Err(e) if e == "timed out" => (
            StatusCode::OK,
            Json(json!({ "blocked": false, "code": -1, "output": "timed out" })),
        ),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": e }))),
    }
}

pub fn spawn_embedded_bridge() {
    if std::env::var("JARVIS_EMBEDDED_PROXIES").as_deref() == Ok("0")
        || std::env::var("JARVIS_EMBEDDED_HERMES_BRIDGE").as_deref() == Ok("0")
    {
        return;
    }
    let port = std::env::var("HERMES_BRIDGE_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(DEFAULT_BRIDGE_PORT);

    tokio::spawn(async move {
        let addr = format!("127.0.0.1:{}", port);
        match TcpListener::bind(&addr).await {
            Ok(listener) => {
                let _ = fs::create_dir_all(hermes_dir());
                ensure_pair_code();
                ensure_bridge_token();
                EMBED_BRIDGE.store(true, Ordering::Relaxed);
                log_line(&format!("rust bridge listening on 127.0.0.1:{}", port));
                eprintln!("jarvis-core proxy [hermes-bridge] listening on http://{}", addr);
                let app = Router::new()
                    .route("/health", get(health_ep))
                    .route("/pair", post(pair_ep))
                    .route("/status", get(status_ep))
                    .route("/logs", get(logs_ep))
                    .route("/start", post(|h: HeaderMap| ctrl_handler("start", h)))
                    .route("/stop", post(|h: HeaderMap| ctrl_handler("stop", h)))
                    .route("/restart", post(|h: HeaderMap| ctrl_handler("restart", h)))
                    .route("/exec", post(exec_ep));
                let _ = axum::serve(listener, app).await;
                EMBED_BRIDGE.store(false, Ordering::Relaxed);
            }
            Err(e) => eprintln!("jarvis-core proxy [hermes-bridge] skipped: {}", e),
        }
    });
}

pub fn bridge_status() -> Value {
    json!({
        "port": DEFAULT_BRIDGE_PORT,
        "open": crate::router::tcp_open("127.0.0.1", DEFAULT_BRIDGE_PORT, 35),
        "embedded": EMBED_BRIDGE.load(Ordering::Relaxed)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_commands_match_python_bridge() {
        assert!(check_blocked(&[]).is_some());
        assert!(check_blocked(&["setup".into()]).is_some());
        assert!(check_blocked(&["GATEWAY".into(), "start".into()]).is_some());
        assert!(check_blocked(&["sessions".into(), "browse".into()]).is_some());
        assert!(check_blocked(&["config".into(), "edit".into()]).is_some());
        assert!(check_blocked(&["uninstall".into()]).is_some());
        assert!(check_blocked(&["status".into()]).is_none());
        assert!(check_blocked(&["sessions".into(), "list".into()]).is_none());
    }

    #[test]
    fn shell_quote_handles_spaces_and_single_quotes() {
        assert_eq!(shell_quote("status"), "status");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote("hello world"), "'hello world'");
        assert_eq!(shell_quote("a'b"), "'a'\"'\"'b'");
    }
}
