use crate::hermes;
use crate::proto::{autonomy_dir, home_dir};
use crate::resmgr;
use chrono::Local;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static AUTO_SYNCS: AtomicU64 = AtomicU64::new(0);
static AUTO_SLEEPS: AtomicU64 = AtomicU64::new(0);
static BOT_SCREEN_TICKS: AtomicU64 = AtomicU64::new(0);
static GOVERNOR_THROTTLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn auto_stats() -> (u64, u64) {
    (AUTO_SYNCS.load(Ordering::Relaxed), AUTO_SLEEPS.load(Ordering::Relaxed))
}

pub fn governor_mode() -> &'static str {
    if GOVERNOR_THROTTLED.load(Ordering::Relaxed) { "THROTTLED" } else { "NORMAL" }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckResult {
    pub key: String,
    pub ok: bool,
    pub detail: String,
}

static TTS_HTTP: once_cell::sync::Lazy<reqwest::Client> = once_cell::sync::Lazy::new(|| {
    reqwest::Client::builder().timeout(Duration::from_secs(4)).build().expect("tts http client")
});

async fn check_tts() -> CheckResult {
    let client = &*TTS_HTTP;
    let probe = client.get("http://127.0.0.1:8791/health").send().await;
    if probe.is_err() {
        // Safe self-heal once via idempotent start.sh
        let script = format!("{}/.local/share/jarvis-tts/start.sh", home_dir());
        if Path::new(&script).is_file() {
            let _ = tokio::process::Command::new(&script).output().await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }
    match client.get("http://127.0.0.1:8791/health").send().await {
        Ok(r) if r.status().is_success() => {
            let v: serde_json::Value = r.json().await.unwrap_or_default();
            let fails = v["synth_failures"].as_i64().unwrap_or(0);
            if fails > 0 {
                CheckResult { key: "tts".into(), ok: false, detail: format!("synth_failures={}", fails) }
            } else {
                CheckResult { key: "tts".into(), ok: true, detail: "ok".into() }
            }
        }
        Ok(r) => CheckResult { key: "tts".into(), ok: false, detail: format!("HTTP {}", r.status()) },
        Err(e) => CheckResult { key: "tts".into(), ok: false, detail: format!("unreachable ({})", e) },
    }
}

async fn check_hermes() -> CheckResult {
    if !hermes::is_enabled() {
        return CheckResult { key: "hermes".into(), ok: true, detail: "off by user request".into() };
    }
    if let Some(until) = hermes::is_held() {
        let dt = chrono::DateTime::from_timestamp(until, 0)
            .map(|d| d.with_timezone(&Local).format("%H:%M").to_string())
            .unwrap_or_else(|| until.to_string());
        return CheckResult { key: "hermes".into(), ok: true, detail: format!("held by user until {}", dt) };
    }
    if let Err(first_err) = hermes::status().await {
        // Safe self-heal once via ensure.sh (which respects enabled flag & hold-until).
        let ensure = format!("{}/.local/share/hermes/ensure.sh", home_dir());
        if Path::new(&ensure).is_file() {
            let _ = tokio::process::Command::new(&ensure).output().await;
            tokio::time::sleep(Duration::from_secs(3)).await;
        }
        let _ = first_err;
    }
    match hermes::status().await {
        Ok(v) => {
            let mut bad = Vec::new();
            if !v["watchdog"].as_bool().unwrap_or(false) { bad.push("watchdog"); }
            if !v["dashboard_9119"].as_bool().unwrap_or(false) { bad.push("dashboard_9119"); }
            if v["supervisor_pids"].as_array().map(|a| a.is_empty()).unwrap_or(true) { bad.push("supervisor"); }
            if bad.is_empty() {
                CheckResult { key: "hermes".into(), ok: true, detail: "ok".into() }
            } else {
                CheckResult { key: "hermes".into(), ok: false, detail: format!("down: {}", bad.join(", ")) }
            }
        }
        Err(e) => CheckResult { key: "hermes".into(), ok: false, detail: e },
    }
}

fn check_build() -> CheckResult {
    let dir = format!("{}/projects/antigem-v209", home_dir());
    let mut best: Option<(String, u64, std::time::SystemTime)> = None;
    if let Ok(rd) = fs::read_dir(&dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if (name.starts_with("AntiGemPro-v209") || name.starts_with("AntiGemDev-v209")) && name.ends_with(".apk") {
                if let Ok(md) = e.metadata() {
                    let mt = md.modified().unwrap_or(std::time::UNIX_EPOCH);
                    if best.as_ref().map(|b| mt > b.2).unwrap_or(true) {
                        best = Some((name, md.len(), mt));
                    }
                }
            }
        }
    }
    if let Some((name, sz, _)) = best {
        let mb = sz as f64 / (1024.0 * 1024.0);
        CheckResult {
            key: "build".into(),
            ok: true,
            detail: format!("{} ready ({:.1} MB; VPS builds primary)", name, mb),
        }
    } else {
        CheckResult { key: "build".into(), ok: true, detail: "no local v209 APK (use InstaBox VPS)".into() }
    }
}

fn check_colab() -> CheckResult {
    let bin = crate::colab::colab_bin();
    let log = format!("{}/.config/colab-cli/colab.log", home_dir());
    if !Path::new(&bin).is_file() {
        return CheckResult { key: "colab".into(), ok: false, detail: "colab binary missing".into() };
    }
    let log_sz = fs::metadata(&log).map(|m| m.len()).unwrap_or(0);
    if log_sz > 1024 {
        CheckResult { key: "colab".into(), ok: false, detail: format!("colab.log grew to {} bytes (check DEBUG logging)", log_sz) }
    } else {
        CheckResult { key: "colab".into(), ok: true, detail: format!("ready (log {}B)", log_sz) }
    }
}

fn check_drift() -> CheckResult {
    let reps = crate::config::check_drift();
    let bad: Vec<String> = reps.iter().filter(|r| !r.in_sync).map(|r| r.group.clone()).collect();
    if bad.is_empty() {
        return CheckResult { key: "config_drift".into(), ok: true, detail: "in sync".into() };
    }
    let no_auto = Path::new(&format!("{}/no-auto-sync", crate::proto::data_dir())).exists();
    if !no_auto && bad.iter().any(|g| g == "opencode_mcp") {
        if let Ok(_) = crate::config::sync_group("opencode_mcp") {
            AUTO_SYNCS.fetch_add(1, Ordering::Relaxed);
            let still_bad: Vec<String> = crate::config::check_drift()
                .iter().filter(|r| !r.in_sync).map(|r| format!("{} ({} keys)", r.group, r.diff_keys.len())).collect();
            if still_bad.is_empty() {
                return CheckResult { key: "config_drift".into(), ok: true, detail: "auto-synced opencode_mcp".into() };
            }
            return CheckResult { key: "config_drift".into(), ok: true, detail: format!("drift: {}", still_bad.join("; ")) };
        }
    }
    let detail: Vec<String> = reps.iter().filter(|r| !r.in_sync).map(|r| format!("{} ({} keys)", r.group, r.diff_keys.len())).collect();
    CheckResult { key: "config_drift".into(), ok: true, detail: format!("drift: {}", detail.join("; ")) }
}

/// Thermal & Battery Governor + auto-sleep idle Hermes Bot Screen.
/// Under THROTTLED mode (temp >= 39C, low unplugged battery <= 20%, or ORANGE/RED), sleeps Bot Screen in 1 tick.
/// Optional auto-reap runs under RED pressure or if ~/.local/share/jarvis-core/auto-reap exists.
pub async fn maybe_auto_sleep_bot_screen(snap: &resmgr::ResourceSnapshot) {
    let throttled = snap.battery_temp_c >= 39.0
        || (snap.battery_pct >= 0 && snap.battery_pct <= 20 && !snap.charging)
        || matches!(snap.tier, crate::proto::PressureTier::Orange | crate::proto::PressureTier::Red);
    GOVERNOR_THROTTLED.store(throttled, Ordering::Relaxed);

    let auto_reap_flag = Path::new(&format!("{}/auto-reap", crate::proto::data_dir())).exists();
    if auto_reap_flag || matches!(snap.tier, crate::proto::PressureTier::Red) {
        let _ = crate::mcpmux::reap_duplicates(false);
    }

    if !hermes::is_enabled() || hermes::is_held().is_some() { return; }
    if Path::new(&format!("{}/no-auto-sleep", crate::proto::data_dir())).exists() { return; }
    if matches!(snap.tier, crate::proto::PressureTier::Green) && !throttled {
        BOT_SCREEN_TICKS.store(0, Ordering::Relaxed);
        return;
    }
    let Ok(st) = hermes::rpc("display.status", serde_json::json!({}), 8_000).await else { return };
    if st["running"].as_bool().unwrap_or(false) {
        let ticks = BOT_SCREEN_TICKS.fetch_add(1, Ordering::Relaxed) + 1;
        let threshold = if throttled { 1 } else { 2 };
        if ticks >= threshold {
            if hermes::rpc("display.stop", serde_json::json!({}), 15_000).await.is_ok() {
                AUTO_SLEEPS.fetch_add(1, Ordering::Relaxed);
                BOT_SCREEN_TICKS.store(0, Ordering::Relaxed);
            }
        }
    } else {
        BOT_SCREEN_TICKS.store(0, Ordering::Relaxed);
    }
}

pub async fn run_checks() -> (Vec<CheckResult>, resmgr::ResourceSnapshot) {
    let snap = resmgr::snapshot();
    // Safe size-capped log rotation (512 KB cap)
    let ad = autonomy_dir();
    let _ = resmgr::rotate_log(&format!("{}/watchdog.log", ad), 512 * 1024);
    let _ = resmgr::rotate_log(&format!("{}/narrator.log", ad), 512 * 1024);
    let _ = resmgr::rotate_log(&format!("{}/jarvis-core.out", ad), 512 * 1024);

    let (tts, hermes_r) = tokio::join!(check_tts(), check_hermes());
    let results = vec![
        tts,
        hermes_r,
        check_build(),
        check_colab(),
        check_drift(),
        CheckResult {
            key: "resources".into(),
            ok: !matches!(snap.tier, crate::proto::PressureTier::Red),
            detail: format!(
                "{} | RAM {}/{} MB | swap {:.0}% | procs {} | {:.1} GB free",
                snap.tier.as_str(), snap.mem_available_mb, snap.mem_total_mb,
                snap.swap_used_pct, snap.visible_procs, snap.disk_free_gb
            ),
        },
        CheckResult {
            key: "thermal".into(),
            ok: snap.battery_temp_c < 42.0,
            detail: format!(
                "{:.0} C, {}%{}",
                snap.battery_temp_c,
                snap.battery_pct,
                if snap.charging { ", charging" } else { "" }
            ),
        },
    ];
    (results, snap)
}

pub fn write_status_md(results: &[CheckResult]) {
    let path = format!("{}/STATUS.md", autonomy_dir());
    let mut lines = vec![format!("# Watchdog status (jarvis-core Rust) — {}", Local::now().format("%F %T")), String::new()];
    for r in results {
        lines.push(format!("- {} `{}`: {}", if r.ok { "OK" } else { "PROBLEM" }, r.key, r.detail));
    }
    lines.push(String::new());
    lines.push("Managed by `jarvis-core` (zero Python poll forks) · Kill switch: `jarvis-core kill`.".into());
    let tmp = format!("{}.jc-tmp", path);
    if fs::write(&tmp, lines.join("\n") + "\n").is_ok() {
        let _ = fs::rename(&tmp, &path);
    }
}
