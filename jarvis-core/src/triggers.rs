use crate::{resmgr, teams_client};
use chrono::{Local, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

const MAX_CONSECUTIVE_FAILURES: i64 = 5;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Trigger {
    pub id: String,
    pub name: String,
    /// "interval" | "daily" | "resource_alert" | "file_mtime" | "webhook"
    pub kind: String,
    /// interval: seconds (e.g. "300"); daily: "HH:MM"; resource_alert: "ram_pct>=85" or "temp_c>=40" or "swap_pct>=80"; file_mtime: "/abs/path"
    pub spec: String,
    pub target: String,
    pub message: String,
    /// "task" | "message"
    pub as_kind: String,
    pub target_url: String,
    pub cooldown_sec: i64,
    pub max_per_day: i64,
    pub enabled: bool,
    pub last_fired_at: i64,
    pub day_bucket: String,
    pub day_count: i64,
    pub consecutive_failures: i64,
    pub last_status: String,
    pub last_error: String,
    pub last_seen_mtime: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewTrigger {
    pub id: Option<String>,
    pub name: String,
    pub kind: String,
    pub spec: String,
    pub target: String,
    pub message: String,
    pub as_kind: Option<String>,
    pub target_url: Option<String>,
    pub cooldown_sec: Option<i64>,
    pub max_per_day: Option<i64>,
    pub enabled: Option<bool>,
}

#[derive(Clone)]
pub struct TriggerStore {
    conn: Arc<Mutex<Connection>>,
}

impl TriggerStore {
    pub fn from_shared(conn: Arc<Mutex<Connection>>) -> Result<Self, String> {
        {
            let c = conn.lock().map_err(|_| "trigger lock poisoned")?;
            c.execute_batch(
                "CREATE TABLE IF NOT EXISTS triggers (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    kind TEXT NOT NULL,
                    spec TEXT NOT NULL,
                    target TEXT NOT NULL,
                    message TEXT NOT NULL,
                    as_kind TEXT NOT NULL DEFAULT 'task',
                    target_url TEXT NOT NULL DEFAULT '',
                    cooldown_sec INTEGER NOT NULL DEFAULT 300,
                    max_per_day INTEGER NOT NULL DEFAULT 24,
                    enabled INTEGER NOT NULL DEFAULT 1,
                    last_fired_at INTEGER NOT NULL DEFAULT 0,
                    day_bucket TEXT NOT NULL DEFAULT '',
                    day_count INTEGER NOT NULL DEFAULT 0,
                    consecutive_failures INTEGER NOT NULL DEFAULT 0,
                    last_status TEXT NOT NULL DEFAULT '',
                    last_error TEXT NOT NULL DEFAULT '',
                    last_seen_mtime INTEGER NOT NULL DEFAULT 0,
                    created_at INTEGER NOT NULL DEFAULT 0
                );",
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(Self { conn })
    }

    pub fn list(&self) -> Result<Vec<Trigger>, String> {
        let c = self.conn.lock().map_err(|_| "trigger lock poisoned")?;
        let mut stmt = c
            .prepare(
                "SELECT id,name,kind,spec,target,message,as_kind,target_url,cooldown_sec,max_per_day,
                        enabled,last_fired_at,day_bucket,day_count,consecutive_failures,last_status,
                        last_error,last_seen_mtime,created_at
                 FROM triggers ORDER BY created_at ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok(Trigger {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    kind: r.get(2)?,
                    spec: r.get(3)?,
                    target: r.get(4)?,
                    message: r.get(5)?,
                    as_kind: r.get(6)?,
                    target_url: r.get(7)?,
                    cooldown_sec: r.get(8)?,
                    max_per_day: r.get(9)?,
                    enabled: r.get::<_, i64>(10)? != 0,
                    last_fired_at: r.get(11)?,
                    day_bucket: r.get(12)?,
                    day_count: r.get(13)?,
                    consecutive_failures: r.get(14)?,
                    last_status: r.get(15)?,
                    last_error: r.get(16)?,
                    last_seen_mtime: r.get(17)?,
                    created_at: r.get(18)?,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }

    pub fn get(&self, id: &str) -> Result<Option<Trigger>, String> {
        Ok(self.list()?.into_iter().find(|t| t.id == id))
    }

    pub fn upsert(&self, n: NewTrigger) -> Result<Trigger, String> {
        let kind = n.kind.trim().to_lowercase();
        if !matches!(
            kind.as_str(),
            "interval" | "daily" | "resource_alert" | "file_mtime" | "webhook"
        ) {
            return Err(format!(
                "invalid trigger kind '{}'; use: interval|daily|resource_alert|file_mtime|webhook",
                kind
            ));
        }
        if n.name.trim().is_empty() || n.target.trim().is_empty() || n.message.trim().is_empty() {
            return Err("name, target, and message are required".into());
        }
        let id = n
            .id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("tr_{}", uuid::Uuid::new_v4().simple().to_string().chars().take(10).collect::<String>()));
        let as_kind = if n.as_kind.as_deref() == Some("message") {
            "message".to_string()
        } else {
            "task".to_string()
        };
        let now = Utc::now().timestamp();
        let enabled = n.enabled.unwrap_or(true);
        let cooldown = n.cooldown_sec.unwrap_or(300).max(0);
        let max_per_day = n.max_per_day.unwrap_or(24).max(1);
        let target_url = n.target_url.unwrap_or_default();

        let c = self.conn.lock().map_err(|_| "trigger lock poisoned")?;
        c.execute(
            "INSERT INTO triggers (id,name,kind,spec,target,message,as_kind,target_url,cooldown_sec,max_per_day,enabled,created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
             ON CONFLICT(id) DO UPDATE SET
               name=excluded.name,
               kind=excluded.kind,
               spec=excluded.spec,
               target=excluded.target,
               message=excluded.message,
               as_kind=excluded.as_kind,
               target_url=excluded.target_url,
               cooldown_sec=excluded.cooldown_sec,
               max_per_day=excluded.max_per_day,
               enabled=excluded.enabled",
            params![
                id,
                n.name.trim(),
                kind,
                n.spec.trim(),
                n.target.trim(),
                n.message.trim(),
                as_kind,
                target_url.trim(),
                cooldown,
                max_per_day,
                if enabled { 1i64 } else { 0i64 },
                now
            ],
        )
        .map_err(|e| e.to_string())?;
        drop(c);

        self.get(&id)?.ok_or_else(|| "trigger insert failed".into())
    }

    pub fn set_enabled(&self, id: &str, enabled: bool) -> Result<bool, String> {
        let c = self.conn.lock().map_err(|_| "trigger lock poisoned")?;
        let n = c
            .execute(
                "UPDATE triggers SET enabled=?1, consecutive_failures=CASE WHEN ?1=1 THEN 0 ELSE consecutive_failures END WHERE id=?2",
                params![if enabled { 1i64 } else { 0i64 }, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(n > 0)
    }

    pub fn delete(&self, id: &str) -> Result<bool, String> {
        let c = self.conn.lock().map_err(|_| "trigger lock poisoned")?;
        let n = c
            .execute("DELETE FROM triggers WHERE id=?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(n > 0)
    }

    fn record_result(&self, id: &str, ok: bool, status: &str, err: &str, new_mtime: Option<i64>) {
        let now = Utc::now().timestamp();
        let today = Local::now().format("%Y-%m-%d").to_string();
        if let Ok(c) = self.conn.lock() {
            if ok {
                let _ = c.execute(
                    "UPDATE triggers SET
                        last_fired_at=?1,
                        day_count=CASE WHEN day_bucket=?2 THEN day_count+1 ELSE 1 END,
                        day_bucket=?2,
                        consecutive_failures=0,
                        last_status=?3,
                        last_error='',
                        last_seen_mtime=COALESCE(?4, last_seen_mtime)
                     WHERE id=?5",
                    params![now, today, status, new_mtime, id],
                );
            } else {
                let _ = c.execute(
                    "UPDATE triggers SET
                        consecutive_failures=consecutive_failures+1,
                        enabled=CASE WHEN consecutive_failures+1 >= ?1 THEN 0 ELSE enabled END,
                        last_status='error',
                        last_error=?2
                     WHERE id=?3",
                    params![MAX_CONSECUTIVE_FAILURES, err, id],
                );
            }
        }
    }

    pub async fn fire(&self, t: &Trigger, extra_note: Option<&str>, new_mtime: Option<i64>) -> Result<Value, String> {
        let cfg = teams_client::load_config(if t.target_url.is_empty() {
            None
        } else {
            Some(t.target_url.as_str())
        });
        let msg = if let Some(note) = extra_note.filter(|s| !s.trim().is_empty()) {
            format!("{} ({})", t.message, note.trim())
        } else {
            t.message.clone()
        };
        match teams_client::send(&cfg, &t.target, &msg, &t.as_kind, Some(&t.name)).await {
            Ok(reply) => {
                self.record_result(&t.id, true, "ok", "", new_mtime);
                Ok(json!({ "ok": true, "trigger": t.id, "reply": reply }))
            }
            Err(e) => {
                self.record_result(&t.id, false, "error", &e, None);
                Err(e)
            }
        }
    }

    pub async fn fire_by_id(&self, id: &str, extra_note: Option<&str>) -> Result<Value, String> {
        let t = self
            .get(id)?
            .ok_or_else(|| format!("no trigger with id '{}'", id))?;
        self.fire(&t, extra_note, None).await
    }

    fn within_budget(t: &Trigger, now: i64, today: &str) -> bool {
        if t.cooldown_sec > 0 && now - t.last_fired_at < t.cooldown_sec {
            return false;
        }
        if t.day_bucket == today && t.day_count >= t.max_per_day {
            return false;
        }
        true
    }

    fn eval_resource_spec(spec: &str, snap: &resmgr::ResourceSnapshot) -> Option<String> {
        let s = spec.trim().to_lowercase();
        if let Some((metric, thresh_s)) = s.split_once("<=") {
            let thresh: f64 = thresh_s.trim().parse().ok()?;
            return match metric.trim() {
                "disk_free_gb" if snap.disk_free_gb <= thresh => {
                    Some(format!("disk_free_gb={:.1} <= {}", snap.disk_free_gb, thresh))
                }
                _ => None,
            };
        }
        let (metric, thresh_s) = s.split_once(">=")?;
        let thresh: f64 = thresh_s.trim().parse().ok()?;
        match metric.trim() {
            "swap_pct" => {
                if snap.swap_used_pct >= thresh {
                    Some(format!("swap_pct={:.1} >= {}", snap.swap_used_pct, thresh))
                } else {
                    None
                }
            }
            "ram_pct" => {
                let total = snap.mem_total_mb.max(1) as f64;
                let used = snap.mem_total_mb.saturating_sub(snap.mem_available_mb) as f64;
                let pct = (used / total) * 100.0;
                if pct >= thresh {
                    Some(format!("ram_pct={:.1} >= {}", pct, thresh))
                } else {
                    None
                }
            }
            "temp_c" => {
                if snap.battery_temp_c >= thresh {
                    Some(format!("temp_c={:.1} >= {}", snap.battery_temp_c, thresh))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    pub async fn tick_due(&self, killed: &Arc<AtomicBool>) -> usize {
        if killed.load(Ordering::Relaxed) {
            return 0;
        }
        let triggers = match self.list() {
            Ok(v) => v,
            Err(_) => return 0,
        };
        let now = Utc::now().timestamp();
        let local_now = Local::now();
        let today = local_now.format("%Y-%m-%d").to_string();
        let hhmm = local_now.format("%H:%M").to_string();
        let snap = resmgr::snapshot();

        let mut fired = 0usize;
        for t in triggers {
            if !t.enabled || !Self::within_budget(&t, now, &today) {
                continue;
            }
            let due_note: Option<(Option<String>, Option<i64>)> = match t.kind.as_str() {
                "interval" => {
                    let secs: i64 = t.spec.trim().parse().unwrap_or(0);
                    if secs > 0 && now - t.last_fired_at >= secs {
                        Some((Some(format!("interval {}s", secs)), None))
                    } else {
                        None
                    }
                }
                "daily" => {
                    if t.spec.trim() == hhmm && t.day_bucket != today {
                        Some((Some(format!("daily {}", hhmm)), None))
                    } else {
                        None
                    }
                }
                "resource_alert" => Self::eval_resource_spec(&t.spec, &snap).map(|note| (Some(note), None)),
                "file_mtime" => {
                    let p = t.spec.trim();
                    match fs::metadata(p).and_then(|m| m.modified()) {
                        Ok(mt) => {
                            let secs = mt
                                .duration_since(UNIX_EPOCH)
                                .map(|d| d.as_secs() as i64)
                                .unwrap_or(0);
                            if t.last_seen_mtime > 0 && secs > t.last_seen_mtime {
                                Some((Some(format!("file updated: {}", p)), Some(secs)))
                            } else if t.last_seen_mtime == 0 && secs > 0 {
                                // Seed baseline mtime without firing spuriously.
                                if let Ok(c) = self.conn.lock() {
                                    let _ = c.execute(
                                        "UPDATE triggers SET last_seen_mtime=?1 WHERE id=?2",
                                        params![secs, t.id],
                                    );
                                }
                                None
                            } else {
                                None
                            }
                        }
                        Err(_) => None,
                    }
                }
                _ => None, // webhook triggers fire via REST/CLI only
            };

            if let Some((note, new_mt)) = due_note {
                if self.fire(&t, note.as_deref(), new_mt).await.is_ok() {
                    fired += 1;
                }
            }
        }
        fired
    }
}

pub async fn run_cli(args: &[String]) -> Result<Value, String> {
    let shared = crate::store::open_default_shared_db()?;
    let store = TriggerStore::from_shared(shared)?;
    let sub = args.first().map(|s| s.as_str()).unwrap_or("list");

    match sub {
        "list" => Ok(json!({ "triggers": store.list()? })),
        "add" => {
            let name = args.get(1).ok_or("usage: jarvis-core triggers add <name> <kind> <spec> <target> <message> [target_url]")?;
            let kind = args.get(2).ok_or("missing kind (interval|daily|resource_alert|file_mtime|webhook)")?;
            let spec = args.get(3).ok_or("missing spec")?;
            let target = args.get(4).ok_or("missing target (member or team)")?;
            let message = args.get(5).ok_or("missing message")?;
            let target_url = args.get(6).cloned();
            let t = store.upsert(NewTrigger {
                id: None,
                name: name.clone(),
                kind: kind.clone(),
                spec: spec.clone(),
                target: target.clone(),
                message: message.clone(),
                as_kind: Some("task".into()),
                target_url,
                cooldown_sec: Some(300),
                max_per_day: Some(24),
                enabled: Some(true),
            })?;
            Ok(json!({ "ok": true, "trigger": t }))
        }
        "fire" => {
            let id = args.get(1).ok_or("usage: jarvis-core triggers fire <id>")?;
            store.fire_by_id(id, Some("manual cli fire")).await
        }
        "enable" => {
            let id = args.get(1).ok_or("usage: jarvis-core triggers enable <id>")?;
            Ok(json!({ "ok": store.set_enabled(id, true)? }))
        }
        "disable" => {
            let id = args.get(1).ok_or("usage: jarvis-core triggers disable <id>")?;
            Ok(json!({ "ok": store.set_enabled(id, false)? }))
        }
        "remove" | "delete" => {
            let id = args.get(1).ok_or("usage: jarvis-core triggers remove <id>")?;
            Ok(json!({ "ok": store.delete(id)? }))
        }
        other => Err(format!(
            "unknown triggers subcommand '{}'; use: list|add|fire|enable|disable|remove",
            other
        )),
    }
}
