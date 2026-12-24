use serde::{Deserialize, Serialize};
use std::fs;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcGroup {
    pub group: String,
    pub count: usize,
    pub rss_mb: u64,
    pub pids: Vec<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpAudit {
    pub total_procs: usize,
    pub total_rss_mb: u64,
    pub duplicate_rss_mb: u64,
    pub groups: Vec<ProcGroup>,
    pub recommendations: Vec<String>,
}

/// Scans /proc for duplicate idle MCP servers, Node proxies, and desktop browser renderers.
/// Read-only audit by default (never blindly kills active parent MCP sessions).
pub fn audit_mcps() -> McpAudit {
    let specs: [(&str, &[&str]); 6] = [
        ("open-pencil-mcp", &["@open-pencil/mcp"]),
        ("rea-mcp", &["rea mcp", "rea-filter.mjs"]),
        ("node-proxies", &["fortytwo/proxy.js", "tokenrouter/proxy.js", "nat64proxy/proxy.js"]),
        ("hermes-bot-screen", &["Xvnc :20", "browser-cdp-profile"]),
        ("hermes-python", &["hermes-agent", "hermes-run.sh"]),
        ("opencode-serve", &["opencode serve", "opencode/bin/opencode"]),
    ];
    let mut groups: Vec<ProcGroup> = specs
        .iter()
        .map(|(name, _)| ProcGroup { group: (*name).into(), count: 0, rss_mb: 0, pids: Vec::new() })
        .collect();

    if let Ok(rd) = fs::read_dir("/proc") {
        for ent in rd.flatten() {
            let Ok(pid) = ent.file_name().to_string_lossy().parse::<u32>() else { continue };
            let Ok(cmd_b) = fs::read(format!("/proc/{}/cmdline", pid)) else { continue };
            let cmd = String::from_utf8_lossy(&cmd_b).replace('\0', " ");
            let mut rss_mb = 0u64;
            if let Ok(st) = fs::read_to_string(format!("/proc/{}/status", pid)) {
                for ln in st.lines() {
                    if ln.starts_with("VmRSS:") {
                        rss_mb = ln.split_whitespace().nth(1).and_then(|x| x.parse::<u64>().ok()).unwrap_or(0) / 1024;
                        break;
                    }
                }
            }
            for (idx, (_, pats)) in specs.iter().enumerate() {
                if pats.iter().any(|p| cmd.contains(p)) {
                    groups[idx].count += 1;
                    groups[idx].rss_mb += rss_mb;
                    groups[idx].pids.push(pid);
                    break;
                }
            }
        }
    }

    let mut total_procs = 0usize;
    let mut total_rss_mb = 0u64;
    let mut duplicate_rss_mb = 0u64;
    let mut recs = Vec::new();
    for g in &groups {
        total_procs += g.count;
        total_rss_mb += g.rss_mb;
        if g.group == "open-pencil-mcp" && g.count > 1 {
            let extra = g.rss_mb * (g.count as u64 - 1) / g.count as u64;
            duplicate_rss_mb += extra;
            recs.push(format!("{} duplicate @open-pencil/mcp instances (~{} MB extra; desktop app absent on Android)", g.count - 1, extra));
        } else if g.group == "rea-mcp" && g.count > 2 {
            let extra = g.rss_mb / 2;
            duplicate_rss_mb += extra;
            recs.push(format!("{} rea-mcp/filter procs (~{} MB reclaimable via single mux)", g.count, extra));
        } else if g.group == "hermes-bot-screen" && g.count > 0 {
            recs.push(format!("Hermes Bot Screen active ({} procs, {} MB) — use Sleep Bot Screen when idle", g.count, g.rss_mb));
        } else if g.group == "node-proxies" && g.count > 0 {
            recs.push(format!("{} separate Node proxy daemons ({} MB) — candidate for Rust proxy merge", g.count, g.rss_mb));
        }
    }
    McpAudit { total_procs, total_rss_mb, duplicate_rss_mb, groups, recommendations: recs }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReapReport {
    pub dry_run: bool,
    pub candidates: Vec<ReapCandidate>,
    pub killed_pids: Vec<u32>,
    pub est_freed_mb: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReapCandidate {
    pub group: String,
    pub pid: u32,
    pub rss_mb: u64,
    pub reason: String,
}

/// Reads Linux /proc/<pid>/stat start_time (field 22) to guard against PID wraparound.
fn proc_start_time(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{}/stat", pid)).ok()?;
    let after = stat.rsplit(')').next()?;
    after.split_whitespace().nth(19)?.parse::<u64>().ok()
}

fn proc_cmdline(pid: u32) -> Option<String> {
    fs::read(format!("/proc/{}/cmdline", pid))
        .ok()
        .map(|b| String::from_utf8_lossy(&b).replace('\0', " "))
}

/// Safely finds (and optionally reaps) excess duplicate `rea-mcp` / `@open-pencil/mcp` child workers.
/// Ranks age by `/proc/<pid>/stat` start time (immune to PID wraparound), re-verifies cmdline right
/// before `SIGTERM`, and keeps the newest 1 `open-pencil-mcp` & newest 2 `rea-mcp`.
pub fn reap_duplicates(dry_run: bool) -> ReapReport {
    let audit = audit_mcps();
    let self_pid = std::process::id();
    let mut candidates = Vec::new();
    let mut killed_pids = Vec::new();
    let mut est_freed_mb = 0u64;

    for g in &audit.groups {
        let (keep, pat): (usize, &[&str]) = match g.group.as_str() {
            "open-pencil-mcp" => (1usize, &["@open-pencil/mcp"]),
            "rea-mcp" => (2usize, &["rea mcp", "rea-filter.mjs"]),
            _ => continue,
        };
        if g.pids.len() <= keep {
            continue;
        }
        let mut by_age: Vec<(u64, u32)> = g.pids.iter()
            .filter(|&&p| p != self_pid)
            .map(|&p| (proc_start_time(p).unwrap_or(p as u64), p))
            .collect();
        by_age.sort(); // smaller start_time = genuinely older process
        if by_age.len() <= keep { continue; }
        let excess_count = by_age.len() - keep;
        let per_mb = if g.count > 0 { g.rss_mb / g.count as u64 } else { 0 };
        for (orig_st, pid) in by_age.into_iter().take(excess_count) {
            candidates.push(ReapCandidate {
                group: g.group.clone(),
                pid,
                rss_mb: per_mb,
                reason: format!("oldest excess {} duplicate (keeping newest {})", g.group, keep),
            });
            est_freed_mb += per_mb;
            if !dry_run {
                // Re-verify process identity & start time right before SIGTERM
                let still_same = proc_start_time(pid) == Some(orig_st)
                    && proc_cmdline(pid).map(|c| pat.iter().any(|p| c.contains(p))).unwrap_or(false);
                if still_same {
                    let rc = unsafe { libc::kill(pid as i32, libc::SIGTERM) };
                    if rc == 0 {
                        killed_pids.push(pid);
                    }
                }
            }
        }
    }
    ReapReport { dry_run, candidates, killed_pids, est_freed_mb }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reap_dry_run_is_safe() {
        let r = reap_duplicates(true);
        assert!(r.dry_run);
        assert!(r.killed_pids.is_empty());
    }
}
