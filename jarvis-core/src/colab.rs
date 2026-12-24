use crate::proto::home_dir;
use crate::redact::redact_str;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColabResult {
    pub ok: bool,
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub binary: String,
}

/// Resolves ~/.local/bin/colab explicitly (never depends on stripped shell PATH).
pub fn colab_bin() -> String {
    format!("{}/.local/bin/colab", home_dir())
}

pub fn is_installed() -> bool {
    Path::new(&colab_bin()).is_file()
}

pub async fn run_cmd(args: &[String], timeout_s: u64) -> Result<ColabResult, String> {
    let bin = colab_bin();
    if !Path::new(&bin).is_file() {
        return Err(format!("colab CLI not found at {}", bin));
    }
    // Safety block: prevent billing/interactive REPL hangs inside automated daemon calls.
    if let Some(first) = args.first().map(|s| s.as_str()) {
        if matches!(first, "pay" | "repl" | "console") {
            return Err(format!("colab '{}' is interactive/billing-only; run directly with user confirmation", first));
        }
    }
    let fut = Command::new(&bin)
        .args(args)
        .env("PYTHONUNBUFFERED", "1")
        .output();
    let out = tokio::time::timeout(Duration::from_secs(timeout_s.clamp(5, 3600)), fut)
        .await
        .map_err(|_| format!("colab {:?} timed out after {}s", args, timeout_s))?
        .map_err(|e| format!("colab spawn failed: {}", e))?;

    Ok(ColabResult {
        ok: out.status.success(),
        exit_code: out.status.code().unwrap_or(-1),
        stdout: redact_str(&String::from_utf8_lossy(&out.stdout).chars().take(8000).collect::<String>()),
        stderr: redact_str(&String::from_utf8_lossy(&out.stderr).chars().take(4000).collect::<String>()),
        binary: bin,
    })
}

pub async fn sessions() -> Result<ColabResult, String> {
    run_cmd(&["sessions".into()], 30).await
}

#[allow(dead_code)]
pub async fn status(session: Option<&str>) -> Result<ColabResult, String> {
    let mut a = vec!["status".into()];
    if let Some(s) = session.filter(|s| !s.trim().is_empty()) { a.push(s.into()); }
    run_cmd(&a, 30).await
}

#[allow(dead_code)]
pub async fn stop(session: &str) -> Result<ColabResult, String> {
    run_cmd(&["stop".into(), session.into()], 45).await
}
