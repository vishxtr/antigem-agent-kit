use crate::redact::redact;
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodApproval {
    pub id: String,
    pub task_id: String,
    pub action: String,
    pub target: String,
    pub risk: String, // LOW | MED | HIGH | CRITICAL
    pub preview_redacted: String,
    pub status: String, // pending | approved | denied | executed
    pub created_at: String,
    pub decided_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodSchedule {
    pub id: String,
    pub name: String,
    pub action: String,
    pub target: String,
    pub payload_json: String,
    pub every_mins: i64,
    pub next_run_ts: i64,
    pub last_run_ts: i64,
    pub enabled: bool,
    pub governor_safe: bool, // defer when THROTTLED / ORANGE / RED
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodDraftStep {
    pub action: String,
    pub target: String,
    #[serde(default)]
    pub payload: Value,
}

pub struct NodStore {
    conn: Arc<Mutex<Connection>>,
}

impl NodStore {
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
            let conn = shared.lock().map_err(|_| "nod lock")?;
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS nod_approvals (
               id TEXT PRIMARY KEY,
               task_id TEXT NOT NULL,
               action TEXT NOT NULL,
               target TEXT NOT NULL,
               risk TEXT NOT NULL,
               preview_redacted TEXT NOT NULL,
               status TEXT NOT NULL,
               created_at TEXT NOT NULL,
               decided_at TEXT NOT NULL DEFAULT ''
             );
             CREATE TABLE IF NOT EXISTS nod_schedules (
               id TEXT PRIMARY KEY,
               name TEXT NOT NULL,
               action TEXT NOT NULL,
               target TEXT NOT NULL,
               payload_json TEXT NOT NULL,
               every_mins INTEGER NOT NULL,
               next_run_ts INTEGER NOT NULL,
               last_run_ts INTEGER NOT NULL DEFAULT 0,
               enabled INTEGER NOT NULL DEFAULT 1,
               governor_safe INTEGER NOT NULL DEFAULT 1
             );
             CREATE TABLE IF NOT EXISTS nod_firewall (
               host TEXT PRIMARY KEY,
               mode TEXT NOT NULL,
               note TEXT NOT NULL DEFAULT ''
             );",
            )
            .map_err(|e| e.to_string())?;
        }
        Ok(Self { conn: shared })
    }

    pub fn request_approval(
        &self,
        task_id: &str,
        action: &str,
        target: &str,
        preview: &str,
    ) -> Result<NodApproval, String> {
        let risk = classify_risk(action, target);
        let (safe_preview, _) = redact(preview);
        let id = format!("nod_{}", &uuid::Uuid::new_v4().simple().to_string()[..10]);
        let now = Utc::now().to_rfc3339();
        let status = if risk == "LOW" { "approved" } else { "pending" };
        let decided = if risk == "LOW" { now.clone() } else { String::new() };
        let item = NodApproval {
            id: id.clone(),
            task_id: task_id.to_string(),
            action: action.to_string(),
            target: target.to_string(),
            risk: risk.to_string(),
            preview_redacted: safe_preview,
            status: status.to_string(),
            created_at: now,
            decided_at: decided,
        };
        let conn = self.conn.lock().map_err(|_| "nod lock")?;
        conn.execute(
            "INSERT INTO nod_approvals(id,task_id,action,target,risk,preview_redacted,status,created_at,decided_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                item.id,
                item.task_id,
                item.action,
                item.target,
                item.risk,
                item.preview_redacted,
                item.status,
                item.created_at,
                item.decided_at
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(item)
    }

    pub fn list_approvals(&self, status_filter: Option<&str>, limit: usize) -> Result<Vec<NodApproval>, String> {
        let conn = self.conn.lock().map_err(|_| "nod lock")?;
        let mut out = Vec::new();
        let map_row = |r: &rusqlite::Row| {
            Ok(NodApproval {
                id: r.get(0)?,
                task_id: r.get(1)?,
                action: r.get(2)?,
                target: r.get(3)?,
                risk: r.get(4)?,
                preview_redacted: r.get(5)?,
                status: r.get(6)?,
                created_at: r.get(7)?,
                decided_at: r.get(8)?,
            })
        };
        if let Some(st) = status_filter {
            let mut stmt = conn
                .prepare(
                    "SELECT id,task_id,action,target,risk,preview_redacted,status,created_at,decided_at
                     FROM nod_approvals WHERE status=?1 ORDER BY created_at DESC LIMIT ?2",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt.query_map(params![st, limit as i64], map_row).map_err(|e| e.to_string())?;
            for r in rows { out.push(r.map_err(|e| e.to_string())?); }
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT id,task_id,action,target,risk,preview_redacted,status,created_at,decided_at
                     FROM nod_approvals ORDER BY created_at DESC LIMIT ?1",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt.query_map(params![limit as i64], map_row).map_err(|e| e.to_string())?;
            for r in rows { out.push(r.map_err(|e| e.to_string())?); }
        }
        Ok(out)
    }

    pub fn claim_approved_for_exec(&self, id: &str) -> Result<Option<NodApproval>, String> {
        let conn = self.conn.lock().map_err(|_| "nod lock")?;
        let item: Option<NodApproval> = conn
            .query_row(
                "SELECT id,task_id,action,target,risk,preview_redacted,status,created_at,decided_at
                 FROM nod_approvals WHERE id=?1 AND status='approved'",
                params![id],
                |r| {
                    Ok(NodApproval {
                        id: r.get(0)?,
                        task_id: r.get(1)?,
                        action: r.get(2)?,
                        target: r.get(3)?,
                        risk: r.get(4)?,
                        preview_redacted: r.get(5)?,
                        status: r.get(6)?,
                        created_at: r.get(7)?,
                        decided_at: r.get(8)?,
                    })
                },
            )
            .ok();
        let Some(mut a) = item else { return Ok(None) };
        let now = Utc::now().to_rfc3339();
        let n = conn
            .execute(
                "UPDATE nod_approvals SET status='executed', decided_at=?1 WHERE id=?2 AND status='approved'",
                params![now, id],
            )
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(None);
        }
        a.status = "executed".into();
        a.decided_at = now;
        Ok(Some(a))
    }

    pub fn decide_approval(&self, id: &str, approve: bool) -> Result<bool, String> {
        let status = if approve { "approved" } else { "denied" };
        let now = Utc::now().to_rfc3339();
        let conn = self.conn.lock().map_err(|_| "nod lock")?;
        let n = conn
            .execute(
                "UPDATE nod_approvals SET status=?1, decided_at=?2 WHERE id=?3 AND status='pending'",
                params![status, now, id],
            )
            .map_err(|e| e.to_string())?;
        Ok(n > 0)
    }

    pub fn upsert_schedule(&self, s: &NodSchedule) -> Result<(), String> {
        if s.every_mins < 1 {
            return Err("every_mins must be >= 1".into());
        }
        let (safe_payload, _) = redact(&s.payload_json);
        let conn = self.conn.lock().map_err(|_| "nod lock")?;
        conn.execute(
            "INSERT INTO nod_schedules(id,name,action,target,payload_json,every_mins,next_run_ts,last_run_ts,enabled,governor_safe)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(id) DO UPDATE SET
               name=excluded.name, action=excluded.action, target=excluded.target,
               payload_json=excluded.payload_json, every_mins=excluded.every_mins,
               next_run_ts=excluded.next_run_ts, enabled=excluded.enabled,
               governor_safe=excluded.governor_safe",
            params![
                s.id,
                s.name,
                s.action,
                s.target,
                safe_payload,
                s.every_mins,
                s.next_run_ts,
                s.last_run_ts,
                if s.enabled { 1 } else { 0 },
                if s.governor_safe { 1 } else { 0 }
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_schedules(&self) -> Result<Vec<NodSchedule>, String> {
        let conn = self.conn.lock().map_err(|_| "nod lock")?;
        let mut stmt = conn
            .prepare(
                "SELECT id,name,action,target,payload_json,every_mins,next_run_ts,last_run_ts,enabled,governor_safe
                 FROM nod_schedules ORDER BY enabled DESC, next_run_ts ASC",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok(NodSchedule {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    action: r.get(2)?,
                    target: r.get(3)?,
                    payload_json: r.get(4)?,
                    every_mins: r.get(5)?,
                    next_run_ts: r.get(6)?,
                    last_run_ts: r.get(7)?,
                    enabled: r.get::<_, i64>(8)? != 0,
                    governor_safe: r.get::<_, i64>(9)? != 0,
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn delete_schedule(&self, id: &str) -> Result<bool, String> {
        let conn = self.conn.lock().map_err(|_| "nod lock")?;
        let n = conn
            .execute("DELETE FROM nod_schedules WHERE id=?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(n > 0)
    }

    /// Claims schedules that are due right now (respects governor_safe under throttling).
    /// High-risk actions automatically queue in `nod_approvals` instead of running blindly!
    pub fn tick_due_schedules(&self, throttled: bool) -> Result<Vec<String>, String> {
        let now = Utc::now().timestamp();
        let all = self.list_schedules()?;
        let mut queued = Vec::new();
        for s in all {
            if !s.enabled || s.next_run_ts > now {
                continue;
            }
            if s.governor_safe && throttled {
                continue;
            }
            let risk = classify_risk(&s.action, &s.target);
            if risk != "LOW" {
                let _ = self.request_approval(&s.id, &s.action, &s.target, &format!("[cron:{}] {}", s.name, s.payload_json));
                queued.push(format!("{}:approval_queued", s.id));
            } else {
                queued.push(format!("{}:ready", s.id));
            }
            let next = now + s.every_mins.max(1) * 60;
            if let Ok(conn) = self.conn.lock() {
                let _ = conn.execute(
                    "UPDATE nod_schedules SET last_run_ts=?1, next_run_ts=?2 WHERE id=?3",
                    params![now, next, s.id],
                );
            }
        }
        Ok(queued)
    }

    pub fn set_firewall_rule(&self, host: &str, mode: &str, note: &str) -> Result<(), String> {
        let h = host.trim().to_ascii_lowercase();
        let m = match mode {
            "allow" | "deny" => mode,
            _ => return Err("mode must be allow or deny".into()),
        };
        let conn = self.conn.lock().map_err(|_| "nod lock")?;
        conn.execute(
            "INSERT INTO nod_firewall(host,mode,note) VALUES(?1,?2,?3)
             ON CONFLICT(host) DO UPDATE SET mode=excluded.mode, note=excluded.note",
            params![h, m, note],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn list_firewall(&self) -> Result<Vec<Value>, String> {
        let conn = self.conn.lock().map_err(|_| "nod lock")?;
        let mut stmt = conn
            .prepare("SELECT host,mode,note FROM nod_firewall ORDER BY host ASC")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok(json!({
                    "host": r.get::<_, String>(0)?,
                    "mode": r.get::<_, String>(1)?,
                    "note": r.get::<_, String>(2)?,
                }))
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn check_firewall(&self, target: &str) -> (bool, String) {
        let low = target.trim().to_ascii_lowercase();
        for bad_scheme in ["file://", "ftp://", "gopher://", "data:", "javascript:"] {
            if low.starts_with(bad_scheme) {
                return (false, format!("blocked unsafe scheme {}", bad_scheme));
            }
        }
        let host = extract_host(target);
        if host.is_empty() {
            if low.contains("://") {
                return (false, "blocked unrecognized URL scheme/host".into());
            }
            return (true, "local-non-url".into());
        }
    if let Some(ip) = parse_any_ip(&host) {
        if is_blocked_private_ip(ip) {
            return (false, format!("blocked private/link-local IP {}", ip));
        }
    }
        if host == "localhost"
            || host.ends_with(".local")
            || host.ends_with(".localhost")
            || host.ends_with(".nip.io")
            || host.ends_with(".sslip.io")
            || host.ends_with(".xip.io")
            || host.ends_with(".lvh.me")
            || host.ends_with(".localtest.me")
        {
            return (false, format!("blocked loopback/rebinding host {}", host));
        }
        if let Ok(conn) = self.conn.lock() {
            let mode: Result<String, _> = conn.query_row(
                "SELECT mode FROM nod_firewall WHERE host=?1",
                params![host],
                |r| r.get(0),
            );
            if let Ok(m) = mode {
                return if m == "deny" {
                    (false, format!("denied by nod_firewall rule for {}", host))
                } else {
                    (true, format!("allowed by nod_firewall rule for {}", host))
                };
            }
        }
        if low.starts_with("http://") {
            return (false, format!("blocked plaintext http:// to {} (use https://)", host));
        }
        (true, format!("allowed https host {}", host))
    }

    /// Resolves DNS for an https:// URL and rejects if ANY returned IP is private/loopback/NAT64-private.
    pub async fn check_firewall_dns(&self, target: &str) -> (bool, String) {
        let (ok, why) = self.check_firewall(target);
        if !ok {
            return (false, why);
        }
        let host = extract_host(target);
        if host.is_empty() {
            return (true, why);
        }
        match tokio::time::timeout(
            std::time::Duration::from_secs(3),
            tokio::net::lookup_host(format!("{}:443", host)),
        )
        .await
        {
            Ok(Ok(addrs)) => {
                let mut count = 0usize;
                for sa in addrs {
                    count += 1;
                    if is_blocked_private_ip(sa.ip()) {
                        return (false, format!("DNS resolved {} to blocked IP {}", host, sa.ip()));
                    }
                }
                if count == 0 {
                    return (false, format!("DNS returned no addresses for {}", host));
                }
                (true, format!("DNS-verified {} ({} addr)", host, count))
            }
            Ok(Err(e)) => (false, format!("DNS lookup failed for {}: {}", host, e)),
            Err(_) => (false, format!("DNS lookup timed out for {}", host)),
        }
    }

    /// Headless Nod Draft/Dry-Run Validator: zero destructive side effects!
    pub fn validate_draft(&self, steps: &[NodDraftStep]) -> Value {
        let mut out = Vec::new();
        let mut blocked = 0usize;
        let mut needs_approval = 0usize;
        for (idx, s) in steps.iter().enumerate() {
            let risk = classify_risk(&s.action, &s.target);
            let (fw_ok, fw_reason) = self.check_firewall(&s.target);
            if !fw_ok { blocked += 1; }
            if risk != "LOW" { needs_approval += 1; }
            out.push(json!({
                "index": idx,
                "action": s.action,
                "target": s.target,
                "risk": risk,
                "requires_approval": risk != "LOW",
                "firewall_ok": fw_ok,
                "firewall_reason": fw_reason
            }));
        }
        json!({
            "dry_run": true,
            "ok": blocked == 0,
            "steps_total": steps.len(),
            "blocked": blocked,
            "requires_approval": needs_approval,
            "steps": out
        })
    }

    pub fn summary(&self) -> Value {
        let pending = self.list_approvals(Some("pending"), 50).map(|v| v.len()).unwrap_or(0);
        let scheds = self.list_schedules().map(|v| v.len()).unwrap_or(0);
        let fw = self.list_firewall().map(|v| v.len()).unwrap_or(0);
        json!({
            "engine": "jarvis-nod-rust",
            "mode": "headless",
            "docker_required": false,
            "pending_approvals": pending,
            "schedules": scheds,
            "firewall_rules": fw
        })
    }
}

pub fn check_firewall_static(target: &str) -> (bool, String) {
    let low = target.trim().to_ascii_lowercase();
    for bad_scheme in ["file://", "ftp://", "gopher://", "data:", "javascript:"] {
        if low.starts_with(bad_scheme) {
            return (false, format!("blocked unsafe scheme {}", bad_scheme));
        }
    }
    let host = extract_host(target);
    if host.is_empty() {
        if low.contains("://") {
            return (false, "blocked unrecognized URL scheme/host".into());
        }
        return (true, "local-non-url".into());
    }
    if let Some(ip) = parse_any_ip(&host) {
        if is_blocked_private_ip(ip) {
            return (false, format!("blocked private/link-local IP {}", ip));
        }
    }
    if host == "localhost"
        || host.ends_with(".local")
        || host.ends_with(".localhost")
        || host.ends_with(".nip.io")
        || host.ends_with(".sslip.io")
        || host.ends_with(".xip.io")
        || host.ends_with(".lvh.me")
        || host.ends_with(".localtest.me")
    {
        return (false, format!("blocked loopback/rebinding host {}", host));
    }
    if low.starts_with("http://") {
        return (false, format!("blocked plaintext http:// to {} (use https://)", host));
    }
    (true, format!("allowed https host {}", host))
}

pub fn classify_risk(action: &str, target: &str) -> &'static str {
    let a = action.to_ascii_lowercase();
    let t = target.to_ascii_lowercase();
    if a.contains("pay") || a.contains("delete") || a.contains("wipe") || a.contains("uninstall") || t.contains("bank") {
        "CRITICAL"
    } else if a.contains("email_send") || a.contains("send") || a.contains("post") || a.contains("publish") || a.contains("config_overwrite") || a.contains("shell") {
        "HIGH"
    } else if a.contains("write") || a.contains("edit") || a.contains("http") || a.contains("webhook") || a.contains("browser") {
        "MED"
    } else {
        "LOW"
    }
}

fn extract_host(target: &str) -> String {
    let s = target.trim();
    let after = if let Some(r) = s.strip_prefix("https://").or_else(|| s.strip_prefix("HTTPS://")) {
        r
    } else if let Some(r) = s.strip_prefix("http://").or_else(|| s.strip_prefix("HTTP://")) {
        r
    } else {
        return String::new();
    };
    let auth = after
        .split('/')
        .next()
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("")
        .split('#')
        .next()
        .unwrap_or("");
    // Strip optional userinfo@
    let hostport = auth.rsplit_once('@').map(|(_, h)| h).unwrap_or(auth);
    // Handle bracketed IPv6 properly: [::1]:8795 -> ::1
    if let Some(rest) = hostport.strip_prefix('[') {
        return rest
            .split(']')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
    }
    hostport
        .split(':')
        .next()
        .unwrap_or("")
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

pub fn parse_any_ip(host: &str) -> Option<IpAddr> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Some(ip);
    }
    // Single-integer decimal (e.g. 2130706433) or hex (0x7f000001) IPv4 encoding
    if let Some(hex) = host.strip_prefix("0x") {
        if let Ok(n) = u32::from_str_radix(hex, 16) {
            return Some(IpAddr::V4(std::net::Ipv4Addr::from(n)));
        }
    } else if !host.is_empty() && host.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(n) = host.parse::<u32>() {
            return Some(IpAddr::V4(std::net::Ipv4Addr::from(n)));
        }
    }
    // Shorthand/octal IPv4 (e.g. 127.1, 0177.0.0.1) via POSIX inet_aton rules
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() >= 2 && parts.len() <= 4 && parts.iter().all(|p| !p.is_empty()) {
        let mut vals = Vec::with_capacity(parts.len());
        let mut all_ok = true;
        for p in &parts {
            let parsed = if let Some(hx) = p.strip_prefix("0x") {
                u32::from_str_radix(hx, 16).ok()
            } else if p.starts_with('0') && p.len() > 1 && p.chars().all(|c| ('0'..='7').contains(&c)) {
                u32::from_str_radix(&p[1..], 8).ok()
            } else if p.chars().all(|c| c.is_ascii_digit()) {
                p.parse::<u32>().ok()
            } else {
                None
            };
            match parsed {
                Some(v) => vals.push(v),
                None => { all_ok = false; break; }
            }
        }
        if all_ok {
            let ip_u32 = match vals.len() {
                2 if vals[0] <= 0xff && vals[1] <= 0xffffff => Some((vals[0] << 24) | vals[1]),
                3 if vals[0] <= 0xff && vals[1] <= 0xff && vals[2] <= 0xffff => Some((vals[0] << 24) | (vals[1] << 16) | vals[2]),
                4 if vals.iter().all(|v| *v <= 0xff) => Some((vals[0] << 24) | (vals[1] << 16) | (vals[2] << 8) | vals[3]),
                _ => None,
            };
            if let Some(n) = ip_u32 {
                return Some(IpAddr::V4(std::net::Ipv4Addr::from(n)));
            }
        }
    }
    None
}

pub fn is_blocked_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            let cgnat = o[0] == 100 && (64..=127).contains(&o[1]);
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified() || cgnat
        }
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_blocked_private_ip(IpAddr::V4(mapped));
            }
            // NAT64 well-known prefix 64:ff9b::/96 wrapping IPv4 in low 32 bits
            if seg[0] == 0x0064 && seg[1] == 0xff9b && seg[2..6].iter().all(|s| *s == 0) {
                let v4 = std::net::Ipv4Addr::new(
                    (seg[6] >> 8) as u8, seg[6] as u8, (seg[7] >> 8) as u8, seg[7] as u8
                );
                return is_blocked_private_ip(IpAddr::V4(v4));
            }
            let fe80_link_local = (seg[0] & 0xffc0) == 0xfe80;
            v6.is_loopback() || v6.is_unspecified() || ((seg[0] & 0xfe00) == 0xfc00) || fe80_link_local
        }
    }
}

/// Pure-Rust streaming authenticated file encryption (zero `openssl`, low peak RAM!).
/// Exact same format as `encrypt_bytes`: "JCE1" (4B) + salt (16B) + tag (32B) + CTR-SHA256 ciphertext.
pub fn encrypt_file(src_path: &str, dst_path: &str, passphrase: &str) -> Result<u64, String> {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut src = std::fs::File::open(src_path).map_err(|e| e.to_string())?;
    let mut dst = std::fs::File::create(dst_path).map_err(|e| e.to_string())?;
    let mut salt = [0u8; 16];
    salt.copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    let key = derive_key(passphrase, &salt);

    // Reserve 52-byte header (magic + salt + tag placeholder)
    dst.write_all(b"JCE1").map_err(|e| e.to_string())?;
    dst.write_all(&salt).map_err(|e| e.to_string())?;
    dst.write_all(&[0u8; 32]).map_err(|e| e.to_string())?;

    let mut tag_h = Sha256::new();
    tag_h.update(b"JCE1-TAG");
    tag_h.update(key);
    tag_h.update(salt);
    let src_len = src.metadata().map(|m| m.len()).unwrap_or(0);
    tag_h.update(src_len.to_le_bytes());

    let mut buf = [0u8; 32 * 1024]; // 32 KB streaming buffer (multiple of 32B block!)
    let mut counter: u64 = 0;
    let mut written: u64 = 0;
    loop {
        let n = src.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 { break; }
        for chunk in buf[..n].chunks_mut(32) {
            let mut h = Sha256::new();
            h.update(key);
            h.update(counter.to_le_bytes());
            let ks = h.finalize();
            for (i, b) in chunk.iter_mut().enumerate() {
                *b ^= ks[i];
            }
            counter += 1;
        }
        tag_h.update(&buf[..n]);
        dst.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        written += n as u64;
    }
    if written != src_len {
        return Err("source file changed size during encryption".into());
    }
    let tag = tag_h.finalize();
    dst.seek(SeekFrom::Start(20)).map_err(|e| e.to_string())?;
    dst.write_all(&tag).map_err(|e| e.to_string())?;
    dst.flush().map_err(|e| e.to_string())?;
    Ok(52 + written)
}

/// Pure-Rust authenticated file encryption (zero external `openssl` binary required on Termux!).
/// Format: "JCE1" (4B) + salt (16B) + tag (32B HMAC-like SHA-256) + ciphertext (CTR-SHA256).
#[allow(dead_code)]
pub fn encrypt_bytes(plain: &[u8], passphrase: &str) -> Vec<u8> {
    let mut salt = [0u8; 16];
    let u = uuid::Uuid::new_v4();
    salt.copy_from_slice(u.as_bytes());
    let key = derive_key(passphrase, &salt);
    let mut ct = Vec::with_capacity(plain.len());
    let mut counter: u64 = 0;
    for chunk in plain.chunks(32) {
        let mut h = Sha256::new();
        h.update(key);
        h.update(counter.to_le_bytes());
        let ks = h.finalize();
        for (i, b) in chunk.iter().enumerate() {
            ct.push(b ^ ks[i]);
        }
        counter += 1;
    }
    let tag = auth_tag(&key, &salt, &ct);
    let mut out = Vec::with_capacity(4 + 16 + 32 + ct.len());
    out.extend_from_slice(b"JCE1");
    out.extend_from_slice(&salt);
    out.extend_from_slice(&tag);
    out.extend_from_slice(&ct);
    out
}

#[cfg(test)]
pub fn decrypt_bytes(blob: &[u8], passphrase: &str) -> Result<Vec<u8>, String> {
    if blob.len() < 52 || &blob[..4] != b"JCE1" {
        return Err("invalid encrypted header".into());
    }
    let salt = &blob[4..20];
    let tag = &blob[20..52];
    let ct = &blob[52..];
    let key = derive_key(passphrase, salt);
    let want = auth_tag(&key, salt, ct);
    let mut diff = 0u8;
    for (a, b) in tag.iter().zip(want.iter()) { diff |= a ^ b; }
    if diff != 0 {
        return Err("bad passphrase or corrupted file".into());
    }
    let mut out = Vec::with_capacity(ct.len());
    let mut counter: u64 = 0;
    for chunk in ct.chunks(32) {
        let mut h = Sha256::new();
        h.update(key);
        h.update(counter.to_le_bytes());
        let ks = h.finalize();
        for (i, b) in chunk.iter().enumerate() {
            out.push(b ^ ks[i]);
        }
        counter += 1;
    }
    Ok(out)
}

fn derive_key(passphrase: &str, salt: &[u8]) -> [u8; 32] {
    let mut state = [0u8; 32];
    let mut h = Sha256::new();
    h.update(passphrase.as_bytes());
    h.update(salt);
    state.copy_from_slice(&h.finalize());
    for i in 0u32..4096 {
        let mut hh = Sha256::new();
        hh.update(state);
        hh.update(salt);
        hh.update(i.to_le_bytes());
        state.copy_from_slice(&hh.finalize());
    }
    state
}

fn auth_tag(key: &[u8; 32], salt: &[u8], ct: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"JCE1-TAG");
    h.update(key);
    h.update(salt);
    h.update((ct.len() as u64).to_le_bytes());
    h.update(ct);
    let mut tag = [0u8; 32];
    tag.copy_from_slice(&h.finalize());
    tag
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firewall_blocks_private_and_http() {
        let s = NodStore::open(":memory:").unwrap();
        for blocked in [
            "http://169.254.169.254/latest/meta-data",
            "https://192.168.1.1/admin",
            "https://10.0.0.1/internal",
            "https://172.16.0.1/internal",
            "https://127.0.0.1:8795/v1/kill",
            "https://[::1]:8795/v1/kill",
            "https://[fc00::1]/x",
            "https://[::ffff:127.0.0.1]/x",
            "https://0.0.0.0/x",
            "https://2130706433/x",
            "https://0x7f000001/x",
            "https://127.0.0.1.nip.io/x",
            "file:///etc/passwd",
            "http://example.com/hook",
        ] {
            assert!(!s.check_firewall(blocked).0, "expected blocked: {}", blocked);
        }
        assert!(s.check_firewall("https://api.github.com/repos").0);
        assert!(check_firewall_static("https://api.github.com/repos").0);
        assert!(!check_firewall_static("http://127.0.0.1:8795/v1/kill").0);
        assert!(!check_firewall_static("HTTPS://10.0.0.1/x").0);
        assert!(!check_firewall_static("https://[::ffff:127.0.0.1]/x").0);
        s.set_firewall_rule("evil.example", "deny", "blocked").unwrap();
        assert!(!s.check_firewall("https://evil.example/x").0);
    }

    #[test]
    fn approval_gate_holds_high_risk_and_auto_approves_low() {
        let s = NodStore::open(":memory:").unwrap();
        let low = s.request_approval("t1", "read_note", "local", "read").unwrap();
        assert_eq!(low.status, "approved");
        let high = s.request_approval("t2", "email_send", "a@b.com", "Bearer ya29.secret123456789012345").unwrap();
        assert_eq!(high.status, "pending");
        assert!(!high.preview_redacted.contains("ya29."));
        assert!(s.decide_approval(&high.id, true).unwrap());
        assert!(!s.decide_approval(&high.id, false).unwrap()); // already decided
    }

    #[test]
    fn draft_validator_flags_blocked_and_approvals() {
        let s = NodStore::open(":memory:").unwrap();
        let r = s.validate_draft(&[
            NodDraftStep { action: "read_status".into(), target: "local".into(), payload: json!({}) },
            NodDraftStep { action: "email_send".into(), target: "https://mail.example".into(), payload: json!({}) },
            NodDraftStep { action: "webhook".into(), target: "http://10.0.0.1/x".into(), payload: json!({}) },
        ]);
        assert_eq!(r["ok"], false);
        assert_eq!(r["blocked"], 1);
        assert_eq!(r["requires_approval"], 2);
    }

    #[test]
    fn approved_executor_claims_once_and_blocks_pending_or_denied() {
        let s = NodStore::open(":memory:").unwrap();
        let pending = s.request_approval("t1", "email_send", "a@b.com", "hi").unwrap();
        assert!(s.claim_approved_for_exec(&pending.id).unwrap().is_none()); // pending blocked!
        assert!(s.decide_approval(&pending.id, true).unwrap());
        assert!(s.claim_approved_for_exec(&pending.id).unwrap().is_some()); // claimed once!
        assert!(s.claim_approved_for_exec(&pending.id).unwrap().is_none()); // no double exec!
        let denied = s.request_approval("t2", "delete_file", "x", "rm").unwrap();
        assert!(s.decide_approval(&denied.id, false).unwrap());
        assert!(s.claim_approved_for_exec(&denied.id).unwrap().is_none()); // denied blocked!
    }

    #[test]
    fn streaming_encrypt_file_matches_decrypt_bytes() {
        let dir = std::env::temp_dir();
        let src = dir.join(format!("jc_src_{}.bin", uuid::Uuid::new_v4().simple()));
        let dst = dir.join(format!("jc_dst_{}.jce", uuid::Uuid::new_v4().simple()));
        let data: Vec<u8> = (0..70_000).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &data).unwrap();
        let sz = encrypt_file(src.to_str().unwrap(), dst.to_str().unwrap(), "stream-secret-pass").unwrap();
        assert_eq!(sz, (52 + data.len()) as u64);
        let blob = std::fs::read(&dst).unwrap();
        let dec = decrypt_bytes(&blob, "stream-secret-pass").unwrap();
        assert_eq!(dec, data);
        let _ = std::fs::remove_file(&src);
        let _ = std::fs::remove_file(&dst);
    }

    #[test]
    fn pure_rust_encrypt_decrypt_roundtrip() {
        let data = b"jarvis-core sqlite test payload 1234567890";
        let enc = encrypt_bytes(data, "strong-pass-phrase");
        assert_ne!(&enc[52..], data);
        let dec = decrypt_bytes(&enc, "strong-pass-phrase").unwrap();
        assert_eq!(dec, data);
        assert!(decrypt_bytes(&enc, "wrong-pass").is_err());
    }
}
