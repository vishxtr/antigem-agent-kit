use crate::proto::home_dir;
use crate::redact::redact;
use crate::store::{HandoffRecord, Store};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffRequest {
    pub parent_session: String,
    pub parent_backend: String,
    pub target_backend: String,
    pub mode: String, // "compact" | "full" | "diff_only"
    pub goal: String,
    pub project_path: Option<String>,
    #[serde(default)]
    pub verified_facts: Vec<String>,
    #[serde(default)]
    pub failed_attempts: Vec<String>,
    #[serde(default)]
    pub open_blockers: Vec<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffOutput {
    pub handoff_id: String,
    pub capsule_hash: String,
    pub secrets_masked: usize,
    pub capsule: String,
}

fn git_summary(dir: &str) -> String {
    if !std::path::Path::new(dir).is_dir() {
        return "(directory not found)".into();
    }
    let status = Command::new("timeout").args(["5", "git", "-C", dir, "status", "-s"]).output();
    let branch = Command::new("timeout").args(["5", "git", "-C", dir, "branch", "--show-current"]).output();
    let diff = Command::new("timeout").args(["5", "git", "-C", dir, "diff", "--stat"]).output();
    let br = branch.ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string()).unwrap_or_default();
    let st = status.ok().map(|o| String::from_utf8_lossy(&o.stdout).lines().take(20).collect::<Vec<_>>().join("\n")).unwrap_or_default();
    let df = diff.ok().map(|o| String::from_utf8_lossy(&o.stdout).lines().take(12).collect::<Vec<_>>().join("\n")).unwrap_or_default();
    format!("branch: {}\nstatus:\n{}\ndiffstat:\n{}", if br.is_empty() { "(detached)" } else { &br }, st, df)
}

/// Builds a deterministic, secret-redacted Context Capsule for AGY ↔ OpenCode ↔ Claude ↔ Codex ↔ Hermes.
pub fn build_capsule(store: &Store, req: &HandoffRequest) -> Result<HandoffOutput, String> {
    let dir = req.project_path.clone().unwrap_or_else(|| format!("{}/projects/antigem-v209", home_dir()));
    let mode = req.mode.trim().to_lowercase();
    let mut parts = vec![
        format!("# Context Capsule ({} → {}, mode={})", req.parent_backend, req.target_backend, mode),
        format!("parent_session: {}", req.parent_session),
        format!("generated_at: {}", Utc::now().to_rfc3339()),
        format!("goal: {}", req.goal.trim()),
    ];
    if mode != "compact" {
        parts.push(format!("## Git State ({})\n{}", dir, git_summary(&dir)));
    } else {
        let g = git_summary(&dir);
        let short: Vec<&str> = g.lines().take(8).collect();
        parts.push(format!("## Git (short)\n{}", short.join("\n")));
    }
    if !req.verified_facts.is_empty() {
        parts.push(format!("## Verified Facts\n- {}", req.verified_facts.join("\n- ")));
    }
    if !req.failed_attempts.is_empty() {
        parts.push(format!("## Failed Attempts (do not repeat)\n- {}", req.failed_attempts.join("\n- ")));
    }
    if !req.open_blockers.is_empty() {
        parts.push(format!("## Open Blockers\n- {}", req.open_blockers.join("\n- ")));
    }
    // Pull top-3 matching lessons from FTS5 automatically
    if let Ok(lessons) = store.search_lessons(&req.goal, 3) {
        if !lessons.is_empty() {
            let ls: Vec<String> = lessons.iter().map(|l| format!("[{}] {}: {}", l.scope, l.trigger_pattern, l.verified_fix)).collect();
            parts.push(format!("## Relevant Learned Lessons\n- {}", ls.join("\n- ")));
        }
    }
    if let Some(ref n) = req.note.as_deref().filter(|s| !s.trim().is_empty()) {
        parts.push(format!("## Handoff Note\n{}", n.trim()));
    }

    let raw = parts.join("\n\n");
    let (capsule, secrets_masked) = redact(&raw);
    let mut hasher = Sha256::new();
    hasher.update(capsule.as_bytes());
    let capsule_hash = hex::encode(hasher.finalize());
    let handoff_id = format!("ho_{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);

    store.record_handoff(&HandoffRecord {
        id: handoff_id.clone(),
        parent_session: req.parent_session.clone(),
        parent_backend: req.parent_backend.clone(),
        target_backend: req.target_backend.clone(),
        mode,
        capsule_hash: capsule_hash.clone(),
        capsule_redacted: capsule.clone(),
        created_at: Utc::now().to_rfc3339(),
    })?;

    Ok(HandoffOutput { handoff_id, capsule_hash, secrets_masked, capsule })
}
