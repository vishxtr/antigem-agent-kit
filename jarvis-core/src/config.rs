use crate::proto::{data_dir, home_dir};
use crate::redact::{is_secret_key, redact_json};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigTarget {
    pub id: String,
    pub path: String,
    pub format: String, // "json" | "properties"
    pub group: String,  // "opencode" | "agy" | "daemon" | "build"
    pub exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriftReport {
    pub group: String,
    pub files: Vec<String>,
    pub in_sync: bool,
    pub diff_keys: Vec<String>,
}

pub fn targets() -> Vec<ConfigTarget> {
    let h = home_dir();
    let specs = [
        ("opencode_main", format!("{}/.config/opencode/opencode.json", h), "json", "opencode"),
        ("opencode_bridge", format!("{}/.antigem_bridge/opencode/opencode.json", h), "json", "opencode"),
        ("agy_mcp_main", format!("{}/.gemini/config/mcp_config.json", h), "json", "agy"),
        ("agy_mcp_legacy", format!("{}/.gemini/antigravity/mcp_config.json", h), "json", "agy"),
        ("colab_settings", format!("{}/.config/colab-cli/settings.json", h), "json", "daemon"),
        ("v209_gradle", format!("{}/projects/antigem-v209/gradle.properties", h), "properties", "build"),
    ];
    specs
        .into_iter()
        .map(|(id, path, fmt, grp)| {
            let exists = Path::new(&path).is_file();
            ConfigTarget { id: id.into(), path, format: fmt.into(), group: grp.into(), exists }
        })
        .collect()
}

pub fn find_target(id: &str) -> Result<ConfigTarget, String> {
    targets().into_iter().find(|t| t.id == id).ok_or_else(|| format!("unknown config target: {}", id))
}

fn backup_dir() -> PathBuf {
    PathBuf::from(format!("{}/config-backups", data_dir()))
}

pub fn get_masked(id: &str) -> Result<Value, String> {
    let t = find_target(id)?;
    let raw = fs::read_to_string(&t.path).map_err(|e| format!("read {}: {}", t.path, e))?;
    if t.format == "json" {
        let v: Value = serde_json::from_str(&raw).map_err(|e| format!("invalid json: {}", e))?;
        Ok(redact_json(&v))
    } else {
        Ok(Value::String(crate::redact::redact_str(&raw)))
    }
}

/// Secret-preserving deep JSON merge: never wipes an existing secret if patch omits it or passes "[redacted]".
pub fn merge_preserving_secrets(base: &mut Value, patch: &Value) {
    if let (Value::Object(bm), Value::Object(pm)) = (base, patch) {
        for (k, pv) in pm {
            if is_secret_key(k) {
                if pv.as_str() == Some("[redacted]") || pv.is_null() {
                    continue;
                }
            }
            match (bm.get_mut(k), pv) {
                (Some(bv @ Value::Object(_)), Value::Object(_)) => merge_preserving_secrets(bv, pv),
                _ => { bm.insert(k.clone(), pv.clone()); }
            }
        }
    }
}

pub fn diff_json_keys(a: &Value, b: &Value, prefix: &str, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Object(ma), Value::Object(mb)) => {
            let mut keys: Vec<&String> = ma.keys().chain(mb.keys()).collect();
            keys.sort();
            keys.dedup();
            for k in keys {
                let path = if prefix.is_empty() { k.clone() } else { format!("{}.{}", prefix, k) };
                match (ma.get(k), mb.get(k)) {
                    (Some(va), Some(vb)) => diff_json_keys(va, vb, &path, out),
                    (Some(_), None) => out.push(format!("-{}", path)),
                    (None, Some(_)) => out.push(format!("+{}", path)),
                    _ => {}
                }
            }
        }
        _ if a != b => out.push(format!("~{}", prefix)),
        _ => {}
    }
}

/// Atomic write with rotating timestamped backup. Returns `backup_id`.
pub fn apply_json_patch(id: &str, patch: &Value, dry_run: bool) -> Result<(String, Vec<String>), String> {
    let t = find_target(id)?;
    if t.format != "json" {
        return Err(format!("{} is {} (use properties editor)", id, t.format));
    }
    let raw = fs::read_to_string(&t.path).map_err(|e| format!("read {}: {}", t.path, e))?;
    let orig: Value = serde_json::from_str(&raw).map_err(|e| format!("invalid json in {}: {}", t.path, e))?;
    let mut updated = orig.clone();
    merge_preserving_secrets(&mut updated, patch);

    let mut changed = Vec::new();
    diff_json_keys(&orig, &updated, "", &mut changed);
    if dry_run || changed.is_empty() {
        return Ok(("dry-run".into(), changed));
    }

    let bdir = backup_dir();
    fs::create_dir_all(&bdir).map_err(|e| e.to_string())?;
    let bid = format!("{}-{}", id, Utc::now().format("%Y%m%d%H%M%S"));
    let bpath = bdir.join(format!("{}.bak", bid));
    fs::write(&bpath, &raw).map_err(|e| e.to_string())?;

    let tmp = format!("{}.jc-tmp", t.path);
    let serialized = serde_json::to_string_pretty(&updated).map_err(|e| e.to_string())? + "\n";
    fs::write(&tmp, &serialized).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &t.path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })?;
    Ok((bid, changed))
}

pub fn rollback(id: &str, backup_id: &str) -> Result<String, String> {
    let t = find_target(id)?;
    let prefix = format!("{}-", id);
    let safe_id = !backup_id.is_empty()
        && backup_id.starts_with(&prefix)
        && backup_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !safe_id {
        return Err(format!("invalid backup_id '{}' for target '{}'", backup_id, id));
    }
    let bpath = backup_dir().join(format!("{}.bak", backup_id));
    let raw = fs::read_to_string(&bpath).map_err(|e| format!("backup {}: {}", backup_id, e))?;
    if t.format == "json" {
        let _: Value = serde_json::from_str(&raw).map_err(|e| format!("corrupt backup: {}", e))?;
    }
    let tmp = format!("{}.jc-tmp", t.path);
    fs::write(&tmp, &raw).map_err(|e| e.to_string())?;
    fs::rename(&tmp, &t.path).map_err(|e| e.to_string())?;
    Ok(t.path)
}

pub fn check_drift() -> Vec<DriftReport> {
    let mut reports = Vec::new();
    for (grp, a_id, b_id) in [
        ("opencode_mcp", "opencode_main", "opencode_bridge"),
        ("agy_mcp", "agy_mcp_main", "agy_mcp_legacy"),
    ] {
        let (Ok(ta), Ok(tb)) = (find_target(a_id), find_target(b_id)) else { continue };
        if !ta.exists || !tb.exists { continue; }
        let (Ok(ra), Ok(rb)) = (fs::read_to_string(&ta.path), fs::read_to_string(&tb.path)) else { continue };
        let (Ok(va), Ok(vb)) = (serde_json::from_str::<Value>(&ra), serde_json::from_str::<Value>(&rb)) else { continue };
        // Compare MCP server sections when present (OpenCode uses /mcp or /mcp/servers; AGY uses /mcpServers)
        let sa = va.pointer("/mcp/servers").or_else(|| va.get("mcp")).or_else(|| va.get("mcpServers")).unwrap_or(&va);
        let sb = vb.pointer("/mcp/servers").or_else(|| vb.get("mcp")).or_else(|| vb.get("mcpServers")).unwrap_or(&vb);
        let mut diffs = Vec::new();
        diff_json_keys(sa, sb, "mcp", &mut diffs);
        reports.push(DriftReport {
            group: grp.into(),
            files: vec![ta.path, tb.path],
            in_sync: diffs.is_empty(),
            diff_keys: diffs,
        });
    }
    reports
}

/// Read-only masked key diff for a sync group (safe preview before Sync Now).
pub fn diff_group(group: &str) -> Result<Value, String> {
    let (src_id, dst_id, is_opencode) = match group {
        "opencode_mcp" => ("opencode_main", "opencode_bridge", true),
        "agy_mcp" => ("agy_mcp_main", "agy_mcp_legacy", false),
        _ => return Err(format!("unknown sync group: {}", group)),
    };
    let ta = find_target(src_id)?;
    let tb = find_target(dst_id)?;
    let ra = fs::read_to_string(&ta.path).map_err(|e| e.to_string())?;
    let rb = fs::read_to_string(&tb.path).map_err(|e| e.to_string())?;
    let va: Value = serde_json::from_str(&ra).map_err(|e| e.to_string())?;
    let vb: Value = serde_json::from_str(&rb).map_err(|e| e.to_string())?;
    let (sa, sb) = if is_opencode {
        (va.pointer("/mcp/servers").or_else(|| va.get("mcp")), vb.pointer("/mcp/servers").or_else(|| vb.get("mcp")))
    } else {
        (va.get("mcpServers"), vb.get("mcpServers"))
    };
    let mut only_in_source = Vec::new();
    let mut only_in_target = Vec::new();
    let mut differing = Vec::new();
    if let (Some(a), Some(b)) = (sa.and_then(|v| v.as_object()), sb.and_then(|v| v.as_object())) {
        for (k, v) in a {
            match b.get(k) {
                None => only_in_source.push(k.clone()),
                Some(bv) if bv != v => differing.push(k.clone()),
                _ => {}
            }
        }
        for k in b.keys() {
            if !a.contains_key(k) { only_in_target.push(k.clone()); }
        }
    }
    only_in_source.sort();
    only_in_target.sort();
    differing.sort();
    Ok(serde_json::json!({
        "group": group,
        "source": ta.path,
        "target": tb.path,
        "in_sync": only_in_source.is_empty() && only_in_target.is_empty() && differing.is_empty(),
        "only_in_source": only_in_source,
        "only_in_target": only_in_target,
        "differing": differing
    }))
}

/// Syncs missing MCP server entries from source -> target cleanly with atomic backup.
pub fn sync_group(group: &str) -> Result<(String, Vec<String>), String> {
    let (src_id, dst_id, is_opencode) = match group {
        "opencode_mcp" => ("opencode_main", "opencode_bridge", true),
        "agy_mcp" => ("agy_mcp_main", "agy_mcp_legacy", false),
        _ => return Err(format!("unknown sync group: {}", group)),
    };
    let ta = find_target(src_id)?;
    let tb = find_target(dst_id)?;
    let ra = fs::read_to_string(&ta.path).map_err(|e| e.to_string())?;
    let rb = fs::read_to_string(&tb.path).map_err(|e| e.to_string())?;
    let va: Value = serde_json::from_str(&ra).map_err(|e| e.to_string())?;
    let mut vb: Value = serde_json::from_str(&rb).map_err(|e| e.to_string())?;

    let mut added = Vec::new();
    if is_opencode {
        let sa = va.pointer("/mcp/servers").and_then(|v| v.as_object()).ok_or("no mcp.servers in source")?;
        if vb.get("mcp").is_none() { vb["mcp"] = serde_json::json!({}); }
        if vb["mcp"].get("servers").is_none() { vb["mcp"]["servers"] = serde_json::json!({}); }
        let sb = vb["mcp"]["servers"].as_object_mut().ok_or("invalid mcp.servers in target")?;
        for (k, v) in sa {
            if !sb.contains_key(k) {
                sb.insert(k.clone(), v.clone());
                added.push(format!("+mcp.servers.{}", k));
            }
        }
    } else {
        let sa = va.get("mcpServers").and_then(|v| v.as_object()).ok_or("no mcpServers in source")?;
        if vb.get("mcpServers").is_none() { vb["mcpServers"] = serde_json::json!({}); }
        let sb = vb["mcpServers"].as_object_mut().ok_or("invalid mcpServers in target")?;
        for (k, v) in sa {
            if !sb.contains_key(k) {
                sb.insert(k.clone(), v.clone());
                added.push(format!("+mcpServers.{}", k));
            }
        }
    }
    if added.is_empty() {
        return Ok(("already-synced".into(), added));
    }
    let bdir = backup_dir();
    fs::create_dir_all(&bdir).map_err(|e| e.to_string())?;
    let bid = format!("{}-sync-{}", dst_id, Utc::now().format("%Y%m%d%H%M%S"));
    fs::write(bdir.join(format!("{}.bak", bid)), &rb).map_err(|e| e.to_string())?;
    let tmp = format!("{}.jc-tmp", tb.path);
    fs::write(&tmp, serde_json::to_string_pretty(&vb).map_err(|e| e.to_string())? + "\n").map_err(|e| e.to_string())?;
    fs::rename(&tmp, &tb.path).map_err(|e| { let _ = fs::remove_file(&tmp); e.to_string() })?;
    Ok((bid, added))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_secrets_on_merge() {
        let mut base = serde_json::json!({"api_key": "REAL", "voice": "ryan"});
        let patch = serde_json::json!({"api_key": "[redacted]", "voice": "thomas"});
        merge_preserving_secrets(&mut base, &patch);
        assert_eq!(base["api_key"], "REAL");
        assert_eq!(base["voice"], "thomas");
    }
}
