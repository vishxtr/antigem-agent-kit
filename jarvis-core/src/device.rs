use crate::nod::NodStore;
use crate::proto::ApiReply;
use crate::redact::redact;
use crate::store::Store;
use axum::http::StatusCode;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;

#[derive(Debug, Deserialize)]
pub struct DeviceActionReq {
    pub action: String,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize)]
pub struct PrivCmdReq {
    #[serde(default = "default_backend")]
    pub backend: String, // "rish" | "adb"
    pub cmd: String,
    #[serde(default)]
    pub dry_run: bool,
}

fn default_backend() -> String {
    "rish".to_string()
}

#[derive(Debug, Deserialize)]
pub struct VoiceDispatchReq {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub listen: bool,
    #[serde(default)]
    pub speak: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceCapabilities {
    pub termux_battery: bool,
    pub termux_notification: bool,
    pub termux_clipboard: bool,
    pub termux_volume: bool,
    pub termux_torch: bool,
    pub termux_wake_lock: bool,
    pub termux_wifi: bool,
    pub termux_open: bool,
    pub termux_stt: bool,
    pub termux_tts: bool,
    pub adb: bool,
    pub rish: bool,
}

fn bin_exists(name: &str) -> bool {
    let prefix = std::env::var("PREFIX").unwrap_or_else(|_| "/data/user/0/ai.antigem/files/usr".into());
    let cand = format!("{}/bin/{}", prefix, name);
    Path::new(&cand).is_file()
}

pub fn capabilities() -> DeviceCapabilities {
    DeviceCapabilities {
        termux_battery: bin_exists("termux-battery-status"),
        termux_notification: bin_exists("termux-notification"),
        termux_clipboard: bin_exists("termux-clipboard-get"),
        termux_volume: bin_exists("termux-volume"),
        termux_torch: bin_exists("termux-torch"),
        termux_wake_lock: bin_exists("termux-wake-lock"),
        termux_wifi: bin_exists("termux-wifi-connectioninfo"),
        termux_open: bin_exists("termux-open"),
        termux_stt: bin_exists("termux-speech-to-text"),
        termux_tts: bin_exists("termux-tts-speak"),
        adb: bin_exists("adb"),
        rish: bin_exists("rish"),
    }
}

async fn run_cmd_timeout(prog: &str, args: &[&str], timeout_secs: u64) -> Result<String, String> {
    let mut cmd = Command::new(prog);
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| format!("{} timed out after {}s", prog, timeout_secs))?
        .map_err(|e| format!("failed to spawn {}: {}", prog, e))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("{} exited {}", prog, out.status)
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

async fn run_cmd_json(prog: &str, args: &[&str], timeout_secs: u64) -> Value {
    match run_cmd_timeout(prog, args, timeout_secs).await {
        Ok(s) => serde_json::from_str(&s).unwrap_or_else(|_| json!({ "raw": s })),
        Err(e) => json!({ "error": e }),
    }
}

pub async fn device_status(killed: bool) -> Value {
    let (battery, wifi) = tokio::join!(
        run_cmd_json("termux-battery-status", &[], 4),
        run_cmd_json("termux-wifi-connectioninfo", &[], 4),
    );
    json!({
        "killed": killed,
        "autonomy_mode": "risk-tiered",
        "capabilities": capabilities(),
        "battery": battery,
        "wifi": wifi,
    })
}

/// Risk tier for Termux/Android device actions under risk-tiered autopilot.
/// LOW and MED auto-execute; HIGH and CRITICAL are queued in nod_approvals.
pub fn classify_device_risk(action: &str) -> &'static str {
    match action {
        "battery" | "wifi" | "clipboard_get" | "notify" | "wake_lock" | "wake_unlock"
        | "volume_get" | "torch" | "open_url" | "speak" | "capabilities" => "LOW",
        "clipboard_set" | "volume_set" | "launch_app" | "ui_read" => "MED",
        "send_sms" | "call" | "delete_file" | "install_apk" | "uninstall_app" => "HIGH",
        "payment" | "factory_reset" | "wipe" => "CRITICAL",
        _ => "HIGH",
    }
}

fn has_shell_metachars(cmd: &str) -> bool {
    const BAD: &[&str] = &[";", "&&", "||", "|", "`", "$(", ">", "<", "\n", "\r"];
    BAD.iter().any(|p| cmd.contains(p))
}

/// Strict read-only allowlist for privileged adb/rish commands that may auto-run.
pub fn classify_priv_risk(cmd: &str) -> &'static str {
    let c = cmd.trim();
    if c.is_empty() || has_shell_metachars(c) {
        return "HIGH";
    }
    let lower = c.to_lowercase();
    const CRIT: &[&str] = &[
        "reboot",
        "factory_reset",
        "wipe",
        "rm -rf",
        "format",
        "mkfs",
        "dd ",
        "pm clear",
        "pm uninstall",
    ];
    if CRIT.iter().any(|k| lower.contains(k)) {
        return "CRITICAL";
    }
    const SAFE_PREFIXES: &[&str] = &[
        "getprop",
        "wm size",
        "wm density",
        "pm list ",
        "dumpsys battery",
        "dumpsys power",
        "dumpsys window",
        "dumpsys activity top",
        "settings get ",
        "ip addr",
        "uptime",
        "df -h",
        "date",
    ];
    if SAFE_PREFIXES.iter().any(|p| lower.starts_with(p)) {
        "LOW"
    } else {
        "HIGH"
    }
}

pub async fn execute_device_action(
    req: DeviceActionReq,
    store: &Arc<Store>,
    nod: &Arc<NodStore>,
    killed: &Arc<AtomicBool>,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    if killed.load(Ordering::Relaxed) {
        return Err((
            StatusCode::LOCKED,
            Json(ApiReply::err("kill switch active — resume before device actions")),
        ));
    }
    let action = req.action.trim().to_lowercase();
    let risk = classify_device_risk(&action);
    let preview = format!("device:{} target={} value={}", action, req.target, req.value);
    let (safe_preview, _) = redact(&preview);

    if req.dry_run {
        return Ok(Json(ApiReply::ok(json!({
            "dry_run": true,
            "action": action,
            "risk": risk,
            "would_auto_run": matches!(risk, "LOW" | "MED"),
            "preview": safe_preview,
        }))));
    }

    if matches!(risk, "HIGH" | "CRITICAL") {
        let appr = nod
            .request_approval("device_autopilot", &format!("device.{}", action), &req.target, &safe_preview)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiReply::err(e))))?;
        let _ = store.audit("device", &format!("queue_{}", action), &req.target, &safe_preview, "", true);
        return Ok(Json(ApiReply::ok(json!({
            "queued_for_approval": true,
            "risk": risk,
            "approval": appr,
        }))));
    }

    let res: Result<Value, String> = match action.as_str() {
        "capabilities" => Ok(serde_json::to_value(capabilities()).unwrap_or_else(|_| json!({}))),
        "battery" => Ok(run_cmd_json("termux-battery-status", &[], 4).await),
        "wifi" => Ok(run_cmd_json("termux-wifi-connectioninfo", &[], 4).await),
        "clipboard_get" => run_cmd_timeout("termux-clipboard-get", &[], 4)
            .await
            .map(|t| {
                let (safe, hits) = redact(&t);
                json!({ "text": safe, "redacted_hits": hits })
            }),
        "clipboard_set" => run_cmd_timeout("termux-clipboard-set", &[&req.value], 4)
            .await
            .map(|_| json!({ "set": true })),
        "notify" => {
            let title = if req.title.is_empty() { "Jarvis" } else { req.title.as_str() };
            run_cmd_timeout(
                "termux-notification",
                &["--title", title, "--content", &req.value],
                5,
            )
            .await
            .map(|_| json!({ "notified": true }))
        }
        "torch" => {
            let mode = if req.value.eq_ignore_ascii_case("on") { "on" } else { "off" };
            run_cmd_timeout("termux-torch", &[mode], 4)
                .await
                .map(|_| json!({ "torch": mode }))
        }
        "wake_lock" => run_cmd_timeout("termux-wake-lock", &[], 4)
            .await
            .map(|_| json!({ "wake_lock": true })),
        "wake_unlock" => run_cmd_timeout("termux-wake-unlock", &[], 4)
            .await
            .map(|_| json!({ "wake_lock": false })),
        "volume_get" => Ok(run_cmd_json("termux-volume", &[], 4).await),
        "volume_set" => {
            let stream = if req.target.is_empty() { "music" } else { req.target.as_str() };
            let level = req.value.trim();
            if level.parse::<u8>().is_err() {
                Err("volume_set value must be integer level".into())
            } else {
                run_cmd_timeout("termux-volume", &[stream, level], 4)
                    .await
                    .map(|_| json!({ "stream": stream, "level": level }))
            }
        }
        "open_url" => {
            let u = req.target.trim();
            if !(u.starts_with("https://") || u.starts_with("http://")) {
                Err("open_url only allows http:// or https://".into())
            } else {
                run_cmd_timeout("termux-open-url", &[u], 5)
                    .await
                    .map(|_| json!({ "opened": u }))
            }
        }
        "launch_app" => {
            let pkg = req.target.trim();
            if pkg.is_empty() || !pkg.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_') {
                Err("launch_app target must be a valid Android package name".into())
            } else {
                run_cmd_timeout("rish", &["-c", &format!("monkey -p {} -c android.intent.category.LAUNCHER 1", pkg)], 8)
                    .await
                    .map(|s| json!({ "launched": pkg, "output": s }))
            }
        }
        "ui_read" => {
            run_cmd_timeout("rish", &["-c", "uiautomator dump /data/local/tmp/jarvis_ui.xml && cat /data/local/tmp/jarvis_ui.xml"], 10)
                .await
                .map(|xml| {
                    let truncated: String = xml.chars().take(16000).collect();
                    json!({ "xml": truncated, "truncated": xml.len() > 16000 })
                })
        }
        "speak" => {
            let text = req.value.trim();
            if text.is_empty() {
                Err("speak requires non-empty value".into())
            } else {
                run_cmd_timeout("termux-tts-speak", &[text], 15)
                    .await
                    .map(|_| json!({ "spoken": true }))
            }
        }
        other => Err(format!("unsupported device action: {}", other)),
    };

    match res {
        Ok(data) => {
            let _ = store.audit("device", &action, &req.target, &safe_preview, "ok", true);
            Ok(Json(ApiReply::ok(json!({
                "action": action,
                "risk": risk,
                "auto_executed": true,
                "result": data,
            }))))
        }
        Err(e) => {
            let _ = store.audit("device", &action, &req.target, &safe_preview, &e, false);
            Err((StatusCode::BAD_GATEWAY, Json(ApiReply::err(e))))
        }
    }
}

pub async fn execute_priv_cmd(
    req: PrivCmdReq,
    store: &Arc<Store>,
    nod: &Arc<NodStore>,
    killed: &Arc<AtomicBool>,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    if killed.load(Ordering::Relaxed) {
        return Err((
            StatusCode::LOCKED,
            Json(ApiReply::err("kill switch active — resume before privileged commands")),
        ));
    }
    let backend = match req.backend.trim().to_lowercase().as_str() {
        "adb" => "adb",
        _ => "rish",
    };
    let cmd = req.cmd.trim();
    let risk = classify_priv_risk(cmd);
    let (safe_cmd, _) = redact(cmd);

    if req.dry_run {
        return Ok(Json(ApiReply::ok(json!({
            "dry_run": true,
            "backend": backend,
            "risk": risk,
            "would_auto_run": risk == "LOW",
            "cmd": safe_cmd,
        }))));
    }

    if risk != "LOW" {
        let appr = nod
            .request_approval("priv_autopilot", &format!("{}.exec", backend), backend, &safe_cmd)
            .map_err(|e| (StatusCode::INTERNAL_SERVER_ERROR, Json(ApiReply::err(e))))?;
        let _ = store.audit("priv", "queued_approval", backend, &safe_cmd, "", true);
        return Ok(Json(ApiReply::ok(json!({
            "queued_for_approval": true,
            "backend": backend,
            "risk": risk,
            "approval": appr,
        }))));
    }

    let out = if backend == "adb" {
        run_cmd_timeout("adb", &["shell", cmd], 10).await
    } else {
        run_cmd_timeout("rish", &["-c", cmd], 10).await
    };

    match out {
        Ok(s) => {
            let (safe_out, _) = redact(&s);
            let _ = store.audit("priv", "exec_low", backend, &safe_cmd, "ok", true);
            Ok(Json(ApiReply::ok(json!({
                "backend": backend,
                "risk": risk,
                "auto_executed": true,
                "output": safe_out,
            }))))
        }
        Err(e) => {
            let _ = store.audit("priv", "exec_low", backend, &safe_cmd, &e, false);
            Err((StatusCode::BAD_GATEWAY, Json(ApiReply::err(e))))
        }
    }
}

pub async fn voice_dispatch(
    req: VoiceDispatchReq,
    store: &Arc<Store>,
    killed: &Arc<AtomicBool>,
) -> Result<Json<ApiReply<Value>>, (StatusCode, Json<ApiReply<Value>>)> {
    let transcript = if !req.text.trim().is_empty() {
        req.text.trim().to_string()
    } else if req.listen {
        run_cmd_timeout("termux-speech-to-text", &[], 15)
            .await
            .map_err(|e| (StatusCode::BAD_GATEWAY, Json(ApiReply::err(e))))?
    } else {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ApiReply::err("provide text or set listen=true")),
        ));
    };

    let matched = crate::macros::match_macro(&transcript);
    let (reply_text, action_result) = if let Some(ref m) = matched {
        match m.id {
            "stop_all" => {
                killed.store(true, Ordering::Relaxed);
                let _ = store.audit("voice", "kill_all", "system", &transcript, "killed", true);
                (m.spoken_ack.to_string(), json!({ "killed": true }))
            }
            "resources" => {
                let snap = crate::resmgr::snapshot();
                let msg = format!(
                    "Memory {} of {} MB available, swap {:.0} percent, tier {:?}.",
                    snap.mem_available_mb, snap.mem_total_mb, snap.swap_used_pct, snap.tier
                );
                (msg, serde_json::to_value(&snap).unwrap_or_else(|_| json!({})))
            }
            "status" => {
                let (checks, snap) = crate::watch::run_checks().await;
                let ok_count = checks.iter().filter(|c| c.ok).count();
                let msg = format!("{} of {} checks healthy. Tier {:?}.", ok_count, checks.len(), snap.tier);
                (msg, json!({ "checks": checks, "resources": snap }))
            }
            _ => (m.spoken_ack.to_string(), json!({ "macro": m.id, "target": m.target })),
        }
    } else {
        (
            format!("Heard: {}. No direct macro matched; route to agent.", transcript),
            json!({ "routed": false }),
        )
    };

    let mut spoken = false;
    if req.speak {
        spoken = run_cmd_timeout("termux-tts-speak", &[&reply_text], 15).await.is_ok();
    }

    Ok(Json(ApiReply::ok(json!({
        "transcript": transcript,
        "macro": matched,
        "reply": reply_text,
        "spoken": spoken,
        "result": action_result,
    }))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn risk_classification_enforces_gates() {
        assert_eq!(classify_device_risk("battery"), "LOW");
        assert_eq!(classify_device_risk("torch"), "LOW");
        assert_eq!(classify_device_risk("clipboard_set"), "MED");
        assert_eq!(classify_device_risk("send_sms"), "HIGH");
        assert_eq!(classify_device_risk("payment"), "CRITICAL");
        assert_eq!(classify_device_risk("unknown_action"), "HIGH");
    }

    #[test]
    fn priv_allowlist_blocks_chaining_and_writes() {
        assert_eq!(classify_priv_risk("getprop ro.build.version.release"), "LOW");
        assert_eq!(classify_priv_risk("dumpsys battery"), "LOW");
        assert_eq!(classify_priv_risk("getprop foo; rm -rf /"), "HIGH");
        assert_eq!(classify_priv_risk("settings put global stay_on_while_plugged_in 3"), "HIGH");
        assert_eq!(classify_priv_risk("reboot"), "CRITICAL");
        assert_eq!(classify_priv_risk("pm uninstall com.example"), "CRITICAL");
    }
}
