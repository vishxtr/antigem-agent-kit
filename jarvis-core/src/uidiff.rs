use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Read;

static NODE_RX: Lazy<Regex> = Lazy::new(|| Regex::new(r"<node\b([^>]*)/?>").expect("node rx"));
static ATTR_RX: Lazy<Regex> = Lazy::new(|| Regex::new(r#"([a-zA-Z0-9_:-]+)="([^"]*)""#).expect("attr rx"));
static BOUNDS_RX: Lazy<Regex> = Lazy::new(|| Regex::new(r"\[(\d+),(\d+)\]\[(\d+),(\d+)\]").expect("bounds rx"));

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UiNode {
    k: String,
    line: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct SavedState {
    pkg: String,
    nodes: Vec<UiNode>,
}

fn state_path() -> String {
    let tmp = std::env::var("TMPDIR").unwrap_or_else(|_| "/data/user/0/ai.antigem/files/usr/tmp".into());
    format!("{}/ui_cli_last.json", tmp)
}

fn parse_bounds(b: &str) -> Option<(i32, i32, i32, i32, i32, i32)> {
    let c = BOUNDS_RX.captures(b)?;
    let x1: i32 = c.get(1)?.as_str().parse().ok()?;
    let y1: i32 = c.get(2)?.as_str().parse().ok()?;
    let x2: i32 = c.get(3)?.as_str().parse().ok()?;
    let y2: i32 = c.get(4)?.as_str().parse().ok()?;
    if x2 <= x1 || y2 <= y1 { return None; }
    Some((x1, y1, x2, y2, (x1 + x2) / 2, (y1 + y2) / 2))
}

pub fn extract_nodes(xml: &str) -> (String, Vec<String>, Vec<(String, String)>) {
    let start = match xml.find("<hierarchy") { Some(i) => i, None => return ("unknown".into(), vec![], vec![]) };
    let slice = &xml[start..];
    let mut pkg = "unknown".to_string();
    let mut lines = Vec::new();
    let mut pairs = Vec::new();
    let mut idx = 0usize;

    for cap in NODE_RX.captures_iter(slice) {
        let raw_attrs = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let mut a: HashMap<&str, &str> = HashMap::new();
        for ac in ATTR_RX.captures_iter(raw_attrs) {
            if let (Some(k), Some(v)) = (ac.get(1), ac.get(2)) {
                a.insert(k.as_str(), v.as_str());
            }
        }
        let p = a.get("package").copied().unwrap_or("");
        if !p.is_empty() && pkg == "unknown" && p != "com.android.systemui" {
            pkg = p.to_string();
        }
        if p == "com.android.systemui" { continue; }
        let mut txt = a.get("text").copied().unwrap_or("").trim().replace('\n', " ");
        let desc = a.get("content-desc").copied().unwrap_or("").trim().replace('\n', " ");
        let rid = a.get("resource-id").copied().unwrap_or("").rsplit('/').next().unwrap_or("");
        let cls = a.get("class").copied().unwrap_or("").rsplit('.').next().unwrap_or("");
        let clickable = a.get("clickable") == Some(&"true");
        let editable = cls.contains("EditText");
        let scrollable = a.get("scrollable") == Some(&"true");
        if a.get("password") == Some(&"true") && !txt.is_empty() {
            txt = "••••".into();
        }
        if txt.is_empty() && desc.is_empty() && rid.is_empty() && !clickable && !editable && !scrollable {
            continue;
        }
        let Some((_x1, _y1, _x2, _y2, cx, cy)) = parse_bounds(a.get("bounds").copied().unwrap_or("")) else { continue };
        let mut flags = Vec::new();
        if clickable { flags.push("click"); }
        if editable { flags.push("edit"); }
        if scrollable { flags.push("scroll"); }
        if a.get("checked") == Some(&"true") { flags.push("checked"); }
        if a.get("focused") == Some(&"true") { flags.push("focused"); }
        idx += 1;
        let key = format!("{}|{}|{}|{}|{},{}", cls, rid, txt, desc, cx, cy);
        let mut line = format!("[{}] {}", idx, cls);
        if !txt.is_empty() { line.push_str(&format!(" \"{}\"", txt.chars().take(60).collect::<String>())); }
        if !desc.is_empty() && desc != txt { line.push_str(&format!(" desc=\"{}\"", desc.chars().take(40).collect::<String>())); }
        if !rid.is_empty() { line.push_str(&format!(" #{}", rid)); }
        line.push_str(&format!(" @({},{})", cx, cy));
        if !flags.is_empty() { line.push(' '); line.push_str(&flags.join(",")); }
        lines.push(line.clone());
        pairs.push((key, line));
    }
    (pkg, lines, pairs)
}

pub fn run_cli(args: &[String]) -> Result<String, String> {
    let use_diff = args.iter().any(|a| a == "--diff");
    let mut max_chars = 6000usize;
    if let Some(i) = args.iter().position(|a| a == "--max-chars") {
        if let Some(v) = args.get(i + 1).and_then(|s| s.parse().ok()) {
            max_chars = v;
        }
    }
    let raw = if args.len() >= 2 && args[0] == "snapshot" {
        std::fs::read_to_string(&args[1]).map_err(|e| e.to_string())?
    } else {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s).map_err(|e| e.to_string())?;
        s
    };
    let (pkg, lines, pairs) = extract_nodes(&raw);
    let sp = state_path();
    let mut out_lines = Vec::new();
    if use_diff && std::path::Path::new(&sp).is_file() {
        let prev: SavedState = std::fs::read_to_string(&sp)
            .ok()
            .and_then(|r| serde_json::from_str(&r).ok())
            .unwrap_or(SavedState { pkg: "unknown".into(), nodes: vec![] });
        let pk: HashMap<&str, &str> = prev.nodes.iter().map(|n| (n.k.as_str(), n.line.as_str())).collect();
        let ck: HashMap<&str, &str> = pairs.iter().map(|(k, l)| (k.as_str(), l.as_str())).collect();
        out_lines.push(format!("DIFF pkg={} prev={} curr={}", pkg, prev.nodes.len(), pairs.len()));
        for (k, l) in &pairs {
            if !pk.contains_key(k.as_str()) { out_lines.push(format!("+ {}", l)); }
        }
        for n in &prev.nodes {
            if !ck.contains_key(n.k.as_str()) { out_lines.push(format!("- {}", n.line)); }
        }
    } else {
        out_lines.push(format!("SCREEN pkg={} nodes={}", pkg, lines.len()));
        out_lines.extend(lines);
    }
    let saved = SavedState {
        pkg,
        nodes: pairs.into_iter().map(|(k, line)| UiNode { k, line }).collect(),
    };
    let _ = std::fs::write(&sp, serde_json::to_string(&saved).unwrap_or_default());
    let mut out = out_lines.join("\n");
    if out.len() > max_chars {
        let cut: String = out.chars().take(max_chars).collect();
        out = format!("{}\n... (truncated from {} chars)", cut, out.len());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compresses_xml_and_masks_passwords() {
        let xml = r#"<hierarchy><node package="com.demo" class="android.widget.EditText" text="secret123" password="true" clickable="true" bounds="[0,0][200,80]" /><node package="com.demo" class="android.widget.Button" text="OK" clickable="true" bounds="[10,100][110,160]" /></hierarchy>"#;
        let (pkg, lines, _) = extract_nodes(xml);
        assert_eq!(pkg, "com.demo");
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("••••"));
        assert!(!lines[0].contains("secret123"));
        assert!(lines[1].contains("\"OK\""));
    }
}
