use crate::proto::data_dir;
use crate::redact::redact_str;
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lesson {
    pub id: String,
    pub scope: String,
    pub trigger_pattern: String,
    pub mistake: String,
    pub verified_fix: String,
    pub evidence: String,
    pub confidence: f64,
    pub hits: i64,
    pub pinned: bool,
    pub last_used: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffRecord {
    pub id: String,
    pub parent_session: String,
    pub parent_backend: String,
    pub target_backend: String,
    pub mode: String,
    pub capsule_hash: String,
    pub capsule_redacted: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cooldown {
    pub provider: String,
    pub model: String,
    pub until_epoch_ms: i64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: i64,
    pub ts: String,
    pub caller: String,
    pub action: String,
    pub target: String,
    pub detail: String,
    pub backup_id: String,
    pub ok: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelStat {
    pub backend: String,
    pub model: String,
    pub task_type: String,
    pub successes: i64,
    pub failures: i64,
    pub interrupts: i64,
    pub limit_429s: i64,
    pub avg_latency_ms: f64,
}

pub struct Store {
    conn: Arc<Mutex<Connection>>,
}

pub fn open_shared_db(path: &str) -> Result<Arc<Mutex<Connection>>, String> {
    let conn = Connection::open(path).map_err(|e| e.to_string())?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(5000));
    conn.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA synchronous=NORMAL;
         PRAGMA cache_size=-4000;
         PRAGMA temp_store=MEMORY;",
    )
    .map_err(|e| e.to_string())?;
    Ok(Arc::new(Mutex::new(conn)))
}

pub fn open_default_shared_db() -> Result<Arc<Mutex<Connection>>, String> {
    let dir = data_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    open_shared_db(&format!("{}/jarvis-core.db", dir))
}

impl Store {
    #[allow(dead_code)]
    pub fn open_default() -> Result<Self, String> {
        Self::from_shared(open_default_shared_db()?)
    }

    pub fn open(path: &str) -> Result<Self, String> {
        Self::from_shared(open_shared_db(path)?)
    }

    pub fn from_shared(shared: Arc<Mutex<Connection>>) -> Result<Self, String> {
        {
            let conn = shared.lock().map_err(|_| "store lock poisoned")?;
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS lessons (
               id TEXT PRIMARY KEY,
               scope TEXT NOT NULL,
               trigger_pattern TEXT NOT NULL,
               mistake TEXT NOT NULL,
               verified_fix TEXT NOT NULL,
               evidence TEXT NOT NULL DEFAULT '',
               confidence REAL NOT NULL DEFAULT 0.5,
               hits INTEGER NOT NULL DEFAULT 0,
               pinned INTEGER NOT NULL DEFAULT 0,
               last_used TEXT NOT NULL
             );
             CREATE VIRTUAL TABLE IF NOT EXISTS lessons_fts USING fts5(
               id UNINDEXED, scope, trigger_pattern, mistake, verified_fix
             );
             CREATE TABLE IF NOT EXISTS handoffs (
               id TEXT PRIMARY KEY,
               parent_session TEXT NOT NULL,
               parent_backend TEXT NOT NULL,
               target_backend TEXT NOT NULL,
               mode TEXT NOT NULL,
               capsule_hash TEXT NOT NULL,
               capsule_redacted TEXT NOT NULL,
               created_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS cooldowns (
               provider TEXT NOT NULL,
               model TEXT NOT NULL,
               until_epoch_ms INTEGER NOT NULL,
               reason TEXT NOT NULL DEFAULT '',
               PRIMARY KEY (provider, model)
             );
             CREATE TABLE IF NOT EXISTS audit_log (
               id INTEGER PRIMARY KEY AUTOINCREMENT,
               ts TEXT NOT NULL,
               caller TEXT NOT NULL,
               action TEXT NOT NULL,
               target TEXT NOT NULL,
               detail TEXT NOT NULL,
               backup_id TEXT NOT NULL DEFAULT '',
               ok INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS model_telemetry (
               backend TEXT NOT NULL,
               model TEXT NOT NULL,
               task_type TEXT NOT NULL,
               successes INTEGER NOT NULL DEFAULT 0,
               failures INTEGER NOT NULL DEFAULT 0,
               interrupts INTEGER NOT NULL DEFAULT 0,
               limit_429s INTEGER NOT NULL DEFAULT 0,
               total_latency_ms INTEGER NOT NULL DEFAULT 0,
               samples INTEGER NOT NULL DEFAULT 0,
               PRIMARY KEY (backend, model, task_type)
             );
             CREATE TABLE IF NOT EXISTS colab_jobs (
               job_id TEXT PRIMARY KEY,
               session_id TEXT NOT NULL DEFAULT '',
               script_path TEXT NOT NULL,
               checkpoint_path TEXT NOT NULL DEFAULT '',
               state TEXT NOT NULL,
               started_at INTEGER NOT NULL,
               updated_at INTEGER NOT NULL,
               idle_stop_mins INTEGER NOT NULL DEFAULT 10
             );",
            ).map_err(|e| e.to_string())?;
        }
        Ok(Self { conn: shared })
    }

    pub fn upsert_lesson(&self, l: &Lesson) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned")?;
        let trig = redact_str(&l.trigger_pattern);
        let mist = redact_str(&l.mistake);
        let fix = redact_str(&l.verified_fix);
        let evid = redact_str(&l.evidence);
        conn.execute(
            "INSERT INTO lessons(id,scope,trigger_pattern,mistake,verified_fix,evidence,confidence,hits,pinned,last_used)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(id) DO UPDATE SET
               scope=excluded.scope, trigger_pattern=excluded.trigger_pattern,
               mistake=excluded.mistake, verified_fix=excluded.verified_fix,
               evidence=excluded.evidence, confidence=excluded.confidence,
               hits=excluded.hits, pinned=excluded.pinned, last_used=excluded.last_used",
            params![l.id, l.scope, trig, mist, fix, evid, l.confidence, l.hits, l.pinned as i64, l.last_used],
        ).map_err(|e| e.to_string())?;
        let _ = conn.execute("DELETE FROM lessons_fts WHERE id=?1", params![l.id]);
        conn.execute(
            "INSERT INTO lessons_fts(id,scope,trigger_pattern,mistake,verified_fix) VALUES(?1,?2,?3,?4,?5)",
            params![l.id, l.scope, trig, mist, fix],
        ).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn search_lessons(&self, query: &str, limit: usize) -> Result<Vec<Lesson>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned")?;
        let q = query.trim();
        let mut out = Vec::new();
        if q.is_empty() {
            let mut stmt = conn.prepare(
                "SELECT id,scope,trigger_pattern,mistake,verified_fix,evidence,confidence,hits,pinned,last_used
                 FROM lessons ORDER BY pinned DESC, confidence DESC, hits DESC LIMIT ?1",
            ).map_err(|e| e.to_string())?;
            let rows = stmt.query_map(params![limit as i64], row_to_lesson).map_err(|e| e.to_string())?;
            for r in rows { out.push(r.map_err(|e| e.to_string())?); }
            return Ok(out);
        }
        // Safe FTS query: strip punctuation into OR tokens
        let tokens: Vec<String> = q
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|t| t.len() >= 2)
            .map(|t| format!("\"{}\"", t))
            .collect();
        let fts_q = if tokens.is_empty() { return Ok(out); } else { tokens.join(" OR ") };
        let mut stmt = conn.prepare(
            "SELECT l.id,l.scope,l.trigger_pattern,l.mistake,l.verified_fix,l.evidence,l.confidence,l.hits,l.pinned,l.last_used
             FROM lessons_fts f JOIN lessons l ON l.id = f.id
             WHERE lessons_fts MATCH ?1
             ORDER BY l.pinned DESC, l.confidence DESC LIMIT ?2",
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map(params![fts_q, limit as i64], row_to_lesson).map_err(|e| e.to_string())?;
        for r in rows { out.push(r.map_err(|e| e.to_string())?); }
        Ok(out)
    }

    pub fn delete_lesson(&self, id: &str) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned")?;
        let n = conn.execute("DELETE FROM lessons WHERE id=?1", params![id]).map_err(|e| e.to_string())?;
        let _ = conn.execute("DELETE FROM lessons_fts WHERE id=?1", params![id]);
        Ok(n > 0)
    }

    pub fn record_handoff(&self, h: &HandoffRecord) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned")?;
        conn.execute(
            "INSERT INTO handoffs(id,parent_session,parent_backend,target_backend,mode,capsule_hash,capsule_redacted,created_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            params![h.id, h.parent_session, h.parent_backend, h.target_backend, h.mode, h.capsule_hash, redact_str(&h.capsule_redacted), h.created_at],
        ).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn recent_handoffs(&self, limit: usize) -> Result<Vec<HandoffRecord>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned")?;
        let mut stmt = conn.prepare(
            "SELECT id,parent_session,parent_backend,target_backend,mode,capsule_hash,capsule_redacted,created_at
             FROM handoffs ORDER BY created_at DESC LIMIT ?1",
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(HandoffRecord {
                id: r.get(0)?, parent_session: r.get(1)?, parent_backend: r.get(2)?,
                target_backend: r.get(3)?, mode: r.get(4)?, capsule_hash: r.get(5)?,
                capsule_redacted: r.get(6)?, created_at: r.get(7)?,
            })
        }).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn set_cooldown(&self, provider: &str, model: &str, until_ms: i64, reason: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned")?;
        conn.execute(
            "INSERT INTO cooldowns(provider,model,until_epoch_ms,reason) VALUES(?1,?2,?3,?4)
             ON CONFLICT(provider,model) DO UPDATE SET until_epoch_ms=excluded.until_epoch_ms, reason=excluded.reason",
            params![provider, model, until_ms, redact_str(reason)],
        ).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn clear_cooldown(&self, provider: &str, model: &str) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned")?;
        conn.execute("DELETE FROM cooldowns WHERE provider=?1 AND model=?2", params![provider, model])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn prune_old(&self, max_audit: i64, max_handoffs: i64) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned")?;
        let _ = conn.execute(
            "DELETE FROM audit_log WHERE id NOT IN (SELECT id FROM audit_log ORDER BY id DESC LIMIT ?1)",
            params![max_audit.max(50)],
        );
        let _ = conn.execute(
            "DELETE FROM handoffs WHERE id NOT IN (SELECT id FROM handoffs ORDER BY created_at DESC LIMIT ?1)",
            params![max_handoffs.max(20)],
        );
        Ok(())
    }

    pub fn active_cooldowns(&self, now_ms: i64) -> Result<Vec<Cooldown>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned")?;
        let _ = conn.execute("DELETE FROM cooldowns WHERE until_epoch_ms <= ?1", params![now_ms]);
        let mut stmt = conn.prepare(
            "SELECT provider,model,until_epoch_ms,reason FROM cooldowns WHERE until_epoch_ms > ?1 ORDER BY until_epoch_ms ASC",
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map(params![now_ms], |r| {
            Ok(Cooldown { provider: r.get(0)?, model: r.get(1)?, until_epoch_ms: r.get(2)?, reason: r.get(3)? })
        }).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn audit(&self, caller: &str, action: &str, target: &str, detail: &str, backup_id: &str, ok: bool) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned")?;
        conn.execute(
            "INSERT INTO audit_log(ts,caller,action,target,detail,backup_id,ok) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![Utc::now().to_rfc3339(), caller, action, target, redact_str(detail), backup_id, ok as i64],
        ).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn recent_audit(&self, limit: usize) -> Result<Vec<AuditEntry>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned")?;
        let mut stmt = conn.prepare(
            "SELECT id,ts,caller,action,target,detail,backup_id,ok FROM audit_log ORDER BY id DESC LIMIT ?1",
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(AuditEntry {
                id: r.get(0)?, ts: r.get(1)?, caller: r.get(2)?, action: r.get(3)?,
                target: r.get(4)?, detail: r.get(5)?, backup_id: r.get(6)?, ok: r.get::<_, i64>(7)? != 0,
            })
        }).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn model_429_count(&self, backend: &str, model: &str) -> Result<i64, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned")?;
        let n: i64 = conn
            .query_row(
                "SELECT COALESCE(SUM(limit_429s), 0) FROM model_telemetry WHERE backend=?1 AND model=?2",
                params![backend, model],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        Ok(n)
    }

    pub fn record_telemetry(&self, backend: &str, model: &str, task_type: &str, ok: bool, interrupt: bool, is_429: bool, latency_ms: i64) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned")?;
        conn.execute(
            "INSERT INTO model_telemetry(backend,model,task_type,successes,failures,interrupts,limit_429s,total_latency_ms,samples)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,1)
             ON CONFLICT(backend,model,task_type) DO UPDATE SET
               successes=successes+?4, failures=failures+?5, interrupts=interrupts+?6,
               limit_429s=limit_429s+?7, total_latency_ms=total_latency_ms+?8, samples=samples+1",
            params![backend, model, task_type, ok as i64, (!ok) as i64, interrupt as i64, is_429 as i64, latency_ms.max(0)],
        ).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn telemetry_summary(&self) -> Result<Vec<ModelStat>, String> {
        let conn = self.conn.lock().map_err(|_| "store lock poisoned")?;
        let mut stmt = conn.prepare(
            "SELECT backend,model,task_type,successes,failures,interrupts,limit_429s,total_latency_ms,samples
             FROM model_telemetry ORDER BY successes DESC",
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| {
            let tot: i64 = r.get(7)?;
            let samp: i64 = r.get(8)?;
            Ok(ModelStat {
                backend: r.get(0)?, model: r.get(1)?, task_type: r.get(2)?,
                successes: r.get(3)?, failures: r.get(4)?, interrupts: r.get(5)?, limit_429s: r.get(6)?,
                avg_latency_ms: if samp > 0 { tot as f64 / samp as f64 } else { 0.0 },
            })
        }).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }
}

fn row_to_lesson(r: &rusqlite::Row<'_>) -> rusqlite::Result<Lesson> {
    Ok(Lesson {
        id: r.get(0)?, scope: r.get(1)?, trigger_pattern: r.get(2)?, mistake: r.get(3)?,
        verified_fix: r.get(4)?, evidence: r.get(5)?, confidence: r.get(6)?,
        hits: r.get(7)?, pinned: r.get::<_, i64>(8)? != 0, last_used: r.get(9)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lessons_fts_and_cooldowns() {
        let s = Store::open(":memory:").unwrap();
        s.upsert_lesson(&Lesson {
            id: "l1".into(), scope: "global".into(), trigger_pattern: "colab.log token leak".into(),
            mistake: "urllib3 DEBUG dumped Bearer ya29.secret".into(),
            verified_fix: "Set logger level to WARNING and chmod 600".into(),
            evidence: "colab_cli/common.py".into(), confidence: 0.95, hits: 1, pinned: true,
            last_used: Utc::now().to_rfc3339(),
        }).unwrap();
        let hits = s.search_lessons("colab warning", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(!hits[0].mistake.contains("ya29.secret"));
        s.set_cooldown("opencode", "muse-ember-1.1-free", 999_999_999_999, "429").unwrap();
        assert_eq!(s.active_cooldowns(1000).unwrap().len(), 1);
    }
}
