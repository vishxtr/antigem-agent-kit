use crate::proto::PressureTier;
use crate::resmgr::ResourceSnapshot;
use crate::store::Store;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::Semaphore;

/// Global app-wide concurrency pool (replaces JarvisMcp.kt's per-call Semaphore(3)).
pub struct Pools {
    #[allow(dead_code)]
    pub opencode: Arc<Semaphore>,
    #[allow(dead_code)]
    pub agy: Arc<Semaphore>,
    pub hermes: Arc<Semaphore>,
    pub colab: Arc<Semaphore>,
}

impl Default for Pools {
    fn default() -> Self {
        Self {
            opencode: Arc::new(Semaphore::new(4)),
            agy: Arc::new(Semaphore::new(3)),
            hermes: Arc::new(Semaphore::new(2)),
            colab: Arc::new(Semaphore::new(2)),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteDecision {
    pub target: String, // "phone" | "instabox_vps" | "colab" | "cloud_shell" | "rustxng"
    pub reason: String,
    pub fallback: Option<String>,
}

static FREEPI_CREDITS_LEFT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(-1);

pub fn set_freepi_credits(remaining: i64) {
    FREEPI_CREDITS_LEFT.store(remaining, std::sync::atomic::Ordering::Relaxed);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelPick {
    pub provider: String,
    pub model: String,
    pub score: f64,
    pub cooling: bool,
    pub retry_after_ms: i64,
    pub reason: String,
}

/// Free-form keyword intent classifier so natural descriptions route accurately.
pub fn classify_kind(raw: &str) -> &'static str {
    let k = raw.trim().to_lowercase();
    if ["web_search", "websearch", "search", "google", "lookup", "find online"].iter().any(|p| k.contains(p)) {
        "web_search"
    } else if ["apk_build", "gradle", "rust_cross", "build", "compile", "cargo", "ndk"].iter().any(|p| k.contains(p)) {
        "apk_build"
    } else if ["ml", "gpu", "training", "long_python", "video_batch", "whisper", "ffmpeg", "colab", "notebook"].iter().any(|p| k.contains(p)) {
        "ml"
    } else {
        "general"
    }
}

/// Paid-tool HTTP 402 circuit breaker + governor-aware predictive compute router.
pub fn route_task(task_kind: &str, snap: &ResourceSnapshot) -> RouteDecision {
    let throttled = snap.battery_temp_c >= 39.0
        || (snap.battery_pct >= 0 && snap.battery_pct <= 20 && !snap.charging)
        || matches!(snap.tier, PressureTier::Orange | PressureTier::Red);
    match classify_kind(task_kind) {
        "web_search" => RouteDecision {
            target: "rustxng".into(),
            reason: "free RustXNG default (blocks paid OpenCode websearch HTTP 402)".into(),
            fallback: None,
        },
        "apk_build" => RouteDecision {
            target: "instabox_vps".into(),
            reason: "4 vCPU / 8 GiB VPS builds APK ~5m vs phone >60m/OOM".into(),
            fallback: Some("cloud_shell".into()),
        },
        "ml" => RouteDecision {
            target: "colab".into(),
            reason: "Colab CLI offloads long/GPU jobs with zero phone thermal/battery burn".into(),
            fallback: Some("instabox_vps".into()),
        },
        _ => {
            if throttled {
                RouteDecision {
                    target: "instabox_vps".into(),
                    reason: format!(
                        "governor throttled (tier={}, {:.0}°C, {}%{}) — offloading non-UI task",
                        snap.tier.as_str(), snap.battery_temp_c, snap.battery_pct, if snap.charging { " chg" } else { "" }
                    ),
                    fallback: Some("colab".into()),
                }
            } else {
                RouteDecision {
                    target: "phone".into(),
                    reason: format!("lightweight task fits phone ({} tier)", snap.tier.as_str()),
                    fallback: Some("instabox_vps".into()),
                }
            }
        }
    }
}

/// Telemetry-weighted model picker with 429 cooldown skip + graceful soonest-expiry fallback.
pub fn pick_model_ranked(store: &Store, chain: &[(String, String)]) -> (Option<(String, String)>, Vec<ModelPick>) {
    let now_ms = Utc::now().timestamp_millis();
    let cooling = store.active_cooldowns(now_ms).unwrap_or_default();
    let stats = store.telemetry_summary().unwrap_or_default();

    let mut ranked: Vec<(usize, ModelPick)> = chain.iter().enumerate().map(|(idx, (prov, model))| {
        let cool_until = cooling.iter()
            .find(|c| c.provider == *prov && c.model == *model)
            .map(|c| c.until_epoch_ms);
        let fp_left = FREEPI_CREDITS_LEFT.load(std::sync::atomic::Ordering::Relaxed);
        let fp_exhausted = prov == "freepi-cli" && fp_left == 0;
        let st = stats.iter().filter(|s| s.backend == *prov && s.model == *model);
        let mut succ = 0i64;
        let mut fail = 0i64;
        let mut lim429 = 0i64;
        let mut lat_sum = 0.0f64;
        let mut lat_n = 0i64;
        for s in st {
            succ += s.successes;
            fail += s.failures;
            lim429 += s.limit_429s;
            if s.avg_latency_ms > 0.0 {
                lat_sum += s.avg_latency_ms;
                lat_n += 1;
            }
        }
        let total = succ + fail;
        let sr = if total > 0 { (succ as f64 + 1.0) / (total as f64 + 2.0) } else { 0.75 };
        let avg_lat = if lat_n > 0 { lat_sum / lat_n as f64 } else { 1500.0 };
        let lat_penalty = (avg_lat / 10_000.0).min(0.4);
        let lim_penalty = (lim429 as f64 * 0.05).min(0.3);
        let prio_bonus = (chain.len().saturating_sub(idx) as f64) * 0.01;
        let score = ((sr - lat_penalty - lim_penalty + prio_bonus - if fp_exhausted { 1.0 } else { 0.0 }) * 1000.0).round() / 1000.0;
        let retry_after_ms = cool_until.map(|u| (u - now_ms).max(0)).unwrap_or(0);
        let reason = if fp_exhausted {
            "freepi quota exhausted (0 credits)".into()
        } else if let Some(_) = cool_until {
            format!("cooling ({}s left)", retry_after_ms / 1000)
        } else if total > 0 {
            format!("sr={:.0}% lat={:.0}ms 429s={}", sr * 100.0, avg_lat, lim429)
        } else {
            "default prior".into()
        };
        (idx, ModelPick { provider: prov.clone(), model: model.clone(), score, cooling: cool_until.is_some() || fp_exhausted, retry_after_ms, reason })
    }).collect();

    // Available models first (highest score first), otherwise soonest cooldown expiry.
    ranked.sort_by(|a, b| {
        match (a.1.cooling, b.1.cooling) {
            (false, true) => std::cmp::Ordering::Less,
            (true, false) => std::cmp::Ordering::Greater,
            (false, false) => b.1.score.partial_cmp(&a.1.score).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0)),
            (true, true) => a.1.retry_after_ms.cmp(&b.1.retry_after_ms).then(a.0.cmp(&b.0)),
        }
    });

    let picks: Vec<ModelPick> = ranked.into_iter().map(|(_, p)| p).collect();
    let best = picks.first().map(|p| (p.provider.clone(), p.model.clone()));
    (best, picks)
}

#[allow(dead_code)]
pub fn pick_model(store: &Store, chain: &[(String, String)]) -> Option<(String, String)> {
    pick_model_ranked(store, chain).0
}

/// Applies exponential backoff cooldown on HTTP 429 (30s -> 2m -> 10m).
pub fn record_429_cooldown(store: &Store, provider: &str, model: &str) -> Result<i64, String> {
    let prior = store.model_429_count(provider, model).unwrap_or(0);
    let dur_ms = match prior {
        0..=1 => 30_000,
        2 => 120_000,
        _ => 600_000,
    };
    let until = Utc::now().timestamp_millis() + dur_ms;
    store.set_cooldown(provider, model, until, "auto-429-backoff")?;
    Ok(dur_ms)
}

static LIVE_CHAIN_CACHE: once_cell::sync::Lazy<std::sync::Mutex<Option<(std::time::Instant, Vec<(String, String)>)>>> =
    once_cell::sync::Lazy::new(|| std::sync::Mutex::new(None));
static HEALTH_CACHE: once_cell::sync::Lazy<std::sync::Mutex<Option<(std::time::Instant, serde_json::Value)>>> =
    once_cell::sync::Lazy::new(|| std::sync::Mutex::new(None));

/// Reads live free models from ~/.config/opencode/opencode.json (model IDs only, never secrets; cached 5 min).
pub fn live_fallback_chain() -> Vec<(String, String)> {
    if let Ok(g) = LIVE_CHAIN_CACHE.lock() {
        if let Some((ref at, ref list)) = *g {
            if at.elapsed().as_secs() < 300 {
                return list.clone();
            }
        }
    }
    let mut chain = default_fallback_chain();
    let cfg = format!("{}/.config/opencode/opencode.json", crate::proto::home_dir());
    if let Ok(txt) = std::fs::read_to_string(&cfg) {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) {
            if let Some(provs) = v.get("providers").and_then(|p| p.as_object()) {
                let mut extra = Vec::new();
                for (pname, pv) in provs {
                    if let Some(models) = pv.get("models").and_then(|m| m.as_object()) {
                        for mid in models.keys() {
                            let low = mid.to_lowercase();
                            if low.contains("free") {
                                let pair = (pname.clone(), mid.clone());
                                if !chain.contains(&pair) {
                                    extra.push(pair);
                                }
                            }
                        }
                    }
                }
                extra.sort();
                extra.truncate(12);
                chain.extend(extra);
            }
        }
    }
    if let Ok(mut g) = LIVE_CHAIN_CACHE.lock() {
        *g = Some((std::time::Instant::now(), chain.clone()));
    }
    chain
}

pub fn tcp_open(host: &str, port: u16, timeout_ms: u64) -> bool {
    let addr = match format!("{}:{}", host, port).parse::<std::net::SocketAddr>() {
        Ok(a) => a,
        Err(_) => return false,
    };
    std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(timeout_ms)).is_ok()
}

pub async fn tcp_open_async(host: &str, port: u16, timeout_ms: u64) -> bool {
    let addr = match format!("{}:{}", host, port).parse::<std::net::SocketAddr>() {
        Ok(a) => a,
        Err(_) => return false,
    };
    matches!(
        tokio::time::timeout(
            std::time::Duration::from_millis(timeout_ms),
            tokio::net::TcpStream::connect(addr),
        ).await,
        Ok(Ok(_))
    )
}

/// Concurrent async cached (30s) live target readiness flags (non-blocking on Tokio).
pub async fn target_health_async() -> serde_json::Value {
    if let Ok(g) = HEALTH_CACHE.lock() {
        if let Some((ref at, ref val)) = *g {
            if at.elapsed().as_secs() < 30 {
                return val.clone();
            }
        }
    }
    let h = crate::proto::home_dir();
    let colab_ready = std::path::Path::new(&crate::colab::colab_bin()).is_file();
    let vps_ready = std::path::Path::new(&format!("{}/.local/bin/instabox-vps", h)).exists();
    let hermes_enabled = crate::hermes::is_enabled() && crate::hermes::is_held().is_none();
    let (h_port, rustxng_ready, tts_ready, freepi_ready, tr_ready, ft_ready, n64_ready, oc_port) = tokio::join!(
        tcp_open_async("127.0.0.1", 9121, 50),
        tcp_open_async("127.0.0.1", 8888, 50),
        tcp_open_async("127.0.0.1", 8791, 50),
        tcp_open_async("127.0.0.1", 8794, 50),
        tcp_open_async("127.0.0.1", 8788, 50),
        tcp_open_async("127.0.0.1", 8789, 50),
        tcp_open_async("127.0.0.1", 8790, 50),
        tokio::task::spawn_blocking(crate::opencode::live_port),
    );
    let opencode_ready = oc_port.ok().flatten().is_some();
    let val = serde_json::json!({
        "phone": true,
        "colab": colab_ready,
        "instabox_vps": vps_ready,
        "hermes": hermes_enabled && h_port,
        "rustxng": rustxng_ready,
        "opencode": opencode_ready,
        "tts": tts_ready,
        "freepi_cli": freepi_ready,
        "tokenrouter_proxy": tr_ready,
        "fortytwo_proxy": ft_ready,
        "nat64_proxy": n64_ready
    });
    if let Ok(mut g) = HEALTH_CACHE.lock() {
        *g = Some((std::time::Instant::now(), val.clone()));
    }
    val
}

/// Cached (30s) live target readiness flags for /v1/route (real TCP probes, no false positives).
#[allow(dead_code)]
pub fn target_health() -> serde_json::Value {
    if let Ok(g) = HEALTH_CACHE.lock() {
        if let Some((ref at, ref val)) = *g {
            if at.elapsed().as_secs() < 30 {
                return val.clone();
            }
        }
    }
    let h = crate::proto::home_dir();
    let colab_ready = std::path::Path::new(&crate::colab::colab_bin()).is_file();
    let vps_ready = std::path::Path::new(&format!("{}/.local/bin/instabox-vps", h)).exists();
    let hermes_ready = crate::hermes::is_enabled()
        && crate::hermes::is_held().is_none()
        && tcp_open("127.0.0.1", 9121, 35);
    let rustxng_ready = tcp_open("127.0.0.1", 8888, 35);
    let opencode_port = crate::opencode::live_port();
    let opencode_ready = opencode_port.is_some();
    let tts_ready = tcp_open("127.0.0.1", 8791, 35);
    let freepi_ready = tcp_open("127.0.0.1", 8794, 35);
    let tr_ready = tcp_open("127.0.0.1", 8788, 35);
    let ft_ready = tcp_open("127.0.0.1", 8789, 35);
    let n64_ready = tcp_open("127.0.0.1", 8790, 35);
    let val = serde_json::json!({
        "phone": true,
        "colab": colab_ready,
        "instabox_vps": vps_ready,
        "hermes": hermes_ready,
        "rustxng": rustxng_ready,
        "opencode": opencode_ready,
        "tts": tts_ready,
        "freepi_cli": freepi_ready,
        "tokenrouter_proxy": tr_ready,
        "fortytwo_proxy": ft_ready,
        "nat64_proxy": n64_ready
    });
    if let Ok(mut g) = HEALTH_CACHE.lock() {
        *g = Some((std::time::Instant::now(), val.clone()));
    }
    val
}

pub fn default_fallback_chain() -> Vec<(String, String)> {
    vec![
        ("opencode".into(), "muse-ember-1.1-free".into()),
        ("opencode".into(), "subq-savant-1.4-free".into()),
        ("tokenrouter".into(), "deepseek/deepseek-v4.1-flash-1214-free".into()),
        ("agy".into(), "gemini-helium".into()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn skips_cooled_model_and_blocks_paid_search() {
        let s = Store::open(":memory:").unwrap();
        let future = Utc::now().timestamp_millis() + 60_000;
        s.set_cooldown("opencode", "muse-ember-1.1-free", future, "429").unwrap();
        let pick = pick_model(&s, &default_fallback_chain()).unwrap();
        assert_eq!(pick.1, "subq-savant-1.4-free");
        let r = route_task("web_search", &crate::resmgr::snapshot());
        assert_eq!(r.target, "rustxng");
    }

    #[test]
    fn telemetry_ranks_and_all_cooling_falls_back() {
        let s = Store::open(":memory:").unwrap();
        for _ in 0..5 {
            s.record_telemetry("opencode", "muse-ember-1.1-free", "general", false, false, true, 5000).unwrap();
            s.record_telemetry("opencode", "subq-savant-1.4-free", "general", true, false, false, 600).unwrap();
        }
        let (best, _) = pick_model_ranked(&s, &default_fallback_chain());
        assert_eq!(best.unwrap().1, "subq-savant-1.4-free");
        assert_eq!(classify_kind("please compile gradle apk"), "apk_build");
        assert_eq!(classify_kind("run whisper video batch"), "ml");
        let dur = record_429_cooldown(&s, "opencode", "muse-ember-1.1-free").unwrap();
        assert_eq!(dur, 600_000);
    }
}
