use crate::proto::{home_dir, PressureTier};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;
use std::time::Instant;
use once_cell::sync::Lazy;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistSample {
    pub ts: i64,
    pub ram_used_pct: f64,
    pub swap_used_pct: f64,
    pub temp_c: f64,
}

static HIST: Lazy<Mutex<Vec<HistSample>>> = Lazy::new(|| Mutex::new(Vec::new()));
static HIST_LAST: Lazy<Mutex<Option<Instant>>> = Lazy::new(|| Mutex::new(None));

pub fn record_history(snap: &ResourceSnapshot) {
    let should = if let Ok(mut g) = HIST_LAST.lock() {
        let ok = g.map(|t| t.elapsed().as_secs() >= 10).unwrap_or(true);
        if ok { *g = Some(Instant::now()); }
        ok
    } else { false };
    if !should { return; }
    let ram_pct = if snap.mem_total_mb > 0 {
        ((snap.mem_total_mb.saturating_sub(snap.mem_available_mb)) as f64 / snap.mem_total_mb as f64) * 100.0
    } else { 0.0 };
    if let Ok(mut h) = HIST.lock() {
        h.push(HistSample {
            ts: chrono::Utc::now().timestamp(),
            ram_used_pct: (ram_pct * 10.0).round() / 10.0,
            swap_used_pct: (snap.swap_used_pct * 10.0).round() / 10.0,
            temp_c: (snap.battery_temp_c * 10.0).round() / 10.0,
        });
        if h.len() > 30 {
            let drop_n = h.len() - 30;
            h.drain(0..drop_n);
        }
    }
}

pub fn history() -> Vec<HistSample> {
    HIST.lock().map(|h| h.clone()).unwrap_or_default()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JanitorItem {
    pub path: String,
    pub bytes: u64,
    pub mb: f64,
    pub safe_to_clean: bool,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceSnapshot {
    pub tier: PressureTier,
    pub tier_reasons: Vec<String>,
    pub mem_total_mb: u64,
    pub mem_available_mb: u64,
    pub swap_total_mb: u64,
    pub swap_used_mb: u64,
    pub swap_used_pct: f64,
    pub load_1m: f64,
    pub disk_total_gb: f64,
    pub disk_free_gb: f64,
    pub visible_procs: usize,
    pub phantom_budget_warn: bool,
    pub battery_pct: i64,
    pub battery_temp_c: f64,
    pub charging: bool,
    pub recommended_actions: Vec<String>,
    pub top_rss_mb: Vec<(u32, u64, String)>,
}

fn read_meminfo() -> (u64, u64, u64, u64) {
    let txt = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let mut mt = 0u64;
    let mut ma = 0u64;
    let mut st = 0u64;
    let mut sf = 0u64;
    for ln in txt.lines() {
        let mut parts = ln.split_whitespace();
        let k = parts.next().unwrap_or("");
        let v: u64 = parts.next().and_then(|x| x.parse().ok()).unwrap_or(0);
        match k {
            "MemTotal:" => mt = v / 1024,
            "MemAvailable:" => ma = v / 1024,
            "SwapTotal:" => st = v / 1024,
            "SwapFree:" => sf = v / 1024,
            _ => {}
        }
    }
    (mt, ma, st, st.saturating_sub(sf))
}

fn read_load_1m() -> f64 {
    fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse().ok())
        .unwrap_or(0.0)
}

fn disk_usage(path: &str) -> (f64, f64) {
    unsafe {
        let Ok(cpath) = std::ffi::CString::new(path) else { return (0.0, 0.0) };
        let mut vfs: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(cpath.as_ptr(), &mut vfs) != 0 {
            return (0.0, 0.0);
        }
        let bsize = vfs.f_frsize as f64;
        let tot = (vfs.f_blocks as f64) * bsize / 1e9;
        let free = (vfs.f_bavail as f64) * bsize / 1e9;
        (tot, free)
    }
}

pub fn scan_procs() -> (usize, Vec<(u32, u64, String)>) {
    let mut count = 0usize;
    let mut rows = Vec::new();
    let Ok(rd) = fs::read_dir("/proc") else { return (0, rows) };
    for ent in rd.flatten() {
        let fname = ent.file_name();
        let s = fname.to_string_lossy();
        let Ok(pid) = s.parse::<u32>() else { continue };
        count += 1;
        let status = fs::read_to_string(format!("/proc/{}/status", pid)).unwrap_or_default();
        let mut rss_mb = 0u64;
        for ln in status.lines() {
            if ln.starts_with("VmRSS:") {
                rss_mb = ln.split_whitespace().nth(1).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0) / 1024;
                break;
            }
        }
        if rss_mb >= 30 {
            let cmd = fs::read(format!("/proc/{}/cmdline", pid))
                .ok()
                .map(|b| String::from_utf8_lossy(&b).replace('\0', " ").trim().chars().take(80).collect::<String>())
                .unwrap_or_default();
            rows.push((pid, rss_mb, cmd));
        }
    }
    rows.sort_by(|a, b| b.1.cmp(&a.1));
    rows.truncate(12);
    (count, rows)
}

static BATT_CACHE: once_cell::sync::Lazy<std::sync::Mutex<Option<(std::time::Instant, (i64, f64, bool))>>> =
    once_cell::sync::Lazy::new(|| std::sync::Mutex::new(None));
static BATT_REFRESHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static BATT_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static BATT_MISSES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
const BATT_TTL_SECS: u64 = 30;

pub fn batt_cache_stats() -> (u64, u64) {
    (
        BATT_HITS.load(std::sync::atomic::Ordering::Relaxed),
        BATT_MISSES.load(std::sync::atomic::Ordering::Relaxed),
    )
}

fn fetch_battery_now() -> (i64, f64, bool) {
    let out = Command::new("timeout").args(["3", "termux-battery-status"]).output()
        .or_else(|_| Command::new("termux-battery-status").output());
    let Ok(o) = out else { return (-1, 0.0, true) };
    if !o.status.success() { return (-1, 0.0, true); }
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&o.stdout) else { return (-1, 0.0, true) };
    let pct = v["percentage"].as_i64().unwrap_or(-1);
    let temp = v["temperature"].as_f64().unwrap_or(0.0);
    let plugged = v["plugged"].as_str().unwrap_or("").to_uppercase();
    let charging = !plugged.is_empty() && plugged != "UNPLUGGED" && plugged != "0";
    (pct, temp, charging)
}

/// Non-blocking stale-while-revalidate battery reader: returns cached value in <0.1ms
/// and refreshes in a single background thread so /v1/cockpit never stalls ~900ms on expiry.
pub fn read_battery() -> (i64, f64, bool) {
    let stale = if let Ok(guard) = BATT_CACHE.lock() {
        if let Some((at, vals)) = *guard {
            if at.elapsed().as_secs() < BATT_TTL_SECS {
                BATT_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return vals;
            }
            Some(vals)
        } else {
            None
        }
    } else {
        None
    };
    if BATT_REFRESHING.compare_exchange(
        false, true, std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::Relaxed,
    ).is_ok() {
        BATT_MISSES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::thread::spawn(move || {
            let vals = fetch_battery_now();
            if vals.0 >= 0 || stale.is_none() {
                if let Ok(mut guard) = BATT_CACHE.lock() {
                    *guard = Some((std::time::Instant::now(), vals));
                }
            }
            BATT_REFRESHING.store(false, std::sync::atomic::Ordering::Release);
        });
    }
    stale.unwrap_or((-1, 0.0, true))
}

pub fn snapshot() -> ResourceSnapshot {
    let (mem_total_mb, mem_available_mb, swap_total_mb, swap_used_mb) = read_meminfo();
    let swap_used_pct = if swap_total_mb > 0 { (swap_used_mb as f64 / swap_total_mb as f64) * 100.0 } else { 0.0 };
    let load_1m = read_load_1m();
    let (disk_total_gb, disk_free_gb) = disk_usage(&home_dir());
    let (visible_procs, top_rss_mb) = scan_procs();
    let (battery_pct, battery_temp_c, charging) = read_battery();

    let mut tier = PressureTier::Green;
    let mut reasons = Vec::new();
    let mut actions = Vec::new();

    let bump = |cur: &mut PressureTier, next: PressureTier| {
        let rank = |t: PressureTier| match t {
            PressureTier::Green => 0,
            PressureTier::Yellow => 1,
            PressureTier::Orange => 2,
            PressureTier::Red => 3,
        };
        if rank(next) > rank(*cur) { *cur = next; }
    };

    if mem_available_mb > 0 && mem_available_mb < 1200 {
        bump(&mut tier, PressureTier::Red);
        reasons.push(format!("RAM avail {} MB < 1200", mem_available_mb));
    } else if mem_available_mb > 0 && mem_available_mb < 2000 {
        bump(&mut tier, PressureTier::Orange);
        reasons.push(format!("RAM avail {} MB < 2000", mem_available_mb));
    } else if mem_available_mb > 0 && mem_available_mb < 3000 {
        bump(&mut tier, PressureTier::Yellow);
        reasons.push(format!("RAM avail {} MB < 3000", mem_available_mb));
    }

    if swap_used_pct >= 75.0 {
        bump(&mut tier, PressureTier::Red);
        reasons.push(format!("swap {:.0}% >= 75%", swap_used_pct));
    } else if swap_used_pct >= 50.0 {
        bump(&mut tier, PressureTier::Orange);
        reasons.push(format!("swap {:.0}% >= 50%", swap_used_pct));
    } else if swap_used_pct >= 25.0 {
        bump(&mut tier, PressureTier::Yellow);
        reasons.push(format!("swap {:.0}% >= 25%", swap_used_pct));
    }

    if battery_temp_c >= 42.0 {
        bump(&mut tier, PressureTier::Red);
        reasons.push(format!("temp {:.1} C >= 42", battery_temp_c));
    } else if battery_temp_c >= 40.0 {
        bump(&mut tier, PressureTier::Orange);
        reasons.push(format!("temp {:.1} C >= 40", battery_temp_c));
    } else if battery_temp_c >= 38.0 {
        bump(&mut tier, PressureTier::Yellow);
        reasons.push(format!("temp {:.1} C >= 38", battery_temp_c));
    }

    if battery_pct >= 0 && !charging {
        if battery_pct < 8 {
            bump(&mut tier, PressureTier::Red);
            reasons.push(format!("battery {}% discharging < 8%", battery_pct));
        } else if battery_pct < 20 {
            bump(&mut tier, PressureTier::Orange);
            reasons.push(format!("battery {}% discharging < 20%", battery_pct));
        }
    }

    let phantom_budget_warn = visible_procs >= 28;
    if phantom_budget_warn {
        bump(&mut tier, PressureTier::Yellow);
        reasons.push(format!("visible procs {} >= 28 (Android default phantom cap 32)", visible_procs));
    }

    if disk_free_gb > 0.0 && disk_free_gb < 2.0 {
        bump(&mut tier, PressureTier::Red);
        reasons.push(format!("disk free {:.1} GB < 2 GB", disk_free_gb));
    }

    match tier {
        PressureTier::Green => actions.push("all systems nominal".into()),
        PressureTier::Yellow => {
            actions.push("reap idle duplicate MCP processes".into());
            actions.push("suspend idle Bot Screen (Xvnc/Chromium)".into());
            actions.push("route heavy builds/jobs to InstaBox VPS or Colab CLI".into());
        }
        PressureTier::Orange => {
            actions.push("pause non-critical local background jobs".into());
            actions.push("hold wake-lock only for active voice/critical cron".into());
        }
        PressureTier::Red => {
            actions.push("checkpoint and pause local heavy tasks & Hermes until recovery".into());
            actions.push("keep minimal jarvis-core + alerts alive".into());
        }
    }

    let snap = ResourceSnapshot {
        tier, tier_reasons: reasons, mem_total_mb, mem_available_mb,
        swap_total_mb, swap_used_mb, swap_used_pct, load_1m,
        disk_total_gb, disk_free_gb, visible_procs, phantom_budget_warn,
        battery_pct, battery_temp_c, charging, recommended_actions: actions, top_rss_mb,
    };
    record_history(&snap);
    snap
}

fn dir_size(path: &Path) -> u64 {
    let mut tot = 0u64;
    if let Ok(md) = fs::symlink_metadata(path) {
        if md.is_file() { return md.len(); }
        if !md.is_dir() { return 0; }
    } else {
        return 0;
    }
    if let Ok(rd) = fs::read_dir(path) {
        for e in rd.flatten() {
            tot = tot.saturating_add(dir_size(&e.path()));
        }
    }
    tot
}

static JANITOR_CACHE: once_cell::sync::Lazy<std::sync::Mutex<Option<(std::time::Instant, Vec<JanitorItem>)>>> =
    once_cell::sync::Lazy::new(|| std::sync::Mutex::new(None));
static JANITOR_REFRESHING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const JANITOR_TTL_SECS: u64 = 60;

fn compute_janitor_report() -> Vec<JanitorItem> {
    let h = home_dir();
    let tmp = std::env::var("TMPDIR").unwrap_or_else(|_| "/data/user/0/ai.antigem/files/usr/tmp".into());
    let items = [
        (tmp, true, "temp files (clean stale files >24h after user confirmation)"),
        (format!("{}/.cache", h), true, "rebuildable app/tool caches"),
        (format!("{}/.npm", h), true, "npm download cache"),
        (format!("{}/projects/__pycache__", h), true, "Python bytecode cache"),
        (format!("{}/projects/antigem-official", h), false, "older v3-beta checkout — archive/delete only if unused"),
    ];
    items
        .into_iter()
        .map(|(p, safe, note)| {
            let bytes = dir_size(Path::new(&p));
            JanitorItem { path: p, bytes, mb: bytes as f64 / (1024.0 * 1024.0), safe_to_clean: safe, note: note.into() }
        })
        .collect()
}

pub fn refresh_janitor_bg() {
    if JANITOR_REFRESHING.compare_exchange(false, true, std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst).is_err() {
        return;
    }
    std::thread::spawn(|| {
        let res = compute_janitor_report();
        if let Ok(mut guard) = JANITOR_CACHE.lock() {
            *guard = Some((std::time::Instant::now(), res));
        }
        JANITOR_REFRESHING.store(false, std::sync::atomic::Ordering::SeqCst);
    });
}

/// Non-blocking safe dry-run storage janitor report: always returns instantly from RAM cache
/// and refreshes in the background when stale (>60s). NEVER deletes user files automatically.
pub fn janitor_report() -> Vec<JanitorItem> {
    if let Ok(guard) = JANITOR_CACHE.lock() {
        if let Some((ref at, ref vals)) = *guard {
            if at.elapsed().as_secs() >= JANITOR_TTL_SECS {
                refresh_janitor_bg();
            }
            return vals.clone();
        }
    }
    refresh_janitor_bg();
    Vec::new()
}

/// Rotates a log file when it exceeds `max_bytes`, keeping one `.1` backup.
pub fn rotate_log(path: &str, max_bytes: u64) -> Result<bool, String> {
    let p = Path::new(path);
    let Ok(md) = fs::metadata(p) else { return Ok(false) };
    if md.len() <= max_bytes { return Ok(false); }
    let bak = format!("{}.1", path);
    let _ = fs::rename(p, &bak);
    fs::write(p, b"").map_err(|e| e.to_string())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_returns_valid_values() {
        let s = snapshot();
        assert!(s.mem_total_mb > 0);
        assert!(s.visible_procs > 0);
    }
}
