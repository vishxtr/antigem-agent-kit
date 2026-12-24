use crate::handoff::{self, HandoffRequest};
use crate::redact::redact;
use crate::store::Store;
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

pub struct SessionStore {
    conn: Arc<Mutex<Connection>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CanonicalSession {
    pub id: String,
    pub goal: String,
    pub project_path: String,
    pub active_agent: String,
    pub created_at: String,
    pub updated_at: String,
    pub turn_count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CanonicalTurn {
    pub seq: i64,
    pub role: String,
    pub agent: String,
    pub content: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AgentBinding {
    pub agent: String,
    pub native_session_id: String,
    pub last_synced_turn: i64,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateSessionReq {
    #[serde(default)]
    pub id: String,
    pub goal: String,
    #[serde(default)]
    pub project_path: String,
    #[serde(default = "default_agent")]
    pub agent: String,
    #[serde(default)]
    pub native_session_id: String,
}

#[derive(Debug, Deserialize)]
pub struct AppendTurnReq {
    pub role: String,
    #[serde(default = "default_agent")]
    pub agent: String,
    pub content: String,
    #[serde(default)]
    pub native_session_id: String,
}

#[derive(Debug, Deserialize)]
pub struct SwitchAgentReq {
    pub target_agent: String,
    #[serde(default)]
    pub target_native_id: String,
    #[serde(default = "default_mode")]
    pub mode: String, // "compact" | "full" | "diff_only"
    #[serde(default)]
    pub note: String,
}

fn default_agent() -> String {
    "agy".into()
}

fn default_mode() -> String {
    "compact".into()
}

fn normalize_agent(a: &str) -> Result<String, String> {
    let s = a.trim().to_lowercase();
    match s.as_str() {
        "agy" | "antigravity" => Ok("agy".into()),
        "opencode" | "oc" => Ok("opencode".into()),
        "claude" => Ok("claude".into()),
        "codex" => Ok("codex".into()),
        "hermes" => Ok("hermes".into()),
        "jarvis" => Ok("jarvis".into()),
        other => Err(format!("unsupported agent '{}': expected agy|opencode|claude|codex|hermes|jarvis", other)),
    }
}

impl SessionStore {
    pub fn from_shared(shared: Arc<Mutex<Connection>>) -> Result<Self, String> {
        {
            let conn = shared.lock().map_err(|_| "sessions lock".to_string())?;
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS canonical_sessions (
                   id TEXT PRIMARY KEY,
                   goal TEXT NOT NULL,
                   project_path TEXT NOT NULL DEFAULT '',
                   active_agent TEXT NOT NULL,
                   created_at TEXT NOT NULL,
                   updated_at TEXT NOT NULL
                 );
                 CREATE TABLE IF NOT EXISTS canonical_turns (
                   session_id TEXT NOT NULL,
                   seq INTEGER NOT NULL,
                   role TEXT NOT NULL,
                   agent TEXT NOT NULL,
                   content TEXT NOT NULL,
                   created_at TEXT NOT NULL,
                   PRIMARY KEY (session_id, seq)
                 );
                 CREATE TABLE IF NOT EXISTS agent_bindings (
                   session_id TEXT NOT NULL,
                   agent TEXT NOT NULL,
                   native_session_id TEXT NOT NULL DEFAULT '',
                   last_synced_turn INTEGER NOT NULL DEFAULT 0,
                   updated_at TEXT NOT NULL,
                   PRIMARY KEY (session_id, agent)
                 );",
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(Self { conn: shared })
    }

    pub fn create(&self, req: &CreateSessionReq) -> Result<CanonicalSession, String> {
        let agent = normalize_agent(&req.agent)?;
        let goal = req.goal.trim();
        if goal.is_empty() {
            return Err("goal cannot be empty".into());
        }
        let id = if req.id.trim().is_empty() {
            format!("cs_{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
        } else {
            let clean = req.id.trim();
            if !clean.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                return Err("session id must be alphanumeric, '_' or '-'".into());
            }
            clean.to_string()
        };
        let (safe_goal, _) = redact(goal);
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().map_err(|_| "sessions lock".to_string())?;
        conn.execute(
            "INSERT INTO canonical_sessions (id, goal, project_path, active_agent, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT(id) DO UPDATE SET updated_at = ?5",
            params![id, safe_goal, req.project_path.trim(), agent, now],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO agent_bindings (session_id, agent, native_session_id, last_synced_turn, updated_at)
             VALUES (?1, ?2, ?3, 0, ?4)
             ON CONFLICT(session_id, agent) DO UPDATE SET
               native_session_id = CASE WHEN ?3 != '' THEN ?3 ELSE native_session_id END,
               updated_at = ?4",
            params![id, agent, req.native_session_id.trim(), now],
        )
        .map_err(|e| e.to_string())?;
        let turn_count: i64 = conn
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM canonical_turns WHERE session_id=?1", params![id], |r| r.get(0))
            .unwrap_or(0);
        Ok(CanonicalSession {
            id,
            goal: safe_goal,
            project_path: req.project_path.trim().to_string(),
            active_agent: agent,
            created_at: now.clone(),
            updated_at: now,
            turn_count,
        })
    }

    pub fn list(&self, limit: i64) -> Result<Vec<CanonicalSession>, String> {
        let conn = self.conn.lock().map_err(|_| "sessions lock".to_string())?;
        let lim = limit.clamp(1, 200);
        let mut stmt = conn
            .prepare(
                "SELECT s.id, s.goal, s.project_path, s.active_agent, s.created_at, s.updated_at,
                        COALESCE((SELECT MAX(seq) FROM canonical_turns t WHERE t.session_id = s.id), 0)
                 FROM canonical_sessions s
                 ORDER BY s.updated_at DESC
                 LIMIT ?1",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![lim], |r| {
                Ok(CanonicalSession {
                    id: r.get(0)?,
                    goal: r.get(1)?,
                    project_path: r.get(2)?,
                    active_agent: r.get(3)?,
                    created_at: r.get(4)?,
                    updated_at: r.get(5)?,
                    turn_count: r.get(6)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn get(&self, id: &str) -> Result<Value, String> {
        let conn = self.conn.lock().map_err(|_| "sessions lock".to_string())?;
        let sess: CanonicalSession = conn
            .query_row(
                "SELECT s.id, s.goal, s.project_path, s.active_agent, s.created_at, s.updated_at,
                        COALESCE((SELECT MAX(seq) FROM canonical_turns t WHERE t.session_id = s.id), 0)
                 FROM canonical_sessions s WHERE s.id = ?1",
                params![id],
                |r| {
                    Ok(CanonicalSession {
                        id: r.get(0)?,
                        goal: r.get(1)?,
                        project_path: r.get(2)?,
                        active_agent: r.get(3)?,
                        created_at: r.get(4)?,
                        updated_at: r.get(5)?,
                        turn_count: r.get(6)?,
                    })
                },
            )
            .map_err(|_| format!("session not found: {}", id))?;

        let mut tstmt = conn
            .prepare("SELECT seq, role, agent, content, created_at FROM canonical_turns WHERE session_id=?1 ORDER BY seq ASC")
            .map_err(|e| e.to_string())?;
        let trows = tstmt
            .query_map(params![id], |r| {
                Ok(CanonicalTurn {
                    seq: r.get(0)?,
                    role: r.get(1)?,
                    agent: r.get(2)?,
                    content: r.get(3)?,
                    created_at: r.get(4)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut turns = Vec::new();
        for row in trows {
            turns.push(row.map_err(|e| e.to_string())?);
        }

        let mut bstmt = conn
            .prepare("SELECT agent, native_session_id, last_synced_turn, updated_at FROM agent_bindings WHERE session_id=?1 ORDER BY updated_at DESC")
            .map_err(|e| e.to_string())?;
        let brows = bstmt
            .query_map(params![id], |r| {
                Ok(AgentBinding {
                    agent: r.get(0)?,
                    native_session_id: r.get(1)?,
                    last_synced_turn: r.get(2)?,
                    updated_at: r.get(3)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut bindings = Vec::new();
        for row in brows {
            bindings.push(row.map_err(|e| e.to_string())?);
        }

        Ok(json!({ "session": sess, "turns": turns, "bindings": bindings }))
    }

    pub fn append_turn(&self, id: &str, req: &AppendTurnReq) -> Result<CanonicalTurn, String> {
        let agent = normalize_agent(&req.agent)?;
        let role = req.role.trim().to_lowercase();
        if !matches!(role.as_str(), "user" | "assistant" | "system" | "tool") {
            return Err("role must be user|assistant|system|tool".into());
        }
        let (safe_content, _) = redact(&req.content);
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().map_err(|_| "sessions lock".to_string())?;
        let exists: i64 = conn
            .query_row("SELECT COUNT(1) FROM canonical_sessions WHERE id=?1", params![id], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if exists == 0 {
            return Err(format!("session not found: {}", id));
        }
        let next_seq: i64 = conn
            .query_row("SELECT COALESCE(MAX(seq), 0) + 1 FROM canonical_turns WHERE session_id=?1", params![id], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO canonical_turns (session_id, seq, role, agent, content, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, next_seq, role, agent, safe_content, now],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE canonical_sessions SET active_agent=?1, updated_at=?2 WHERE id=?3",
            params![agent, now, id],
        )
        .map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO agent_bindings (session_id, agent, native_session_id, last_synced_turn, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(session_id, agent) DO UPDATE SET
               native_session_id = CASE WHEN ?3 != '' THEN ?3 ELSE native_session_id END,
               last_synced_turn = ?4,
               updated_at = ?5",
            params![id, agent, req.native_session_id.trim(), next_seq, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(CanonicalTurn {
            seq: next_seq,
            role,
            agent,
            content: safe_content,
            created_at: now,
        })
    }

    /// Switches a canonical session to ANY target agent, returning ONLY delta turns
    /// since that target agent's last_synced_turn watermark + a redacted Context Capsule.
    pub fn switch_agent(&self, id: &str, store: &Store, req: &SwitchAgentReq) -> Result<Value, String> {
        let target = normalize_agent(&req.target_agent)?;
        let now = Utc::now().to_rfc3339();
        let (goal, project_path, prev_agent, watermark, delta_turns, max_seq, existing_native) = {
            let conn = self.conn.lock().map_err(|_| "sessions lock".to_string())?;
            let (goal, project_path, prev_agent): (String, String, String) = conn
                .query_row(
                    "SELECT goal, project_path, active_agent FROM canonical_sessions WHERE id=?1",
                    params![id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .map_err(|_| format!("session not found: {}", id))?;
            let (watermark, existing_native): (i64, String) = conn
                .query_row(
                    "SELECT last_synced_turn, native_session_id FROM agent_bindings WHERE session_id=?1 AND agent=?2",
                    params![id, target],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .unwrap_or((0, String::new()));
            let max_seq: i64 = conn
                .query_row("SELECT COALESCE(MAX(seq), 0) FROM canonical_turns WHERE session_id=?1", params![id], |r| r.get(0))
                .unwrap_or(0);
            let mut stmt = conn
                .prepare(
                    "SELECT seq, role, agent, content, created_at FROM canonical_turns
                     WHERE session_id=?1 AND seq > ?2 ORDER BY seq ASC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![id, watermark], |r| {
                    Ok(CanonicalTurn {
                        seq: r.get(0)?,
                        role: r.get(1)?,
                        agent: r.get(2)?,
                        content: r.get(3)?,
                        created_at: r.get(4)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            let mut delta = Vec::new();
            for row in rows {
                delta.push(row.map_err(|e| e.to_string())?);
            }
            (goal, project_path, prev_agent, watermark, delta, max_seq, existing_native)
        };

        let delta_summary: Vec<String> = delta_turns
            .iter()
            .map(|t| format!("[#{} {} @{}] {}", t.seq, t.role, t.agent, t.content))
            .collect();

        let cap = handoff::build_capsule(
            store,
            &HandoffRequest {
                parent_session: id.to_string(),
                parent_backend: prev_agent.clone(),
                target_backend: target.clone(),
                mode: req.mode.clone(),
                goal: goal.clone(),
                project_path: if project_path.is_empty() { None } else { Some(project_path) },
                verified_facts: delta_summary,
                failed_attempts: vec![],
                open_blockers: vec![],
                note: if req.note.is_empty() { None } else { Some(req.note.clone()) },
            },
        )?;

        let final_native = if !req.target_native_id.trim().is_empty() {
            req.target_native_id.trim().to_string()
        } else {
            existing_native
        };

        {
            let conn = self.conn.lock().map_err(|_| "sessions lock".to_string())?;
            conn.execute(
                "UPDATE canonical_sessions SET active_agent=?1, updated_at=?2 WHERE id=?3",
                params![target, now, id],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "INSERT INTO agent_bindings (session_id, agent, native_session_id, last_synced_turn, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(session_id, agent) DO UPDATE SET
                   native_session_id = CASE WHEN ?3 != '' THEN ?3 ELSE native_session_id END,
                   last_synced_turn = ?4,
                   updated_at = ?5",
                params![id, target, final_native, max_seq, now],
            )
            .map_err(|e| e.to_string())?;
        }

        let _ = store.audit("sessions", "switch_agent", &target, &format!("{} {}->{} delta={}", id, prev_agent, target, delta_turns.len()), "ok", true);

        Ok(json!({
            "session_id": id,
            "from_agent": prev_agent,
            "to_agent": target,
            "target_native_id": final_native,
            "watermark_before": watermark,
            "watermark_after": max_seq,
            "delta_count": delta_turns.len(),
            "delta_turns": delta_turns,
            "handoff": cap,
        }))
    }
}
