use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MacroMatch {
    pub id: &'static str,
    pub action: &'static str,
    pub target: Option<&'static str>,
    pub spoken_ack: &'static str,
}

/// Deterministic 0-ms voice/text macro matcher (English + Hinglish).
pub fn match_macro(input: &str) -> Option<MacroMatch> {
    let s = input.trim().to_lowercase();
    let s = s.trim_matches(|c: char| matches!(c, '.' | '!' | '?' | ','));
    match s {
        "stop all" | "kill all" | "emergency stop" | "sab roko" | "sab band karo" => Some(MacroMatch {
            id: "stop_all", action: "kill_all", target: None, spoken_ack: "Stopping all active tasks now.",
        }),
        "status" | "jarvis status" | "health" | "kya chal raha hai" => Some(MacroMatch {
            id: "status", action: "status", target: None, spoken_ack: "Checking live system status.",
        }),
        "resource status" | "ram check" | "battery check" | "resources" => Some(MacroMatch {
            id: "resources", action: "resources", target: None, spoken_ack: "Reading memory, swap, thermal and disk status.",
        }),
        "switch to agy" | "handoff to agy" | "open agy" => Some(MacroMatch {
            id: "switch_agy", action: "handoff", target: Some("agy"), spoken_ack: "Preparing context capsule for Antigravity.",
        }),
        "switch to opencode" | "handoff to opencode" => Some(MacroMatch {
            id: "switch_opencode", action: "handoff", target: Some("opencode"), spoken_ack: "Preparing context capsule for OpenCode.",
        }),
        "switch to hermes" | "handoff to hermes" => Some(MacroMatch {
            id: "switch_hermes", action: "handoff", target: Some("hermes"), spoken_ack: "Preparing context capsule for Hermes.",
        }),
        "colab status" | "colab sessions" => Some(MacroMatch {
            id: "colab_sessions", action: "colab_sessions", target: None, spoken_ack: "Checking Google Colab sessions.",
        }),
        "clean temp report" | "janitor report" | "disk report" => Some(MacroMatch {
            id: "janitor_report", action: "janitor_report", target: None, spoken_ack: "Generating safe cleanup report.",
        }),
        "morning brief" | "brief me" | "subah ka brief" => Some(MacroMatch {
            id: "morning_brief", action: "brief", target: None, spoken_ack: "Preparing your live brief.",
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_english_and_hinglish() {
        assert_eq!(match_macro("Sab roko!").unwrap().id, "stop_all");
        assert_eq!(match_macro("Switch to AGY").unwrap().target, Some("agy"));
        assert!(match_macro("write a poem about clouds").is_none());
    }
}
