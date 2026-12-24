use crate::proto::data_dir;
use crate::redact::redact_str;
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Playbook {
    pub id: String,
    pub name: String,
    pub steps: Vec<String>,
    pub dry_run: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaybookRun {
    pub run_id: String,
    pub playbook_id: String,
    pub current_step: i64,
    pub total_steps: i64,
    pub state: String, // "running" | "paused" | "done" | "failed"
    pub last_note: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DagNode {
    pub mission_id: String,
    pub step_id: String,
    pub title: String,
    pub depends_on: Vec<String>,
    pub status: String, // "todo" | "running" | "done" | "failed" | "blocked"
    pub note: String,
}

pub struct AutoStore {
    conn: Arc<Mutex<Connection>>,
}

impl AutoStore {
    #[allow(dead_code)]
    pub fn open_default() -> Result<Self, String> {
        Self::from_shared(crate::store::open_default_shared_db()?)
    }

    #[allow(dead_code)]
    pub fn open(path: &str) -> Result<Self, String> {
        Self::from_shared(crate::store::open_shared_db(path)?)
    }

    pub fn from_shared(shared: Arc<Mutex<Connection>>) -> Result<Self, String> {
        {
            let conn = shared.lock().map_err(|_| "autostore lock")?;
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS playbooks (
               id TEXT PRIMARY KEY,
               name TEXT NOT NULL,
               steps_json TEXT NOT NULL,
               dry_run INTEGER NOT NULL DEFAULT 1,
               updated_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS playbook_runs (
               run_id TEXT PRIMARY KEY,
               playbook_id TEXT NOT NULL,
               current_step INTEGER NOT NULL DEFAULT 0,
               total_steps INTEGER NOT NULL DEFAULT 0,
               state TEXT NOT NULL,
               last_note TEXT NOT NULL DEFAULT '',
               updated_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS dag_nodes (
               mission_id TEXT NOT NULL,
               step_id TEXT NOT NULL,
               title TEXT NOT NULL,
               depends_json TEXT NOT NULL,
               status TEXT NOT NULL DEFAULT 'todo',
               note TEXT NOT NULL DEFAULT '',
               PRIMARY KEY (mission_id, step_id)
             );",
            ).map_err(|e| e.to_string())?;
        }
        Ok(Self { conn: shared })
    }

    pub fn save_playbook(&self, pb: &Playbook) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "autostore lock")?;
        let steps_json = serde_json::to_string(&pb.steps).map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO playbooks(id,name,steps_json,dry_run,updated_at) VALUES(?1,?2,?3,?4,?5)
             ON CONFLICT(id) DO UPDATE SET name=excluded.name, steps_json=excluded.steps_json, dry_run=excluded.dry_run, updated_at=excluded.updated_at",
            params![pb.id, redact_str(&pb.name), redact_str(&steps_json), pb.dry_run as i64, pb.updated_at],
        ).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_playbooks(&self) -> Result<Vec<Playbook>, String> {
        let conn = self.conn.lock().map_err(|_| "autostore lock")?;
        let mut stmt = conn.prepare("SELECT id,name,steps_json,dry_run,updated_at FROM playbooks ORDER BY updated_at DESC")
            .map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| {
            let sj: String = r.get(2)?;
            let steps: Vec<String> = serde_json::from_str(&sj).unwrap_or_default();
            Ok(Playbook { id: r.get(0)?, name: r.get(1)?, steps, dry_run: r.get::<_, i64>(3)? != 0, updated_at: r.get(4)? })
        }).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn checkpoint_run(&self, run: &PlaybookRun) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "autostore lock")?;
        conn.execute(
            "INSERT INTO playbook_runs(run_id,playbook_id,current_step,total_steps,state,last_note,updated_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(run_id) DO UPDATE SET current_step=excluded.current_step, total_steps=excluded.total_steps,
               state=excluded.state, last_note=excluded.last_note, updated_at=excluded.updated_at",
            params![run.run_id, run.playbook_id, run.current_step, run.total_steps, run.state, redact_str(&run.last_note), run.updated_at],
        ).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_runs(&self, limit: usize) -> Result<Vec<PlaybookRun>, String> {
        let conn = self.conn.lock().map_err(|_| "autostore lock")?;
        let mut stmt = conn.prepare(
            "SELECT run_id,playbook_id,current_step,total_steps,state,last_note,updated_at
             FROM playbook_runs ORDER BY updated_at DESC LIMIT ?1",
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(PlaybookRun {
                run_id: r.get(0)?, playbook_id: r.get(1)?, current_step: r.get(2)?,
                total_steps: r.get(3)?, state: r.get(4)?, last_note: r.get(5)?, updated_at: r.get(6)?,
            })
        }).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    /// Creates/replaces a mission DAG with explicit `depends_on` edges.
    pub fn set_dag(&self, mission_id: &str, nodes: &[DagNode]) -> Result<(), String> {
        let conn = self.conn.lock().map_err(|_| "autostore lock")?;
        conn.execute("DELETE FROM dag_nodes WHERE mission_id=?1", params![mission_id]).map_err(|e| e.to_string())?;
        for n in nodes {
            let dj = serde_json::to_string(&n.depends_on).map_err(|e| e.to_string())?;
            conn.execute(
                "INSERT INTO dag_nodes(mission_id,step_id,title,depends_json,status,note) VALUES(?1,?2,?3,?4,?5,?6)",
                params![mission_id, n.step_id, redact_str(&n.title), dj, n.status, redact_str(&n.note)],
            ).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn get_dag(&self, mission_id: &str) -> Result<Vec<DagNode>, String> {
        let conn = self.conn.lock().map_err(|_| "autostore lock")?;
        let mut stmt = conn.prepare(
            "SELECT mission_id,step_id,title,depends_json,status,note FROM dag_nodes WHERE mission_id=?1 ORDER BY rowid ASC",
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map(params![mission_id], |r| {
            let dj: String = r.get(3)?;
            Ok(DagNode {
                mission_id: r.get(0)?, step_id: r.get(1)?, title: r.get(2)?,
                depends_on: serde_json::from_str(&dj).unwrap_or_default(), status: r.get(4)?, note: r.get(5)?,
            })
        }).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn list_dags(&self) -> Result<Vec<serde_json::Value>, String> {
        let conn = self.conn.lock().map_err(|_| "autostore lock")?;
        let mut stmt = conn.prepare(
            "SELECT mission_id, COUNT(*), SUM(CASE WHEN status='done' THEN 1 ELSE 0 END), \
             SUM(CASE WHEN status IN ('failed','blocked') THEN 1 ELSE 0 END) \
             FROM dag_nodes GROUP BY mission_id ORDER BY MAX(rowid) DESC LIMIT 20",
        ).map_err(|e| e.to_string())?;
        let rows = stmt.query_map([], |r| {
            Ok(serde_json::json!({
                "mission_id": r.get::<_, String>(0)?,
                "total": r.get::<_, i64>(1)?,
                "done": r.get::<_, i64>(2)?,
                "failed_or_blocked": r.get::<_, i64>(3)?,
            }))
        }).map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn backup_db(&self) -> Result<String, String> {
        let dir = format!("{}/backups", data_dir());
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let ts = Utc::now().format("%Y%m%d-%H%M%S-%3f");
        let dst = format!("{}/jarvis-core-{}.db", dir, ts);
        let conn = self.conn.lock().map_err(|_| "autostore lock")?;
        let esc = dst.replace('\'', "''");
        conn.execute(&format!("VACUUM INTO '{}'", esc), []).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o600));
        }
        // Keep only the 10 newest backups
        if let Ok(rd) = std::fs::read_dir(&dir) {
            let mut files: Vec<String> = rd.flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.starts_with("jarvis-core-") && n.ends_with(".db"))
                .collect();
            files.sort();
            while files.len() > 10 {
                let old = files.remove(0);
                let _ = std::fs::remove_file(format!("{}/{}", dir, old));
            }
        }
        Ok(dst)
    }

    pub fn delete_dag(&self, mission_id: &str) -> Result<usize, String> {
        let conn = self.conn.lock().map_err(|_| "autostore lock")?;
        conn.execute("DELETE FROM dag_nodes WHERE mission_id=?1", params![mission_id])
            .map_err(|e| e.to_string())
    }

    /// Runs atomic backup_db() only if no backup file is newer than `max_age_secs` (e.g. 86400 for daily).
    pub fn backup_if_stale(&self, max_age_secs: u64) -> Result<Option<String>, String> {
        let dir = format!("{}/backups", data_dir());
        let newest_age = std::fs::read_dir(&dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().to_string();
                if n.starts_with("jarvis-core-") && n.ends_with(".db") {
                    e.metadata().ok()?.modified().ok()?.elapsed().ok().map(|d| d.as_secs())
                } else {
                    None
                }
            })
            .min();
        if newest_age.map(|a| a < max_age_secs).unwrap_or(false) {
            return Ok(None);
        }
        self.backup_db().map(Some)
    }

    pub fn retry_failed_dag(&self, mission_id: &str) -> Result<usize, String> {
        let conn = self.conn.lock().map_err(|_| "autostore lock")?;
        conn.execute(
            "UPDATE dag_nodes SET status='todo', note='retried' WHERE mission_id=?1 AND status IN ('failed','blocked')",
            params![mission_id],
        ).map_err(|e| e.to_string())
    }

    /// Atomic step claim for Dual-AGY coordination (only claims when status is `todo`).
    pub fn claim_dag_step(&self, mission_id: &str, step_id: &str, owner: &str) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|_| "autostore lock")?;
        let note = redact_str(&format!("claimed by {}", owner));
        let n = conn.execute(
            "UPDATE dag_nodes SET status='running', note=?1 WHERE mission_id=?2 AND step_id=?3 AND status='todo'",
            params![note, mission_id, step_id],
        ).map_err(|e| e.to_string())?;
        Ok(n > 0)
    }

    pub fn list_backups(&self) -> Vec<serde_json::Value> {
        let dir = format!("{}/backups", data_dir());
        let Ok(rd) = std::fs::read_dir(&dir) else { return Vec::new() };
        let mut out: Vec<(String, u64)> = rd.flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                if name.starts_with("jarvis-core-") && name.ends_with(".db") {
                    let sz = e.metadata().ok().map(|m| m.len()).unwrap_or(0);
                    Some((name, sz))
                } else {
                    None
                }
            })
            .collect();
        out.sort_by(|a, b| b.0.cmp(&a.0));
        out.into_iter().map(|(name, bytes)| serde_json::json!({ "name": name, "bytes": bytes })).collect()
    }

    /// Updates one node's status and automatically marks downstream nodes `blocked` on failure,
    /// returning `(ready_steps, all_terminal)`.
    pub fn update_dag_step(&self, mission_id: &str, step_id: &str, status: &str, note: &str) -> Result<(Vec<String>, bool), String> {
        let mut conn = self.conn.lock().map_err(|_| "autostore lock")?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "UPDATE dag_nodes SET status=?1, note=?2 WHERE mission_id=?3 AND step_id=?4",
            params![status, redact_str(note), mission_id, step_id],
        ).map_err(|e| e.to_string())?;
        let nodes: Vec<DagNode> = {
            let mut stmt = tx
                .prepare("SELECT mission_id,step_id,title,depends_json,status,note FROM dag_nodes WHERE mission_id=?1 ORDER BY rowid ASC")
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![mission_id], |r| {
                    let deps_s: String = r.get(3)?;
                    let depends_on: Vec<String> = serde_json::from_str(&deps_s).unwrap_or_default();
                    Ok(DagNode {
                        mission_id: r.get(0)?,
                        step_id: r.get(1)?,
                        title: r.get(2)?,
                        depends_on,
                        status: r.get(4)?,
                        note: r.get(5)?,
                    })
                })
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?
        };
        let status_map: std::collections::HashMap<&str, &str> = nodes.iter().map(|n| (n.step_id.as_str(), n.status.as_str())).collect();
        let mut ready = Vec::new();
        let mut to_block = Vec::new();
        for n in &nodes {
            if n.status == "todo" {
                let dep_failed = n.depends_on.iter().any(|d| matches!(status_map.get(d.as_str()), Some(&"failed" | &"blocked")));
                let all_done = n.depends_on.iter().all(|d| status_map.get(d.as_str()) == Some(&"done"));
                if dep_failed {
                    to_block.push(n.step_id.clone());
                } else if all_done {
                    ready.push(n.step_id.clone());
                }
            }
        }
        for sid in &to_block {
            let _ = tx.execute(
                "UPDATE dag_nodes SET status='blocked', note='upstream dependency failed' WHERE mission_id=?1 AND step_id=?2",
                params![mission_id, sid],
            );
        }
        tx.commit().map_err(|e| e.to_string())?;
        let all_term = !nodes.is_empty() && nodes.iter().all(|n| {
            let s = if to_block.contains(&n.step_id) { "blocked" } else { n.status.as_str() };
            matches!(s, "done" | "failed" | "blocked")
        });
        Ok((ready, all_term))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dag_ready_and_block_propagation() {
        let s = AutoStore::open(":memory:").unwrap();
        s.set_dag("m1", &[
            DagNode { mission_id: "m1".into(), step_id: "a".into(), title: "Build".into(), depends_on: vec![], status: "todo".into(), note: "".into() },
            DagNode { mission_id: "m1".into(), step_id: "b".into(), title: "Test".into(), depends_on: vec!["a".into()], status: "todo".into(), note: "".into() },
            DagNode { mission_id: "m1".into(), step_id: "c".into(), title: "Install".into(), depends_on: vec!["b".into()], status: "todo".into(), note: "".into() },
        ]).unwrap();
        let (r1, term1) = s.update_dag_step("m1", "a", "done", "ok").unwrap();
        assert_eq!(r1, vec!["b".to_string()]);
        assert!(!term1);
        let (r2, term2) = s.update_dag_step("m1", "b", "failed", "err").unwrap();
        assert!(r2.is_empty());
        assert!(term2);
        assert_eq!(s.get_dag("m1").unwrap()[2].status, "blocked");
    }
}
