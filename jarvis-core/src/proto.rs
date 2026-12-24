use serde::{Deserialize, Serialize};

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TrustTier {
    /// Locked / safe read + stop only.
    Tier0,
    /// Autonomous safe actions (tasks, edits, tests, VPS/Colab jobs, safe configs).
    Tier1,
    /// Red-line confirm required (payments, messaging, deleting, force-push, auth, billing).
    Tier2,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
pub enum PressureTier {
    Green,
    Yellow,
    Orange,
    Red,
}

impl PressureTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            PressureTier::Green => "GREEN",
            PressureTier::Yellow => "YELLOW",
            PressureTier::Orange => "ORANGE",
            PressureTier::Red => "RED",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiReply<T: Serialize> {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl<T: Serialize> ApiReply<T> {
    pub fn ok(data: T) -> Self {
        Self { ok: true, data: Some(data), error: None }
    }
    pub fn err(msg: impl Into<String>) -> Self {
        Self { ok: false, data: None, error: Some(msg.into()) }
    }
}

/// Ensures OpenCode prompt idempotency IDs always start with `msg_`.
pub fn ensure_msg_id(raw: Option<&str>) -> String {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) if s.starts_with("msg_") => s.to_string(),
        Some(s) => format!("msg_{}", s.replace(|c: char| !c.is_alphanumeric(), "")),
        None => format!("msg_jc{}", uuid::Uuid::new_v4().simple()),
    }
}

pub fn home_dir() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/data/user/0/ai.antigem/files/home".to_string())
}

pub fn data_dir() -> String {
    format!("{}/.local/share/jarvis-core", home_dir())
}

pub fn autonomy_dir() -> String {
    format!("{}/projects/jarvis-autonomy", home_dir())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn msg_id_prefix() {
        assert_eq!(ensure_msg_id(Some("msg_abc")), "msg_abc");
        assert_eq!(ensure_msg_id(Some("agy-123")), "msg_agy123");
        assert!(ensure_msg_id(None).starts_with("msg_jc"));
    }
}
